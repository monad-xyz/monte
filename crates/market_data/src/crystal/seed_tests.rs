use super::*;
use crate::evm_rpc::{EvmRpcClient, to_hex_quantity};
use serde_json::Value;

fn test_market() -> CrystalMarket {
    CrystalMarket {
        symbol: "MONUSDC".to_owned(),
        address: "0x39fAE95717cfD4bdA22317F1c124660A166b6BEc".to_owned(),
        base_decimals: 18,
        quote_decimals: 6,
        scale_factor: "1000000000000000000000".to_owned(),
        distance: 100,
        max_levels: 100,
    }
}

fn test_config() -> CrystalConfig {
    CrystalConfig {
        router_address: "0x508254c838B2e936B0631440c5C6E3AB3a4a98BD".to_owned(),
        markets: vec![test_market()],
    }
}

/// Live check against Monad mainnet. `seed_orders` asserts internally that the
/// walked per-order sizes sum to each aggregate level, so a successful walk is
/// the validation. Run with:
///   CRYSTAL_RPC_HTTP_URL=... cargo test -p monte-market-data \
///     crystal::seed -- --ignored --nocapture
#[tokio::test]
#[ignore]
async fn seed_walk_reconstructs_book_from_chain() {
    let url = std::env::var("CRYSTAL_RPC_HTTP_URL")
        .unwrap_or_else(|_| "https://rpc-mainnet.monadinfra.com".to_owned());
    let rpc = EvmRpcClient::new(url, None, 20).expect("rpc client");
    let latest = rpc.block_number().await.expect("block number");
    let target = latest - 20; // past finality lag, within the node's state window
    let block: Value = rpc
        .rpc(
            "eth_getBlockByNumber",
            serde_json::json!([to_hex_quantity(target), false]),
        )
        .await
        .expect("block");
    let hash = block["hash"].as_str().expect("block hash").to_owned();

    let config = test_config();
    let market = test_market();
    let orders = seed_orders(&rpc, &config, &market, &hash, MAX_SEED_WALK_ORDERS)
        .await
        .expect("seed walk (also validates per-level sums)")
        .orders;
    assert!(!orders.is_empty(), "expected some resting orders on chain");

    let snapshot = seed_snapshot(&market, 0, &orders);
    assert!(
        !snapshot.bids.is_empty() || !snapshot.asks.is_empty(),
        "seed snapshot should contain levels"
    );
    eprintln!(
        "seed @ block {target}: {} orders, {} bid levels, {} ask levels",
        orders.len(),
        snapshot.bids.len(),
        snapshot.asks.len()
    );
}

/// Full pipeline against live chain: record a small block range to a temp
/// archive, replay it through the normalizer into a Feed, and confirm the
/// reconstructed order-by-order book matches the contract's aggregate levels at
/// the final block. Run with --ignored.
#[tokio::test]
#[ignore]
async fn recording_then_replay_matches_chain() {
    use crate::crystal::{decode_snapshot, replay, snapshot_call};
    use monte_core::InstrumentId;
    use monte_feed::Feed;

    let url = std::env::var("CRYSTAL_RPC_HTTP_URL")
        .unwrap_or_else(|_| "https://rpc-mainnet.monadinfra.com".to_owned());
    let rpc = EvmRpcClient::new(url, None, 30).unwrap();
    let head = rpc.block_number().await.unwrap();
    let end = head - 25;
    let start = end - 2; // 3-block window keeps the RPC burst small

    async fn block(rpc: &EvmRpcClient, n: u64) -> (String, u64) {
        let b: Value = rpc
            .rpc(
                "eth_getBlockByNumber",
                serde_json::json!([to_hex_quantity(n), false]),
            )
            .await
            .unwrap();
        let hash = b["hash"].as_str().unwrap().to_owned();
        let ts = crate::evm_rpc::parse_hex_u64(b["timestamp"].as_str().unwrap()).unwrap();
        (hash, ts * 1_000_000_000)
    }

    let config = test_config();
    let market = test_market();
    let root = std::env::temp_dir().join(format!("crystal-live-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    crate::crystal::tests::write_sidecars(&root, &config);

    let source = crate::onchain::source::RpcLogSource::new(rpc.clone());
    let settings = crate::onchain::engine::EngineSettings {
        root: &root,
        segment_ns: 900_000_000_000,
        snapshot_ns: 60_000_000_000,
        batch: 5,
        codec: apache_avro::Codec::Null,
        spool: None,
        follow: false,
        write_in_background: false,
    };
    let venue = super::super::venue::CrystalVenue::new(config.clone(), rpc.clone());
    let mut engine = crate::onchain::engine::Engine::open(venue, &source, &settings, start)
        .await
        .unwrap();
    engine
        .record_to(&source, &settings, &mut NoLive, end)
        .await
        .unwrap();
    engine.finish(&source, &settings).await.unwrap();

    let (_, start_ts) = block(&rpc, start).await;
    let (end_hash, end_ts) = block(&rpc, end).await;

    let source = replay::CrystalHistoricalSource;
    let instrument = InstrumentId::from("CRYSTAL.MONUSDC");
    let packets = source
        .load_packets(
            &root,
            &instrument,
            start_ts,
            end_ts + 1,
            false,
            None,
            #[cfg(feature = "profiling")]
            None,
        )
        .unwrap();

    let mut feed = Feed::new("CRYSTAL.MONUSDC");
    for packet in &packets {
        for update in packet.updates() {
            if let Some(snapshot) = update.as_book_snapshot() {
                feed = Feed::from_levels(
                    "CRYSTAL.MONUSDC",
                    snapshot.bids.clone(),
                    snapshot.asks.clone(),
                );
            } else if let Some(obu) = update.as_order_book_update() {
                feed.apply_order_book_update(obu);
            }
        }
    }

    // Expected aggregate book from the contract at the final block.
    let raw: String = rpc
        .rpc(
            "eth_call",
            serde_json::json!([
                {"to": config.router_address, "data": snapshot_call(&market).unwrap()},
                {"blockHash": end_hash, "requireCanonical": true},
            ]),
        )
        .await
        .unwrap();
    let expected = decode_snapshot(&market, end_ts, &raw).unwrap();

    let check =
        |label: &str, levels: &[monte_feed::FeedBookLevel], side_qty: &dyn Fn(f64) -> f64| {
            for level in levels {
                let got = side_qty(level.price);
                let want = level.quantity();
                let tol = (want.abs() * 1e-6).max(1e-6);
                assert!(
                    (got - want).abs() <= tol,
                    "{label} @ {}: replay {got} vs chain {want}",
                    level.price
                );
            }
        };
    check("bid", &expected.bids, &|p| feed.buy_book().quantity_at(p));
    check("ask", &expected.asks, &|p| feed.sell_book().quantity_at(p));
    eprintln!(
        "recorded+replayed blocks {start}..={end}: {} packets, {} bid / {} ask levels matched chain",
        packets.len(),
        expected.bids.len(),
        expected.asks.len()
    );
    let _ = std::fs::remove_dir_all(&root);
}

struct NoLive;

impl crate::onchain::live::LiveSink for NoLive {
    fn publish(
        &mut self,
        _: &str,
        _: &str,
        _: &crate::onchain::MarketKey,
        _: i64,
        _: i64,
        _: Vec<monte_engine::MarketDataUpdate>,
    ) {
    }
}

#[tokio::test]
async fn seed_orders_enforces_total_order_cap_across_levels() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let sel_market_type = selector("marketType()");
    let sel_tick_size = selector("tickSize()");
    let sel_max_price = selector("maxPrice()");
    let sel_snapshot = selector("getPriceLevelsFromMid(address,uint256,uint256,uint256)");
    let sel_levels = selector("getPriceLevels(address,bool,uint256,uint256,uint256,uint256)");
    let sel_level = selector("getPriceLevel(address,uint256)");
    let sel_order = selector("getOrder(address,uint256,uint256)");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 4096];
            let Ok(n) = stream.read(&mut buf).await else {
                break;
            };
            let req = String::from_utf8_lossy(&buf[..n]);
            let body_str = req.split("\r\n\r\n").nth(1).unwrap_or("");
            let req_json: Value = serde_json::from_str(body_str).unwrap_or_default();
            let id = req_json["id"].clone();
            let data = req_json["params"][0]["data"].as_str().unwrap_or("");

            // Two bid levels: price 100 (2 orders: id 1 -> 2, size 10 each) and
            // price 99 (2 orders: id 3 -> 4, size 10 each); no asks.
            let result_hex = if data.starts_with(&sel_market_type) {
                format!("0x{:064x}", 0u128)
            } else if data.starts_with(&sel_tick_size) {
                format!("0x{:064x}", 1u128)
            } else if data.starts_with(&sel_max_price) {
                format!("0x{:064x}", 1_000u128)
            } else if data.starts_with(&sel_snapshot) {
                format!("0x{:064x}{:064x}", 100u128, 0u128)
            } else if data.starts_with(&sel_levels) {
                format!(
                    "0x{:064x}{:064x}{:032x}{:032x}{:032x}{:032x}",
                    32u128, 64u128, 100u128, 20u128, 99u128, 20u128
                )
            } else if data.starts_with(&sel_level) {
                let price = u128::from_str_radix(&data[10 + 64..10 + 128], 16).unwrap();
                let head = if price == 100 { 1u128 } else { 3u128 };
                format!("0x{:064x}{:064x}{:064x}{:064x}", 0u128, 0u128, 0u128, head)
            } else if data.starts_with(&sel_order) {
                let ptr = u128::from_str_radix(&data[10 + 128..10 + 192], 16).unwrap();
                let next = match ptr {
                    1 => 2u128,
                    3 => 4u128,
                    _ => 0u128,
                };
                format!(
                    "0x{:064x}{:064x}{:064x}{:064x}{:064x}{:064x}{:064x}{:064x}",
                    1u128, 0u128, 0u128, 10u128, 0u128, 0u128, 0u128, next
                )
            } else {
                "0x".to_owned()
            };

            let resp_body = serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result_hex,
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });

    let rpc = EvmRpcClient::new(format!("http://{addr}"), None, 2).unwrap();
    let config = test_config();
    let market = test_market();
    let hash = format!("0x{:064x}", 1);

    let err = seed_orders(&rpc, &config, &market, &hash, 3)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("exceeded 3 orders"),
        "unexpected error: {err:#}"
    );

    let walked = seed_orders(&rpc, &config, &market, &hash, 4).await.unwrap();
    assert_eq!(walked.orders.len(), 4);
    assert_eq!(walked.bid_min_tick, Some(1));
    assert_eq!(walked.ask_max_tick, None);
    server.abort();
}
