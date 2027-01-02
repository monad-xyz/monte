use super::archive::Payload;
use super::config::{RecordedMarket, market_requests};
use super::parse::Book;
use super::run_from_env;
use crate::recorder_common::now_timestamp_ns;
use crate::replay::HistoricalMarketDataReader;
use crate::test_env::{
    archived_rows, captured_envelopes, capturing_nats, run_until_done, segment_definition,
    segment_files, serve_json, with_recorder_env,
};
use futures_util::{SinkExt, StreamExt};
use monte_core::{InstrumentId, Side};
use monte_engine::MarketDataPacket;
use monte_venues::pendle_lob::{MarketDefinition, socket_room};
use serde_json::{Value as JsonValue, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::time::Duration;
use tokio_tungstenite::tungstenite::Message;

const SUSDE_MARKET: &str = "0x9bf15c1824a4158d6f9c4ba8a19819e700f5e88b";
const USDAT_MARKET: &str = "0x88c5d8a908834e44b421cb67aec9a931782f9538";
const SUSDE: &str = "PENDLELOB.143.SUSDE_28JAN2027_9BF15C";
const USDAT: &str = "PENDLELOB.143.USDAT_14JAN2027_88C5D8";

/// Every archived row under `root`, in time order.
fn rows(root: &Path) -> Vec<JsonValue> {
    segment_files(&root.join("market_data/pendlelob/events"))
        .iter()
        .flat_map(|path| archived_rows(path))
        .collect()
}

/// What replay reads back from the archive under `root`, after checking that
/// the `envelopes` published live held the same packets.
fn replayed_as_published(
    root: &Path,
    published: &std::sync::Mutex<Vec<Vec<u8>>>,
    envelopes: usize,
) -> Vec<MarketDataPacket> {
    let live = captured_envelopes(published, SUSDE, envelopes);
    let sequences: Vec<_> = live
        .iter()
        .map(|envelope| envelope.meta.publisher_sequence.unwrap())
        .collect();
    assert_eq!(sequences, (0..envelopes as u64).collect::<Vec<_>>());
    let live: Vec<_> = live.into_iter().filter_map(|env| env.packet).collect();
    let replayed = HistoricalMarketDataReader::new(Some(root.join("market_data")))
        .unwrap()
        .load_packets(&InstrumentId::from(SUSDE), 0, i64::MAX as u64 / 2)
        .unwrap();
    assert_eq!(live, replayed, "live packets are the packets replay builds");
    replayed
}

/// The payloads of the archived on-chain fills.
fn fills(root: &Path) -> Vec<JsonValue> {
    rows(root)
        .into_iter()
        .filter(|row| row["eventType"] == "Fill")
        .map(|mut row| row["payload"].take())
        .collect()
}

fn susde_api_json() -> JsonValue {
    json!({
        "chainId": 143,
        "address": SUSDE_MARKET,
        "expiry": "2027-01-28T00:00:00.000Z",
        "pt": {
            "address": "0x39148079bca3abf3f3b40f6f1c1b1ae1f2927d13",
            "symbol": "PT-sUSDE-28JAN2027",
            "decimals": 18
        },
        "yt": {
            "address": "0xd0d72f0a23031dd3c7994fe340aa8551736c4efd",
            "symbol": "YT-sUSDE-28JAN2027",
            "decimals": 18
        },
        "sy": {
            "address": "0xd1279361528c3c4588506e1746f81175dfa5f64e",
            "symbol": "SY-sUSDE",
            "decimals": 18
        },
        "accountingAsset": {
            "address": "0x5d3a1ff2b6bab83b63cd9ad0787074081a52ef34",
            "symbol": "USDe",
            "decimals": 18
        },
        "isWhitelistedLimitOrder": true
    })
}

fn usdat_api_json() -> JsonValue {
    json!({
        "chainId": 143,
        "address": USDAT_MARKET,
        "expiry": "2027-01-14T00:00:00.000Z",
        "pt": {
            "address": "0x1111111111111111111111111111111111111111",
            "symbol": "PT-USDat-14JAN2027",
            "decimals": 6
        },
        "yt": {
            "address": "0x2222222222222222222222222222222222222222",
            "symbol": "YT-USDat-14JAN2027",
            "decimals": 6
        },
        "sy": {
            "address": "0x3333333333333333333333333333333333333333",
            "symbol": "SY-USDat",
            "decimals": 6
        },
        "accountingAsset": {
            "address": "0x4444444444444444444444444444444444444444",
            "symbol": "USDat",
            "decimals": 6
        },
        "isWhitelistedLimitOrder": true
    })
}

#[derive(Clone)]
struct RoomScript {
    frames: Vec<String>,
    close_after: bool,
}

async fn accept_room(
    stream: tokio::net::TcpStream,
) -> (
    tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    String,
) {
    let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
    socket
        .send(Message::Text(
            r#"0{"sid":"eio1","upgrades":[],"pingInterval":25000,"pingTimeout":20000,"maxPayload":16384}"#
                .into(),
        ))
        .await
        .unwrap();
    let connect = socket.next().await.unwrap().unwrap();
    assert_eq!(connect.into_text().unwrap().as_str(), "40/pendle-v2,");
    socket
        .send(Message::Text(r#"40/pendle-v2,{"sid":"sio1"}"#.into()))
        .await
        .unwrap();
    let sub = socket.next().await.unwrap().unwrap();
    let sub_text = sub.into_text().unwrap();
    let room_json = sub_text
        .strip_prefix("42/pendle-v2,")
        .expect("expected Socket.IO subscribe packet");
    let parsed: Vec<String> = serde_json::from_str(room_json).unwrap();
    assert_eq!(parsed[0], "subscribe");
    let room = &parsed[1];

    // Exercise Engine.IO heartbeat before delivering snapshots.
    socket.send(Message::Text("2".into())).await.unwrap();
    let pong = socket.next().await.unwrap().unwrap();
    assert_eq!(pong.into_text().unwrap().as_str(), "3");

    (socket, room.clone())
}

async fn serve_fake_socketio(scripts: HashMap<String, RoomScript>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let ready = Arc::new(tokio::sync::Barrier::new(scripts.len().max(1)));
    let scripts = Arc::new(scripts);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let scripts = Arc::clone(&scripts);
            let ready = Arc::clone(&ready);
            tokio::spawn(async move {
                let (mut socket, room) = accept_room(stream).await;
                if let Some(script) = scripts.get(&room) {
                    for frame in &script.frames {
                        socket
                            .send(Message::Text(frame.clone().into()))
                            .await
                            .unwrap();
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    ready.wait().await;
                    if script.close_after {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        let _ = socket.send(Message::Close(None)).await;
                    }
                }
                while socket.next().await.is_some() {}
            });
        }
    });
    url
}

fn susde_frame(pt_ask_notional: &str, pt_bid_notional: &str) -> String {
    format!(
        "42/pendle-v2,[\"order-book\",{{\
         \"longYieldEntries\":[{{\"impliedApy\":0.0477,\"pySize\":\"1000000000000000000000\",\"notionalSize\":\"{pt_ask_notional}\"}}],\
         \"shortYieldEntries\":[{{\"impliedApy\":0.0515,\"pySize\":\"2000000000000000000000\",\"notionalSize\":\"{pt_bid_notional}\"}}]\
         }}]"
    )
}

#[test]
fn a_market_is_listed_once_at_a_precision_pendle_offers() {
    let market = |address: &str, precision_decimal| RecordedMarket {
        chain_id: 143,
        market_address: address.to_owned(),
        precision_decimal,
        expected_instrument: Some(SUSDE.to_owned()),
    };
    let requests = market_requests(vec![market(SUSDE_MARKET, 3)]).unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].expected_instrument.as_deref(), Some(SUSDE));

    // Pendle only has rooms for precisions 0 to 3.
    for precision in [-3, -1, 4] {
        assert!(market_requests(vec![market(SUSDE_MARKET, precision)]).is_err());
    }

    // A second precision or another spelling of the address is the same market.
    let upper = SUSDE_MARKET.replace("bf", "BF");
    for second in [market(&upper, 3), market(SUSDE_MARKET, 1)] {
        let error = market_requests(vec![market(SUSDE_MARKET, 3), second]).unwrap_err();
        assert!(error.to_string().contains("listed twice"), "{error:#}");
    }
    assert!(market_requests(Vec::new()).is_err());

    // Entries written for the old PT and YT books must be updated.
    for key in ["kind", "expected_pt_instrument", "expected_yt_instrument"] {
        let entry = json!({"chain_id": 143, "market_address": SUSDE_MARKET, key: "pt"});
        assert!(
            serde_json::from_value::<RecordedMarket>(entry).is_err(),
            "{key}"
        );
    }
}

#[test]
fn books_are_archived_as_sent_and_published_and_replayed_in_yield() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let rest_url = runtime.block_on(serve_json(|_, _| (200, susde_api_json())));
    // A normal book, a crossed one with a repeated rate and a zero size, and
    // one that leaves a side out.
    let books = [
        json!({
            "longYieldEntries": [
                {"impliedApy": 0.0477, "pySize": "1456517223047010558698725",
                 "notionalSize": "1448618664617748231694101",
                 "incentiveQualifiedPySize": "1456517223047010558698725"},
                {"impliedApy": 0.04765, "pySize": "184641172216517523197836",
                 "notionalSize": "183640757660965565076994",
                 "incentiveQualifiedPySize": "0"},
            ],
            "shortYieldEntries": [
                {"impliedApy": 0.05149, "pySize": "1713086193170461909080165",
                 "notionalSize": "1703078001140680092114863",
                 "incentiveQualifiedPySize": null},
            ],
        }),
        json!({
            "longYieldEntries": [
                {"impliedApy": 0.06, "pySize": "3", "notionalSize": "2",
                 "incentiveQualifiedPySize": null},
                {"impliedApy": 0.06, "pySize": "0", "notionalSize": "0",
                 "incentiveQualifiedPySize": null},
            ],
            "shortYieldEntries": [
                {"impliedApy": 0.05, "pySize": "1", "notionalSize": "1",
                 "incentiveQualifiedPySize": null},
            ],
        }),
        json!({"longYieldEntries": null, "shortYieldEntries": []}),
    ];
    let frames = books
        .iter()
        .map(|book| {
            let mut sent = book.clone();
            sent.as_object_mut()
                .unwrap()
                .retain(|_, side| !side.is_null());
            format!(r#"42/pendle-v2,["order-book",{sent}]"#)
        })
        .collect();
    let ws_url = runtime.block_on(serve_fake_socketio(HashMap::from([(
        socket_room(143, SUSDE_MARKET, 3),
        RoomScript {
            frames,
            close_after: true,
        },
    )])));

    let (nats_url, published) = capturing_nats();
    with_recorder_env(
        "pendle_lob_raw_books",
        &[json!({
            "chain_id": 143,
            "market_address": SUSDE_MARKET,
            "expected_instrument": SUSDE,
        })],
        &[
            ("PENDLE_LOB_REST_URL", Some(rest_url.as_str())),
            ("PENDLE_LOB_WS_URL", Some(ws_url.as_str())),
            ("PENDLE_LOB_ENABLE_FILLS", Some("false")),
            ("MARKET_DATA_NATS_URL", Some(nats_url.as_str())),
        ],
        |root| {
            run_until_done(&runtime, run_from_env).expect_err("closed by server");
            let dir = format!("market_data/pendlelob/events/143_{SUSDE_MARKET}");
            let files = segment_files(&root.join(dir));
            assert_eq!(files.len(), 1);
            let definition: MarketDefinition = segment_definition(&files[0]);
            assert_eq!(definition.instrument, SUSDE);
            assert_eq!(definition.schema_version, 2);

            let rows = rows(root);
            assert_eq!(rows.len(), books.len());
            for (index, (row, sent)) in rows.iter().zip(&books).enumerate() {
                assert_eq!(&row["payload"], sent, "book {index}");
                assert_eq!(row["eventType"], "Book");
                assert_eq!(row["sequenceNumber"], index);
                assert_eq!(row["symbol"], "143.SUSDE_28JAN2027_9BF15C");
                assert_eq!(row["precisionDecimal"], 3);
                assert_eq!(row["timestampNs"], row["receivedTimestampNs"]);
            }

            let packets = replayed_as_published(root, &published, books.len());
            let levels: Vec<_> = packets
                .iter()
                .map(|packet| {
                    let book = packet.updates()[0].as_book_snapshot().unwrap();
                    let side = |levels: &[monte_feed::FeedBookLevel]| -> Vec<_> {
                        levels.iter().map(|l| (l.price, l.quantity())).collect()
                    };
                    (side(&book.bids), side(&book.asks))
                })
                .collect();
            assert_eq!(
                levels,
                [
                    (
                        vec![
                            (0.0477, 1_456_517.223_047_010_6),
                            (0.04765, 184_641.172_216_517_53)
                        ],
                        vec![(0.05149, 1_713_086.193_170_461_9)],
                    ),
                    (vec![(0.06, 3e-18)], vec![(0.05, 1e-18)]),
                    (vec![], vec![]),
                ]
            );
        },
    );
}

#[test]
fn multi_market_isolates_rooms_and_exits_when_any_connection_closes() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let rest_url = runtime.block_on(serve_json(|target, _| match target {
        "/v1/143/markets/0x9bf15c1824a4158d6f9c4ba8a19819e700f5e88b" => (200, susde_api_json()),
        "/v1/143/markets/0x88c5d8a908834e44b421cb67aec9a931782f9538" => (200, usdat_api_json()),
        _ => (404, json!({"error": "not found"})),
    }));

    let mut scripts = HashMap::new();
    // sUSDe stays open; USDat closes after sending one 6-decimal snapshot.
    scripts.insert(
        socket_room(143, SUSDE_MARKET, 3),
        RoomScript {
            frames: vec![susde_frame(
                "995000000000000000000",
                "1988000000000000000000",
            )],
            close_after: false,
        },
    );
    scripts.insert(
        socket_room(143, USDAT_MARKET, 3),
        RoomScript {
            frames: vec![
                "42/pendle-v2,[\"order-book\",{\
                 \"longYieldEntries\":[{\"impliedApy\":0.0701,\"pySize\":\"19728383941\",\"notionalSize\":\"19623929475\"}],\
                 \"shortYieldEntries\":[{\"impliedApy\":0.0710,\"pySize\":\"2734440717\",\"notionalSize\":\"2719787700\"}]\
                 }]"
                .to_owned(),
            ],
            close_after: true,
        },
    );
    let ws_url = runtime.block_on(serve_fake_socketio(scripts));

    with_recorder_env(
        "pendle_lob_multi_market",
        &[
            json!({"chain_id": 143, "market_address": SUSDE_MARKET}),
            json!({"chain_id": 143, "market_address": USDAT_MARKET}),
        ],
        &[
            ("PENDLE_LOB_REST_URL", Some(rest_url.as_str())),
            ("PENDLE_LOB_WS_URL", Some(ws_url.as_str())),
            ("PENDLE_LOB_ENABLE_FILLS", Some("false")),
        ],
        |root| {
            // Must fail fast as soon as USDat's connection closes even though sUSDe is still open.
            run_until_done(&runtime, run_from_env)
                .expect_err("closing one market connection must exit the recorder");

            let files = segment_files(&root.join("market_data/pendlelob"));
            let mut recorded: Vec<_> = files
                .iter()
                .map(|path| {
                    let definition: MarketDefinition = segment_definition(path);
                    let rows = archived_rows(path);
                    assert_eq!(rows.len(), 1, "{path:?}");
                    let size = rows[0]["payload"]["longYieldEntries"][0]["pySize"].clone();
                    (definition.instrument, size)
                })
                .collect();
            recorded.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(
                recorded,
                [
                    (SUSDE.to_owned(), json!("1000000000000000000000")),
                    (USDAT.to_owned(), json!("19728383941")),
                ]
            );
        },
    );
}

#[test]
fn malformed_socket_type_returns_an_error() {
    assert!(super::parse::parse_wire_frame("4é").is_err());
}

#[test]
fn a_stalled_upgrade_does_not_block_another_subscription() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let rest = runtime.block_on(serve_json(|target, _| match target {
        "/v1/143/markets/0x9bf15c1824a4158d6f9c4ba8a19819e700f5e88b" => (200, susde_api_json()),
        _ => (200, usdat_api_json()),
    }));
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let (subscribed, mut observed) = tokio::sync::oneshot::channel();
    runtime.spawn(async move {
        let (first, _) = listener.accept().await.unwrap();
        let (_stalled, _) = listener.accept().await.unwrap();
        let (_socket, _) = accept_room(first).await;
        subscribed.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    with_recorder_env(
        "pendle_lob_upgrade",
        &[
            json!({"chain_id":143,"market_address":SUSDE_MARKET}),
            json!({"chain_id":143,"market_address":USDAT_MARKET}),
        ],
        &[
            ("PENDLE_LOB_REST_URL", Some(&rest)),
            ("PENDLE_LOB_WS_URL", Some(&url)),
            ("PENDLE_LOB_ENABLE_FILLS", Some("false")),
            ("PENDLE_LOB_SILENCE_SECONDS", Some("10")),
        ],
        |_| {
            let err = run_until_done(&runtime, run_from_env).unwrap_err();
            assert!(
                err.to_string().contains("websocket connection timed out"),
                "{err:#}"
            );
            observed
                .try_recv()
                .expect("first room must finish subscribing");
        },
    );
}

/// Pendle sends no book after maturity. One quiet matured market must not stop
/// the others, whether it matures before or while recording.
#[test]
fn a_matured_market_does_not_stop_the_recorder() {
    // Already matured at the start, then maturing while connected. Each run
    // outlasts the silence limit.
    for (seconds_left, silence, run) in [(-3600, "1", "2"), (2, "3", "4")] {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let expiry = (chrono::Utc::now() + chrono::TimeDelta::seconds(seconds_left)).to_rfc3339();
        let rest = runtime.block_on(serve_json(move |_, _| {
            let mut market = susde_api_json();
            market["expiry"] = json!(expiry);
            (200, market)
        }));
        let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        runtime.spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (_socket, _) = accept_room(stream).await;
            std::future::pending::<()>().await;
        });
        with_recorder_env(
            "pendle_lob_matured",
            &[json!({"chain_id": 143, "market_address": SUSDE_MARKET})],
            &[
                ("PENDLE_LOB_REST_URL", Some(&rest)),
                ("PENDLE_LOB_WS_URL", Some(&url)),
                ("PENDLE_LOB_ENABLE_FILLS", Some("false")),
                ("PENDLE_LOB_SILENCE_SECONDS", Some(silence)),
                ("RUN_SECONDS", Some(run)),
            ],
            |_| run_until_done(&runtime, run_from_env).unwrap(),
        );
    }
}

#[test]
fn heartbeats_cannot_keep_a_stalled_book_alive() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let rest = runtime.block_on(serve_json(|_, _| (200, susde_api_json())));
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    runtime.spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (mut socket, _) = accept_room(stream).await;
        for _ in 0..60 {
            if socket.send(Message::Text("2".into())).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    with_recorder_env(
        "pendle_lob_ping",
        &[json!({"chain_id":143,"market_address":SUSDE_MARKET})],
        &[
            ("PENDLE_LOB_REST_URL", Some(&rest)),
            ("PENDLE_LOB_WS_URL", Some(&url)),
            ("PENDLE_LOB_ENABLE_FILLS", Some("false")),
            ("PENDLE_LOB_SILENCE_SECONDS", Some("2")),
        ],
        |_| {
            let err = run_until_done(&runtime, run_from_env).unwrap_err();
            assert!(err.to_string().contains("no order-book"), "{err:#}");
        },
    );
}

#[test]
fn a_book_requires_at_least_one_explicit_array() {
    use super::parse::{WireFrame, parse_wire_frame};
    for invalid in [
        r#"{}"#,
        r#"[[],[]]"#,
        r#"{"shortYieldEntries":[["100","99"]]}"#,
        r#"{"error":"unavailable"}"#,
        r#"{"shortYieldEntries":null,"longYieldEntries":[]}"#,
    ] {
        assert!(parse_wire_frame(&format!(r#"42/pendle-v2,["order-book",{invalid}]"#)).is_err());
    }
    assert!(matches!(
        parse_wire_frame(r#"42/pendle-v2,["order-book",{"shortYieldEntries":[]}]"#).unwrap(),
        WireFrame::OrderBook(_)
    ));
}

#[test]
fn fills_are_archived_with_the_index_at_their_block() {
    use super::fills::order_filled_v2_topic;
    use crate::pendle::events::yt_new_interest_index_topic;
    use std::sync::atomic::{AtomicU64, Ordering};

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let rest = runtime.block_on(serve_json(|_, _| (200, susde_api_json())));
    let ws_url = runtime.block_on(serve_fake_socketio(HashMap::from([(
        socket_room(143, SUSDE_MARKET, 3),
        RoomScript {
            frames: vec![susde_frame(
                "994500000000000000000",
                "1988200000000000000000",
            )],
            close_after: false,
        },
    )])));

    let yt_addr = "0xd0d72f0a23031dd3c7994fe340aa8551736c4efd";
    let fill_topic = order_filled_v2_topic().to_owned();
    let index_topic = yt_new_interest_index_topic().to_owned();
    let head_calls = Arc::new(AtomicU64::new(0));
    let head_calls_rpc = head_calls.clone();
    let eth_calls = Arc::new(AtomicU64::new(0));
    let eth_calls_rpc = eth_calls.clone();
    let block101_logs_calls = Arc::new(AtomicU64::new(0));
    let block101_logs_calls_rpc = block101_logs_calls.clone();

    // Mock JSON-RPC:
    // - Block 100 (startup): YT.pyIndexCurrent() = 1.00e18
    // - Block 101: first eth_getLogs returns transient RPC -32602 head skew
    //   (testing retry without advancing last_block), second returns
    //   NewInterestIndex (pyIndex = 1.10e18) at logIndex 0x2 followed by
    //   SY_FOR_PT OrderFilledV2 at logIndex 0x4 (900 SY -> 990 accountingAsset, 1000 PT -> 0.99).
    // - Block 102: no NewInterestIndex in block (simulating an off-watch AMM bump),
    //   eth_call refreshes pyIndex to 1.20e18, PT_FOR_SY OrderFilledV2 (800 SY -> 960 accountingAsset,
    //   1000 PT -> 0.96). Block 103 repeats the fill in the same poll,
    //   with a distinct block timestamp but the same receive time.
    let rpc_url = runtime.block_on(serve_json(move |_, body| {
        let method = body
            .get("method")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let id = body.get("id").cloned().unwrap_or(json!(1));
        if method == "eth_getLogs"
            && body["params"][0]["blockHash"].as_str().is_some_and(|h| h.ends_with("0101"))
            && body["params"][0]["topics"][0]
                .as_str()
                .is_some_and(|t| t.eq_ignore_ascii_case(&fill_topic))
            && block101_logs_calls_rpc.fetch_add(1, Ordering::SeqCst) == 0
        {
            return (
                200,
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32602,
                        "message": "block range extends beyond current head block"
                    }
                }),
            );
        }
        let result = match method {
            "eth_chainId" => json!("0x8f"), // 143
            "eth_getCode" => json!("0x60806040"),
            "eth_getBlockByNumber" => {
                let tag = body["params"][0].as_str().unwrap_or("latest");
                let h100 = "0x0000000000000000000000000000000000000000000000000000000000000100";
                let h101 = "0x0000000000000000000000000000000000000000000000000000000000000101";
                let h102 = "0x0000000000000000000000000000000000000000000000000000000000000102";
                let h103 = "0x0000000000000000000000000000000000000000000000000000000000000103";
                let h99 = "0x0000000000000000000000000000000000000000000000000000000000000099";
                let hdr = |num: &str, hash: &str, parent: &str| {
                    json!({"number": num, "hash": hash, "parentHash": parent, "timestamp": num})
                };
                match tag {
                    "latest" => {
                        let n = head_calls_rpc.fetch_add(1, Ordering::SeqCst);
                        match n {
                            0 => hdr("0x64", h100, h99), // 100
                            1 | 2 => hdr("0x65", h101, h100), // 101 (twice so transient -32602 retries)
                            _ => hdr("0x67", h103, h102), // 102 and 103 together
                        }
                    }
                    "0x64" => hdr("0x64", h100, h99),
                    "0x65" => hdr("0x65", h101, h100),
                    "0x66" => hdr("0x66", h102, h101),
                    "0x67" => hdr("0x67", h103, h102),
                    _ => JsonValue::Null,
                }
            }
            "eth_call" => {
                let n = eth_calls_rpc.fetch_add(1, Ordering::SeqCst);
                if n == 1 {
                    // Historical state is temporarily unavailable. A retry at
                    // latest would see a future index of 1.25 instead of 1.20.
                    return (200, json!({"jsonrpc":"2.0","id":id,"error":{
                        "code": -32000, "message":"state temporarily unavailable"
                    }}));
                }
                let idx = match body["params"][1].as_str() {
                    Some("latest") if n == 0 => 1_000_000_000_000_000_000u128,
                    _ if body["params"][1]["blockHash"].as_str().is_some_and(|h| h.ends_with("0102"))
                        && body["params"][1]["requireCanonical"] == true => 1_200_000_000_000_000_000,
                    _ => 1_250_000_000_000_000_000,
                };
                json!(format!("0x{idx:064x}"))
            }
            "eth_getLogs" => {
                let filter = &body["params"][0];
                let hash = filter["blockHash"].as_str().unwrap();
                let topic0 = filter["topics"][0].as_str().unwrap_or_default();
                if topic0.eq_ignore_ascii_case(&fill_topic) {
                    let amount = 1_000_000_000_000_000_000_000;
                    if hash.ends_with("0101") {
                        json!([make_susde_fill_log(
                            "0x65", hash, &format!("0x{}", "a".repeat(64)), "0x4", 0,
                            900_000_000_000_000_000_000, amount, 900_000_000_000_000_000_000,
                        )])
                    } else {
                        let (number, tx) = if hash.ends_with("0102") {
                            ("0x66", "b")
                        } else {
                            ("0x67", "c")
                        };
                        json!([make_susde_fill_log(
                            number, hash, &format!("0x{}", tx.repeat(64)), "0x1", 1,
                            amount, 800_000_000_000_000_000_000, 800_000_000_000_000_000_000,
                        )])
                    }
                } else if topic0.eq_ignore_ascii_case(&index_topic) && hash.ends_with("0101") {
                    // pyIndex updated to 1.10e18 BEFORE logIndex 0x4 on block 101 only
                    json!([{
                        "address": yt_addr,
                        "topics": [
                            index_topic,
                            format!("0x{:064x}", 1_100_000_000_000_000_000u128),
                        ],
                        "data": "0x",
                        "blockNumber": "0x65",
                        "transactionIndex": "0x0",
                        "logIndex": "0x2",
                        "transactionHash": "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        "removed": false,
                    }])
                } else {
                    json!([])
                }
            }
            other => panic!("unexpected rpc method {other}"),
        };
        (200, json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }));

    let (nats_url, published) = capturing_nats();
    with_recorder_env(
        "pendle_lob_fills",
        &[json!({"chain_id":143,"market_address":SUSDE_MARKET})],
        &[
            ("PENDLE_LOB_REST_URL", Some(&rest)),
            ("PENDLE_LOB_WS_URL", Some(&ws_url)),
            ("PENDLE_LOB_ENABLE_FILLS", Some("true")),
            ("MARKET_DATA_NATS_URL", Some(nats_url.as_str())),
            ("PENDLE_LOB_FILLS_POLL_MS", Some("50")),
            ("RPC_URL", Some(&rpc_url)),
            ("RPC_WEBSOCKET_URL", None),
            ("RUN_SECONDS", Some("1")),
        ],
        |root| {
            run_until_done(&runtime, run_from_env).unwrap();

            let rows = rows(root);
            let sequences: Vec<_> = rows.iter().map(|row| &row["sequenceNumber"]).collect();
            assert_eq!(
                sequences,
                [0, 1, 2, 2],
                "one book and three fills, two in one envelope: {rows:#?}"
            );
            let times: Vec<_> = rows
                .iter()
                .map(|row| row["receivedTimestampNs"].as_i64().unwrap())
                .collect();
            assert!(times.is_sorted());
            let filled: Vec<_> = rows
                .iter()
                .filter(|row| row["eventType"] == "Fill")
                .collect();
            let block_times: Vec<_> = filled.iter().map(|row| &row["timestampNs"]).collect();
            assert_eq!(
                block_times,
                [101_000_000_000u64, 102_000_000_000, 103_000_000_000]
            );
            // Blocks 102 and 103 arrived in one poll.
            assert_eq!(
                filled[1]["receivedTimestampNs"],
                filled[2]["receivedTimestampNs"]
            );

            let fill = |kind, net_in, net_out, index, block, log, tx: &str| {
                json!({
                    "orderHash": format!("0x{:064x}", 1),
                    "orderType": kind,
                    "token": "0xd1279361528c3c4588506e1746f81175dfa5f64e",
                    "netInputFromMaker": net_in,
                    "netOutputToMaker": net_out,
                    "feeAmount": "0",
                    "notionalVolume": if kind == 0 { net_in } else { net_out },
                    "maker": "0x1111111111111111111111111111111111111111",
                    "taker": "0x888888888889758f76e7103c6cbf23abbf58f946",
                    "pyIndex": index,
                    "blockNumber": block,
                    "transactionIndex": 0,
                    "logIndex": log,
                    "transactionHash": format!("0x{}", tx.repeat(64)),
                })
            };
            let (pt, sy_900, sy_800) = (
                "1000000000000000000000",
                "900000000000000000000",
                "800000000000000000000",
            );
            assert_eq!(
                fills(root),
                [
                    fill(0, sy_900, pt, "1100000000000000000", 101, 4, "a"),
                    fill(1, pt, sy_800, "1200000000000000000", 102, 1, "b"),
                    fill(1, pt, sy_800, "1200000000000000000", 103, 1, "c"),
                ]
            );

            let packets = replayed_as_published(root, &published, 3);
            let trades: Vec<_> = packets[1..]
                .iter()
                .flat_map(MarketDataPacket::updates)
                .map(|update| {
                    let trade = update.as_trade_update().unwrap();
                    (trade.side, trade.size, update.header.venue_timestamp_ns)
                })
                .collect();
            // The maker who bought PT sold yield, so that taker bought it.
            assert_eq!(
                trades,
                [
                    (Side::Buy, 1_000.0, Some(101_000_000_000)),
                    (Side::Sell, 1_000.0, Some(102_000_000_000)),
                    (Side::Sell, 1_000.0, Some(103_000_000_000)),
                ]
            );
        },
    );
}

#[test]
fn fill_watcher_fails_closed_on_chain_id_mismatch() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let rest = runtime.block_on(serve_json(|_, _| (200, susde_api_json())));
    let ws_url = runtime.block_on(serve_fake_socketio(HashMap::from([(
        socket_room(143, SUSDE_MARKET, 3),
        RoomScript {
            frames: vec![susde_frame(
                "994500000000000000000",
                "1988200000000000000000",
            )],
            close_after: false,
        },
    )])));
    // Wrong chainId (1 instead of 143)
    let bad_rpc = runtime.block_on(serve_json(|_, body| {
        let id = body.get("id").cloned().unwrap_or(json!(1));
        (200, json!({"jsonrpc": "2.0", "id": id, "result": "0x1"}))
    }));
    with_recorder_env(
        "pendle_lob_bad_chain",
        &[json!({"chain_id":143,"market_address":SUSDE_MARKET})],
        &[
            ("PENDLE_LOB_REST_URL", Some(&rest)),
            ("PENDLE_LOB_WS_URL", Some(&ws_url)),
            ("PENDLE_LOB_ENABLE_FILLS", Some("true")),
            ("RPC_URL", Some(&bad_rpc)),
            ("RPC_WEBSOCKET_URL", None),
        ],
        |_| {
            let err = run_until_done(&runtime, run_from_env).unwrap_err();
            assert!(
                err.to_string().contains("chainId 1, expected 143"),
                "{err:#}"
            );
        },
    );
}

fn make_susde_fill_log(
    block_hex: &str,
    block_hash: &str,
    tx_hash: &str,
    log_index_hex: &str,
    order_type: u64,
    net_in: u128,
    net_out: u128,
    notional: u128,
) -> JsonValue {
    use super::fills::order_filled_v2_topic;
    let yt_addr = "0xd0d72f0a23031dd3c7994fe340aa8551736c4efd";
    let sy_addr = "0xd1279361528c3c4588506e1746f81175dfa5f64e";
    let word = |v: u128| format!("{v:064x}");
    let addr = |s: &str| format!("{:0>64}", s.trim_start_matches("0x"));
    let data = format!(
        "0x{}{}{}{}{}{}{}",
        addr(sy_addr),
        word(net_in),
        word(net_out),
        word(0),
        word(notional),
        addr("0x1111111111111111111111111111111111111111"),
        addr("0x888888888889758f76e7103c6cbf23abbf58f946"),
    );
    json!({
        "address": monte_venues::pendle_lob::LIMIT_ROUTER,
        "topics": [
            order_filled_v2_topic(),
            format!("0x{:064x}", 1u64),
            format!("0x{order_type:064x}"),
            format!("0x{}", addr(yt_addr)),
        ],
        "data": data,
        "blockNumber": block_hex,
        "blockHash": block_hash,
        "transactionIndex": "0x0",
        "logIndex": log_index_hex,
        "transactionHash": tx_hash,
        "removed": false,
    })
}

fn make_susde_index_log(
    block_hex: &str,
    tx_hash: &str,
    log_index_hex: &str,
    py_index: u128,
) -> JsonValue {
    use crate::pendle::events::yt_new_interest_index_topic;
    let yt_addr = "0xd0d72f0a23031dd3c7994fe340aa8551736c4efd";
    json!({
        "address": yt_addr,
        "topics": [
            yt_new_interest_index_topic(),
            format!("0x{py_index:064x}"),
        ],
        "data": "0x",
        "blockNumber": block_hex,
        "transactionIndex": "0x0",
        "logIndex": log_index_hex,
        "transactionHash": tx_hash,
        "removed": false,
    })
}

/// Record a fill that `received_ns` says arrived then.
fn record_late_fill(app: &mut super::App, received_ns: i64) {
    let log = make_susde_fill_log("0x65", "0x1", "0x2", "0x4", 0, 900, 1_000, 900);
    let min_received_ns = app.last_rotation_ns;
    app.instruments[0]
        .record(
            received_ns,
            min_received_ns,
            Some(101_000_000_000),
            Payload::Fill {
                fill: super::fills::decode_order_filled_v2(&serde_json::from_value(log).unwrap())
                    .unwrap(),
                py_index: 1_000_000_000_000_000_000u64.into(),
            },
        )
        .unwrap();
}

fn recorder_with_archived_book() -> (std::path::PathBuf, super::App, i64, i64) {
    let tmp = std::env::temp_dir().join(format!(
        "monte_pendle_lob_rotation_clamp_{}",
        now_timestamp_ns().unwrap()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    let schema = Box::leak(Box::new(
        apache_avro::Schema::parse_str(include_str!("../../schemas/pendle_lob_event.avsc"))
            .unwrap(),
    ));
    let def = MarketDefinition {
        schema_version: 2,
        instrument: SUSDE.to_owned(),
        chain_id: 143,
        market_address: SUSDE_MARKET.to_owned(),
        sy_address: "0xd1279361528c3c4588506e1746f81175dfa5f64e".to_owned(),
        pt_address: "0x39148079bca3abf3f3b40f6f1c1b1ae1f2927d13".to_owned(),
        yt_address: "0xd0d72f0a23031dd3c7994fe340aa8551736c4efd".to_owned(),
        accounting_asset_address: "0x5d3a1ff2b6bab83b63cd9ad0787074081a52ef34".to_owned(),
        pt_symbol: "PT-sUSDE-28JAN2027".to_owned(),
        sy_symbol: "SY-sUSDE".to_owned(),
        accounting_asset_symbol: "USDe".to_owned(),
        pt_decimals: 18,
        sy_decimals: 18,
        accounting_asset_decimals: 18,
        expiry: 1_801_094_400,
        precision_decimal: 3,
    };
    let inst_cfg = super::config::InstrumentConfig::from_definition(&def).unwrap();
    let cfg = super::config::Config {
        data_dir: tmp.join("pendlelob"),
        ws_url: "ws://127.0.0.1:1".to_owned(),
        run_seconds: None,
        segment_duration: Some(Duration::from_secs(1)),
        avro_codec: crate::recorder_common::AvroCodecChoice::Null,
        silence_limit: Duration::from_secs(5),
        instruments: vec![inst_cfg],
        fill_chains: Vec::new(),
    };
    let mut app = super::App::from_config(
        cfg,
        schema,
        crate::live_publish::BestEffortNatsPublisher::disabled(),
    )
    .unwrap();
    let base_ns = (now_timestamp_ns().unwrap() / 1_000_000_000 + 2) * 1_000_000_000;
    let snap_ts = base_ns + 100_000_000;
    let min_received_ns = app.last_rotation_ns;
    app.instruments[0]
        .record(
            snap_ts,
            min_received_ns,
            None,
            Payload::Book(Book {
                long_yield_entries: Some(Vec::new()),
                short_yield_entries: None,
            }),
        )
        .unwrap();
    app.flush_all().unwrap();
    (tmp, app, base_ns, snap_ts)
}

/// A fill that arrives after a book was published keeps its own packet, even
/// with an older receive time.
#[test]
fn a_late_fill_replays_apart_from_the_book_published_before_it() {
    let (tmp, mut app, _, snap_ts) = recorder_with_archived_book();
    record_late_fill(&mut app, snap_ts - 1);
    app.flush_all().unwrap();
    app.close_writers().unwrap();
    let replayed = HistoricalMarketDataReader::new(Some(tmp.clone()))
        .unwrap()
        .load_packets(&InstrumentId::from(SUSDE), 0, i64::MAX as u64 / 2)
        .unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!(app.instruments[0].live.sequences_taken(), 2);
    let times: Vec<_> = replayed.iter().map(MarketDataPacket::timestamp).collect();
    assert_eq!(times, [snap_ts as u64, snap_ts as u64 + 1]);
}

#[test]
fn delayed_fill_across_segment_rotation_does_not_reopen_finalized_segment() {
    use super::fills::order_filled_v2_topic;
    use crate::pendle::events::yt_new_interest_index_topic;
    use std::sync::atomic::{AtomicU64, Ordering};

    // Part 1: Deterministic lower-bound check on InstrumentRuntime::record after
    // close_expired_writers finalizes a segment.
    let (tmp, mut app, base_ns, _) = recorder_with_archived_book();
    let stale_fill_ts = base_ns + 900_000_000; // inside segment [base, base+1s)
    let rotation_ts = base_ns + 1_050_000_000; // finalizes [base, base+1s)
    app.close_expired_writers(rotation_ts).unwrap();
    // Stale fill from before the rotation must be clamped to >= rotation_ts,
    // landing in the next segment rather than reopening the finalized file.
    record_late_fill(&mut app, stale_fill_ts);
    app.flush_all().unwrap();
    app.close_writers().unwrap();
    let files = segment_files(&tmp.join("pendlelob").join("events"));
    assert_eq!(
        files.len(),
        2,
        "expected 2 distinct finalized segments: {files:?}"
    );
    let late = &archived_rows(&files[1])[0];
    assert_eq!(late["eventType"], "Fill");
    assert_eq!(late["receivedTimestampNs"], rotation_ts);
    assert_eq!(
        late["timestampNs"], 101_000_000_000u64,
        "the block time is kept"
    );
    let _ = std::fs::remove_dir_all(&tmp);

    // Part 2: End-to-end delayed NewInterestIndex RPC response spanning a 1 s
    // segment rotation boundary with no intervening Socket.IO snapshot.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let rest = runtime.block_on(serve_json(|_, _| (200, susde_api_json())));
    let ws_url = runtime.block_on(serve_fake_socketio(HashMap::from([(
        socket_room(143, SUSDE_MARKET, 3),
        RoomScript {
            frames: vec![susde_frame(
                "994500000000000000000",
                "1988200000000000000000",
            )],
            close_after: false,
        },
    )])));
    let fill_topic = order_filled_v2_topic().to_owned();
    let index_topic = yt_new_interest_index_topic().to_owned();
    let head_calls = Arc::new(AtomicU64::new(0));
    let head_calls_rpc = head_calls.clone();
    let rpc_url = runtime.block_on(serve_json(move |_, body| {
        let method = body
            .get("method")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let id = body.get("id").cloned().unwrap_or(json!(1));
        let h99 = "0x0000000000000000000000000000000000000000000000000000000000000099";
        let h100 = "0x0000000000000000000000000000000000000000000000000000000000000100";
        let h101 = "0x0000000000000000000000000000000000000000000000000000000000000101";
        let hdr = |n: &str, h: &str, p: &str| json!({"number": n, "hash": h, "parentHash": p, "timestamp": n});
        let result = match method {
            "eth_chainId" => json!("0x8f"),
            "eth_getCode" => json!("0x60806040"),
            "eth_call" => json!(format!("0x{:064x}", 1_000_000_000_000_000_000u128)),
            "eth_getBlockByNumber" => match body["params"][0].as_str().unwrap_or("latest") {
                "latest" => {
                    if head_calls_rpc.fetch_add(1, Ordering::SeqCst) == 0 {
                        hdr("0x64", h100, h99)
                    } else {
                        hdr("0x65", h101, h100)
                    }
                }
                "0x64" => hdr("0x64", h100, h99),
                "0x65" => hdr("0x65", h101, h100),
                _ => JsonValue::Null,
            },
            "eth_getLogs" => {
                let topic0 = body["params"][0]["topics"][0].as_str().unwrap_or_default();
                let hash = body["params"][0]["blockHash"].as_str().unwrap_or_default();
                if topic0.eq_ignore_ascii_case(&fill_topic) && hash == h101 {
                    json!([make_susde_fill_log(
                        "0x65",
                        h101,
                        "0xdddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
                        "0x4",
                        0,
                        980_000_000_000_000_000_000,
                        1_000_000_000_000_000_000_000,
                        980_000_000_000_000_000_000,
                    )])
                } else if topic0.eq_ignore_ascii_case(&index_topic) && hash == h101 {
                    // Delay index fetch across the 1-second segment rotation boundary.
                    std::thread::sleep(Duration::from_millis(1_300));
                    json!([make_susde_index_log(
                        "0x65",
                        "0xdddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
                        "0x2",
                        1_000_000_000_000_000_000,
                    )])
                } else {
                    json!([])
                }
            }
            other => panic!("unexpected rpc method {other}"),
        };
        (200, json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }));
    with_recorder_env(
        "pendle_lob_delayed_index_rotation",
        &[json!({"chain_id":143,"market_address":SUSDE_MARKET})],
        &[
            ("PENDLE_LOB_REST_URL", Some(&rest)),
            ("PENDLE_LOB_WS_URL", Some(&ws_url)),
            ("PENDLE_LOB_ENABLE_FILLS", Some("true")),
            ("PENDLE_LOB_FILLS_POLL_MS", Some("50")),
            ("RPC_URL", Some(&rpc_url)),
            ("RPC_WEBSOCKET_URL", None),
            // The mock sends one image. Keep the book watchdog beyond the
            // two-second run so it cannot race the rotation test's shutdown.
            ("PENDLE_LOB_SILENCE_SECONDS", Some("5")),
            ("SEGMENT_SECONDS", Some("1")),
            ("RUN_SECONDS", Some("2")),
        ],
        |root| {
            run_until_done(&runtime, run_from_env).unwrap();
            let fills = fills(root);
            assert_eq!(
                fills.len(),
                1,
                "expected delayed fill across rotation: {fills:?}"
            );
            assert_eq!(fills[0]["notionalVolume"], "980000000000000000000");
        },
    );
}

#[test]
fn unacknowledged_ws_subscribe_falls_back_to_http_polling_without_stalling_fills() {
    use super::fills::order_filled_v2_topic;
    use crate::pendle::events::yt_new_interest_index_topic;
    use std::sync::atomic::{AtomicU64, Ordering};

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let rest = runtime.block_on(serve_json(|_, _| (200, susde_api_json())));
    // Push periodic order-book snapshots every 300 ms so the 1 s book silence
    // deadline stays green while eth_subscribe times out at 1 s and falls back
    // to HTTP polling.
    let ws_url = runtime.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                let (mut socket, _) = accept_room(stream).await;
                let frame = susde_frame("994500000000000000000", "1988200000000000000000");
                for _ in 0..20 {
                    if socket
                        .send(Message::Text(frame.clone().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
            }
        });
        url
    });

    // WebSocket RPC server that completes the upgrade, reads eth_subscribe,
    // and never replies.
    let hanging_rpc_ws = runtime.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                let _ = socket.next().await; // consume eth_subscribe, never reply
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });
        url
    });

    let fill_topic = order_filled_v2_topic().to_owned();
    let index_topic = yt_new_interest_index_topic().to_owned();
    let head_calls = Arc::new(AtomicU64::new(0));
    let head_calls_rpc = head_calls.clone();
    let rpc_url = runtime.block_on(serve_json(move |_, body| {
        let method = body
            .get("method")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let id = body.get("id").cloned().unwrap_or(json!(1));
        let h99 = "0x0000000000000000000000000000000000000000000000000000000000000099";
        let h100 = "0x0000000000000000000000000000000000000000000000000000000000000100";
        let h101 = "0x0000000000000000000000000000000000000000000000000000000000000101";
        let hdr = |n: &str, h: &str, p: &str| json!({"number": n, "hash": h, "parentHash": p, "timestamp": n});
        let result = match method {
            "eth_chainId" => json!("0x8f"),
            "eth_getCode" => json!("0x60806040"),
            "eth_call" => json!(format!("0x{:064x}", 1_000_000_000_000_000_000u128)),
            "eth_getBlockByNumber" => match body["params"][0].as_str().unwrap_or("latest") {
                "latest" => {
                    if head_calls_rpc.fetch_add(1, Ordering::SeqCst) == 0 {
                        hdr("0x64", h100, h99)
                    } else {
                        hdr("0x65", h101, h100)
                    }
                }
                "0x64" => hdr("0x64", h100, h99),
                "0x65" => hdr("0x65", h101, h100),
                _ => JsonValue::Null,
            },
            "eth_getLogs" => {
                let topic0 = body["params"][0]["topics"][0].as_str().unwrap_or_default();
                let hash = body["params"][0]["blockHash"].as_str().unwrap_or_default();
                if topic0.eq_ignore_ascii_case(&fill_topic) && hash == h101 {
                    json!([make_susde_fill_log(
                        "0x65",
                        h101,
                        "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                        "0x4",
                        0,
                        970_000_000_000_000_000_000,
                        1_000_000_000_000_000_000_000,
                        970_000_000_000_000_000_000,
                    )])
                } else if topic0.eq_ignore_ascii_case(&index_topic) && hash == h101 {
                    json!([make_susde_index_log(
                        "0x65",
                        "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                        "0x2",
                        1_000_000_000_000_000_000,
                    )])
                } else {
                    json!([])
                }
            }
            other => panic!("unexpected rpc method {other}"),
        };
        (200, json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }));

    with_recorder_env(
        "pendle_lob_unack_ws_sub",
        &[json!({"chain_id":143,"market_address":SUSDE_MARKET})],
        &[
            ("PENDLE_LOB_REST_URL", Some(&rest)),
            ("PENDLE_LOB_WS_URL", Some(&ws_url)),
            ("PENDLE_LOB_ENABLE_FILLS", Some("true")),
            ("PENDLE_LOB_FILLS_POLL_MS", Some("50")),
            ("PENDLE_LOB_SILENCE_SECONDS", Some("1")),
            ("RPC_URL", Some(&rpc_url)),
            ("RPC_WEBSOCKET_URL", Some(&hanging_rpc_ws)),
            ("RUN_SECONDS", Some("2")),
        ],
        |root| {
            run_until_done(&runtime, run_from_env).unwrap();
            let fills = fills(root);
            assert_eq!(
                fills.len(),
                1,
                "HTTP fallback must deliver fills when WS subscribe hangs: {fills:?}"
            );
            assert_eq!(fills[0]["notionalVolume"], "970000000000000000000");
        },
    );
}

#[test]
fn same_height_replacement_block_rescans_canonical_fills_and_deduplicates() {
    use super::fills::order_filled_v2_topic;
    use crate::pendle::events::yt_new_interest_index_topic;
    use std::sync::atomic::{AtomicU64, Ordering};

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let rest = runtime.block_on(serve_json(|_, _| (200, susde_api_json())));
    let ws_url = runtime.block_on(serve_fake_socketio(HashMap::from([(
        socket_room(143, SUSDE_MARKET, 3),
        RoomScript {
            frames: vec![susde_frame(
                "994500000000000000000",
                "1988200000000000000000",
            )],
            close_after: false,
        },
    )])));

    let fill_topic = order_filled_v2_topic().to_owned();
    let index_topic = yt_new_interest_index_topic().to_owned();
    let phase = Arc::new(AtomicU64::new(0));
    let phase_rpc = phase.clone();
    let rpc_url = runtime.block_on(serve_json(move |_, body| {
        let method = body
            .get("method")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let id = body.get("id").cloned().unwrap_or(json!(1));
        let h99 = "0x0000000000000000000000000000000000000000000000000000000000000099";
        let h100 = "0x0000000000000000000000000000000000000000000000000000000000000100";
        let h101a = "0x000000000000000000000000000000000000000000000000000000000001010a";
        let h101b = "0x000000000000000000000000000000000000000000000000000000000001010b";
        let tx_a = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let tx_b = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let hdr = |n: &str, h: &str, p: &str| json!({"number": n, "hash": h, "parentHash": p, "timestamp": n});
        let result = match method {
            "eth_chainId" => json!("0x8f"),
            "eth_getCode" => json!("0x60806040"),
            "eth_call" => json!(format!("0x{:064x}", 1_000_000_000_000_000_000u128)),
            "eth_getBlockByNumber" => match body["params"][0].as_str().unwrap_or("latest") {
                "latest" => {
                    let n = phase_rpc.fetch_add(1, Ordering::SeqCst);
                    match n {
                        0 => hdr("0x64", h100, h99),  // startup at 100
                        1 => hdr("0x65", h101a, h100), // original block 101 (hash A)
                        _ => hdr("0x65", h101b, h100), // same-height replacement block 101 (hash B)
                    }
                }
                "0x64" => hdr("0x64", h100, h99),
                "0x65" => {
                    if phase_rpc.load(Ordering::SeqCst) <= 2 {
                        hdr("0x65", h101a, h100)
                    } else {
                        hdr("0x65", h101b, h100)
                    }
                }
                _ => JsonValue::Null,
            },
            "eth_getLogs" => {
                let topic0 = body["params"][0]["topics"][0].as_str().unwrap_or_default();
                let hash = body["params"][0]["blockHash"].as_str().unwrap_or_default();
                if topic0.eq_ignore_ascii_case(&fill_topic) && [h101a, h101b].contains(&hash) {
                    // Two identical events in tx_a are legitimate. Both shift by
                    // one log in the replacement, which also includes tx_b.
                    let fill_a = |idx: &str| make_susde_fill_log(
                        "0x65", hash, tx_a, idx, 0,
                        990_000_000_000_000_000_000,
                        1_000_000_000_000_000_000_000,
                        990_000_000_000_000_000_000,
                    );
                    if hash == h101a {
                        json!([fill_a("0x4"), fill_a("0x5")])
                    } else {
                        json!([fill_a("0x5"), fill_a("0x6"), make_susde_fill_log(
                            "0x65", hash, tx_b, "0x7", 1,
                            1_000_000_000_000_000_000_000,
                            970_000_000_000_000_000_000,
                            970_000_000_000_000_000_000,
                        )])
                    }
                } else if topic0.eq_ignore_ascii_case(&index_topic) && [h101a, h101b].contains(&hash) {
                    json!([make_susde_index_log(
                        "0x65",
                        tx_a,
                        "0x2",
                        1_000_000_000_000_000_000,
                    )])
                } else {
                    json!([])
                }
            }
            other => panic!("unexpected rpc method {other}"),
        };
        (200, json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }));

    with_recorder_env(
        "pendle_lob_same_height_reorg",
        &[json!({"chain_id":143,"market_address":SUSDE_MARKET})],
        &[
            ("PENDLE_LOB_REST_URL", Some(&rest)),
            ("PENDLE_LOB_WS_URL", Some(&ws_url)),
            ("PENDLE_LOB_ENABLE_FILLS", Some("true")),
            ("PENDLE_LOB_FILLS_POLL_MS", Some("50")),
            ("RPC_URL", Some(&rpc_url)),
            ("RPC_WEBSOCKET_URL", None),
            ("RUN_SECONDS", Some("1")),
        ],
        |root| {
            run_until_done(&runtime, run_from_env).unwrap();
            let fills = fills(root);
            assert_eq!(
                fills.len(),
                3,
                "replacement block fill must be captured and duplicate tx_a skipped: {fills:?}"
            );
            assert_eq!(fills[0]["notionalVolume"], "990000000000000000000");
            assert_eq!(fills[1]["notionalVolume"], "990000000000000000000");
            assert_eq!(fills[2]["notionalVolume"], "970000000000000000000");
        },
    );
}

#[test]
fn ws_ahead_of_http_empty_logs_does_not_skip_block() {
    use super::fills::order_filled_v2_topic;
    use crate::pendle::events::yt_new_interest_index_topic;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let rest = runtime.block_on(serve_json(|_, _| (200, susde_api_json())));
    let ws_url = runtime.block_on(serve_fake_socketio(HashMap::from([(
        socket_room(143, SUSDE_MARKET, 3),
        RoomScript {
            frames: vec![susde_frame(
                "994500000000000000000",
                "1988200000000000000000",
            )],
            close_after: false,
        },
    )])));

    let http_caught_up = Arc::new(AtomicBool::new(false));
    let http_caught_up_ws = http_caught_up.clone();
    let http_caught_up_rpc = http_caught_up.clone();

    // Fake newHeads WS announces block 101 immediately while HTTP is still at 100.
    let rpc_ws_url = runtime.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                let _ = socket.next().await; // eth_subscribe
                socket
                    .send(Message::Text(
                        json!({"jsonrpc": "2.0", "id": 1, "result": "0xsub1"})
                            .to_string()
                            .into(),
                    ))
                    .await
                    .unwrap();
                // Push head 101 while HTTP is still lagging at 100.
                socket
                    .send(Message::Text(
                        json!({
                            "jsonrpc": "2.0",
                            "method": "eth_subscription",
                            "params": {
                                "subscription": "0xsub1",
                                "result": {"number": "0x65"}
                            }
                        })
                        .to_string()
                        .into(),
                    ))
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(250)).await;
                http_caught_up_ws.store(true, Ordering::SeqCst);
                while socket.next().await.is_some() {}
            }
        });
        url
    });

    let fill_topic = order_filled_v2_topic().to_owned();
    let index_topic = yt_new_interest_index_topic().to_owned();
    let block101_calls = Arc::new(AtomicU64::new(0));
    let block101_calls_rpc = block101_calls.clone();
    let missing_header = AtomicBool::new(true);
    // After one missing header a fresh replica serves every header.
    // A lagging replica would return
    // an empty range, but reports an unknown block for a hash-bound request.
    let rpc_url = runtime.block_on(serve_json(move |_, body| {
        let method = body
            .get("method")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let id = body.get("id").cloned().unwrap_or(json!(1));
        let h99 = "0x0000000000000000000000000000000000000000000000000000000000000099";
        let h100 = "0x0000000000000000000000000000000000000000000000000000000000000100";
        let h101 = "0x0000000000000000000000000000000000000000000000000000000000000101";
        let tx_c = "0xcccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
        let hdr = |n: &str, h: &str, p: &str| json!({"number": n, "hash": h, "parentHash": p, "timestamp": n});
        let caught_up = http_caught_up_rpc.load(Ordering::SeqCst);
        let result = match method {
            "eth_chainId" => json!("0x8f"),
            "eth_getCode" => json!("0x60806040"),
            "eth_call" => json!(format!("0x{:064x}", 1_000_000_000_000_000_000u128)),
            "eth_getBlockByNumber" => match body["params"][0].as_str().unwrap_or("latest") {
                "latest" => {
                    if caught_up {
                        hdr("0x65", h101, h100)
                    } else {
                        hdr("0x64", h100, h99)
                    }
                }
                "0x64" => hdr("0x64", h100, h99),
                "0x65" => {
                    if caught_up && !missing_header.swap(false, Ordering::SeqCst) {
                        hdr("0x65", h101, h100)
                    } else {
                        JsonValue::Null
                    }
                }
                _ => JsonValue::Null,
            },
            "eth_getLogs" => {
                let topic0 = body["params"][0]["topics"][0].as_str().unwrap_or_default();
                let hash = body["params"][0]["blockHash"].as_str().unwrap_or_default();
                if topic0.eq_ignore_ascii_case(&fill_topic) && hash == h101 {
                    let call = block101_calls_rpc.fetch_add(1, Ordering::SeqCst) + 1;
                    if !caught_up || call == 1 {
                        return (200, json!({"jsonrpc":"2.0","id":id,"error":{
                            "code": -32000, "message":"unknown block"
                        }}));
                    } else {
                        json!([make_susde_fill_log(
                            "0x65",
                            h101,
                            tx_c,
                            "0x4",
                            0,
                            980_000_000_000_000_000_000,
                            1_000_000_000_000_000_000_000,
                            980_000_000_000_000_000_000,
                        )])
                    }
                } else if topic0.eq_ignore_ascii_case(&index_topic) && hash == h101 {
                    json!([make_susde_index_log(
                        "0x65",
                        tx_c,
                        "0x2",
                        1_000_000_000_000_000_000,
                    )])
                } else {
                    json!([])
                }
            }
            other => panic!("unexpected rpc method {other}"),
        };
        (200, json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }));

    with_recorder_env(
        "pendle_lob_ws_http_skew_empty",
        &[json!({"chain_id":143,"market_address":SUSDE_MARKET})],
        &[
            ("PENDLE_LOB_REST_URL", Some(&rest)),
            ("PENDLE_LOB_WS_URL", Some(&ws_url)),
            ("PENDLE_LOB_ENABLE_FILLS", Some("true")),
            ("PENDLE_LOB_FILLS_POLL_MS", Some("50")),
            ("RPC_URL", Some(&rpc_url)),
            ("RPC_WEBSOCKET_URL", Some(&rpc_ws_url)),
            ("RUN_SECONDS", Some("1")),
        ],
        |root| {
            run_until_done(&runtime, run_from_env).unwrap();
            assert_eq!(block101_calls.load(Ordering::SeqCst), 2);
            let fills = fills(root);
            assert_eq!(
                fills.len(),
                1,
                "block 101 fill must not be skipped during WS/HTTP empty-logs skew: {fills:?}"
            );
            assert_eq!(fills[0]["notionalVolume"], "980000000000000000000");
        },
    );
}

#[tokio::test]
async fn advancing_http_cursor_stays_live_behind_ws_then_times_out_when_stalled() {
    use super::fills::{ChainFillConfig, WatchedTarget, spawn_fill_watchers};
    use std::sync::atomic::{AtomicU64, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket.next().await.unwrap().unwrap();
        for msg in [
            json!({"jsonrpc":"2.0","id":1,"result":"0xsub1"}),
            json!({"jsonrpc":"2.0","method":"eth_subscription","params":{
                "subscription":"0xsub1","result":{"number":"0x200"}
            }}),
        ] {
            socket
                .send(Message::Text(msg.to_string().into()))
                .await
                .unwrap();
        }
        while socket.next().await.is_some() {}
    });
    let height = Arc::new(AtomicU64::new(100));
    let next = height.clone();
    let http_url = serve_json(move |_, body| {
        let result = match body["method"].as_str().unwrap() {
            "eth_chainId" => json!("0x8f"),
            "eth_getCode" => json!("0x6080"),
            "eth_call" => json!(format!("0x{:064x}", 1_000_000_000_000_000_000u128)),
            "eth_getBlockByNumber" => {
                let tag = body["params"][0].as_str().unwrap();
                let n = if tag == "latest" {
                    next.fetch_add(1, Ordering::SeqCst).min(116)
                } else {
                    u64::from_str_radix(&tag[2..], 16).unwrap()
                };
                json!({"number": format!("0x{n:x}"), "timestamp": format!("0x{n:x}"),
                    "hash":format!("0x{n:064x}"), "parentHash":format!("0x{:064x}",n-1)})
            }
            "eth_getLogs" => json!([]),
            method => panic!("unexpected {method}"),
        };
        (200, json!({"jsonrpc":"2.0","id":1,"result":result}))
    })
    .await;
    let mut rx = spawn_fill_watchers(vec![ChainFillConfig {
        chain_id: 143,
        limit_router: monte_venues::pendle_lob::LIMIT_ROUTER.to_owned(),
        http_url,
        ws_url: Some(ws_url),
        poll_interval: Duration::from_millis(50),
        max_block_range: 100,
        silence_limit: Duration::from_millis(400),
        ws_subscribe_timeout: Duration::from_secs(1),
        targets: vec![WatchedTarget {
            target_index: 0,
            yt_address: "0xd0d72f0a23031dd3c7994fe340aa8551736c4efd".to_owned(),
        }],
    }])
    .unwrap();
    let err = tokio::time::timeout(Duration::from_secs(4), rx.recv())
        .await
        .expect("a stalled cursor must time out")
        .unwrap()
        .unwrap_err();
    assert!(
        height.load(Ordering::SeqCst) > 116,
        "watcher failed while advancing: {err:#}"
    );
    assert!(
        err.to_string().contains("silent") || err.to_string().contains("lagged"),
        "{err:#}"
    );
}

#[derive(Clone, Copy, PartialEq)]
enum Probe {
    Fork,
    Index,
    Stall,
    Quiet,
}

async fn run_probe(case: Probe) {
    use super::fills::{
        ChainFillConfig, WatchedTarget, order_filled_v2_topic, spawn_fill_watchers,
    };
    use std::sync::atomic::{AtomicU64, Ordering};
    let ws_url = if case == Probe::Quiet {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            ws.next().await.unwrap().unwrap();
            ws.send(Message::Text(
                json!({"jsonrpc":"2.0","id":1,"result":"0xsub1"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            while ws.next().await.is_some() {}
        });
        Some(url)
    } else {
        None
    };
    let calls = Arc::new(AtomicU64::new(0));
    let scans = Arc::new(AtomicU64::new(0));
    let c = calls.clone();
    let l = scans.clone();
    let ancestor_probes = AtomicU64::new(0);
    let http_url = serve_json(move |_, body| {
        let id = body["id"].clone();
        let hash = |n: u64, fork: u64| format!("0x{:064x}", fork * 1000 + n);
        let hdr = |n: u64, fork: u64| {
            json!({"number":format!("0x{n:x}"), "timestamp":format!("0x{n:x}"),
                "hash":hash(n,fork),"parentHash":hash(n-1,if n==100 {0}else{fork})})
        };
        let result = match body["method"].as_str().unwrap() {
            "eth_chainId" => json!("0x8f"),
            "eth_getCode" => json!("0x6080"),
            "eth_call" => {
                // The number-only call is routed to fork A. Branch B has a different index.
                let wrong = case == Probe::Index
                    && body["params"][1] != json!({"blockHash":hash(101,1),"requireCanonical":true});
                let idx = if wrong {
                    1_100_000_000_000_000_000u128
                } else {
                    1_000_000_000_000_000_000
                };
                json!(format!("0x{idx:064x}"))
            }
            "eth_getBlockByNumber" => {
                let tag = body["params"][0].as_str().unwrap();
                if tag == "latest" {
                    let i = c.fetch_add(1, Ordering::SeqCst);
                    match case {
                        Probe::Fork => match i {
                            0 => hdr(99, 0),
                            1 => hdr(100, 0),
                            _ => hdr(102, 1),
                        },
                        Probe::Stall => hdr(100 + i % 2, 0),
                        Probe::Index => hdr(100 + i.min(1), 1),
                        Probe::Quiet => hdr(100, 0),
                    }
                } else {
                    let n = u64::from_str_radix(&tag[2..], 16).unwrap();
                    // First two number reads return A100 for the original scan and stale ancestor check.
                    let fork = match case {
                        Probe::Fork
                            if n == 100 && ancestor_probes.fetch_add(1, Ordering::SeqCst) < 2 =>
                        {
                            0
                        }
                        Probe::Fork if n >= 100 => 1,
                        Probe::Index => 1,
                        _ => 0,
                    };
                    hdr(n, fork)
                }
            }
            "eth_getLogs" => {
                l.fetch_add(1, Ordering::SeqCst);
                if case == Probe::Stall {
                    return (
                        200,
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"block unavailable"}}),
                    );
                }
                let n = if case == Probe::Fork { 100 } else { 101 };
                let target = hash(n, 1);
                if body["params"][0]["blockHash"] == target
                    && body["params"][0]["topics"][0] == order_filled_v2_topic()
                {
                    let fill = make_susde_fill_log(
                        &format!("0x{n:x}"),
                        &target,
                        &hash(888, 1),
                        "0x4",
                        0,
                        900_000_000_000_000_000_000,
                        1_000_000_000_000_000_000_000,
                        900_000_000_000_000_000_000,
                    );
                    json!([fill])
                } else {
                    json!([])
                }
            }
            x => panic!("unexpected {x}"),
        };
        (200, json!({"jsonrpc":"2.0","id":id,"result":result}))
    })
    .await;
    let mut rx = spawn_fill_watchers(vec![ChainFillConfig {
        chain_id: 143,
        limit_router: monte_venues::pendle_lob::LIMIT_ROUTER.into(),
        http_url,
        ws_url,
        poll_interval: Duration::from_millis(if case == Probe::Quiet { 1200 } else { 50 }),
        silence_limit: Duration::from_secs(1),
        ws_subscribe_timeout: Duration::from_secs(1),
        max_block_range: 100,
        targets: vec![WatchedTarget {
            target_index: 0,
            yt_address: "0xd0d72f0a23031dd3c7994fe340aa8551736c4efd".into(),
        }],
    }])
    .unwrap();
    let msg = tokio::time::timeout(Duration::from_millis(1800), rx.recv()).await;
    let heads = calls.load(Ordering::SeqCst);
    let logs = scans.load(Ordering::SeqCst);
    match case {
        Probe::Fork | Probe::Index => {
            let batch = msg
                .unwrap_or_else(|_| {
                    panic!("missed fill after {heads} heads and {logs} log queries")
                })
                .unwrap()
                .unwrap();
            assert_eq!(
                batch[0].py_index,
                1_000_000_000_000_000_000u64.into(),
                "the index must come from the fill's own fork"
            );
        }
        Probe::Stall => assert!(
            matches!(msg, Ok(Some(Err(_)))),
            "no timeout after {heads} heads and {logs} failed scans"
        ),
        Probe::Quiet => assert!(
            msg.is_err(),
            "healthy provider stopped after {heads} heads: {msg:?}"
        ),
    }
}
#[tokio::test]
async fn stale_ancestor_cannot_skip_a_replacement_block() {
    run_probe(Probe::Fork).await
}
#[tokio::test]
async fn historical_index_uses_the_fill_fork() {
    run_probe(Probe::Index).await
}
#[tokio::test]
async fn stale_http_heads_do_not_reset_stalled_scan_timeout() {
    run_probe(Probe::Stall).await
}
#[tokio::test]
async fn quiet_ws_allows_http_poll_after_silence_limit() {
    run_probe(Probe::Quiet).await
}
#[test]
fn market_requests_and_fill_chains_cover_all_nine_chains() {
    use super::config::{InstrumentConfig, resolve_fill_chains};
    use crate::test_env::with_env;
    use monte_venues::evm::chains::MONAD_CHAIN_ID;

    // The same address on two chains is two markets, each with its own precision.
    let precisions = [0_i8, 1, 2, 3, 0, 1, 2, 3, 3];
    let entries: Vec<RecordedMarket> = monte_venues::pendle_lob::SUPPORTED_CHAINS
        .iter()
        .zip(precisions)
        .map(|(&chain_id, precision_decimal)| RecordedMarket {
            chain_id,
            market_address: SUSDE_MARKET.to_owned(),
            precision_decimal,
            expected_instrument: None,
        })
        .collect();
    assert_eq!(market_requests(entries).unwrap().len(), 9);

    let instruments: Vec<InstrumentConfig> = monte_venues::pendle_lob::SUPPORTED_CHAINS
        .iter()
        .map(|&chain_id| {
            let def = MarketDefinition {
                schema_version: 2,
                instrument: format!("PENDLELOB.{chain_id}.SUSDE_28JAN2027_9BF15C"),
                chain_id,
                market_address: SUSDE_MARKET.to_owned(),
                sy_address: "0xd1279361528c3c4588506e1746f81175dfa5f64e".to_owned(),
                pt_address: "0x39148079bca3abf3f3b40f6f1c1b1ae1f2927d13".to_owned(),
                yt_address: "0xd0d72f0a23031dd3c7994fe340aa8551736c4efd".to_owned(),
                accounting_asset_address: "0x5d3a1ff2b6bab83b63cd9ad0787074081a52ef34".to_owned(),
                pt_symbol: "PT-sUSDE-28JAN2027".to_owned(),
                sy_symbol: "SY-sUSDE".to_owned(),
                accounting_asset_symbol: "USDe".to_owned(),
                pt_decimals: 18,
                sy_decimals: 18,
                accounting_asset_decimals: 18,
                expiry: 1_801_094_400,
                precision_decimal: 3,
            };
            InstrumentConfig::from_definition(&def).unwrap()
        })
        .collect();

    with_env(
        &[
            ("PENDLE_LOB_ENABLE_FILLS", Some("true")),
            ("PENDLE_LOB_LIMIT_ROUTER", None),
            ("ETHEREUM_RPC_URL", None),
            ("BSC_RPC_URL", None),
            ("RPC_URL", None),
            ("XLAYER_RPC_URL", None),
            ("HYPEREVM_RPC_URL", None),
            ("ROBINHOOD_RPC_URL", None),
            ("BASE_RPC_URL", None),
            ("PLASMA_RPC_URL", None),
            ("ARBITRUM_RPC_URL", None),
        ],
        || {
            let chains = resolve_fill_chains(&instruments, Duration::from_secs(60)).unwrap();
            assert_eq!(chains.len(), 9);
            for cfg in chains {
                assert_eq!(cfg.limit_router, monte_venues::pendle_lob::LIMIT_ROUTER);
                assert!(
                    cfg.http_url.starts_with("https://"),
                    "chain {}",
                    cfg.chain_id
                );
                let expected_range = if cfg.chain_id == MONAD_CHAIN_ID {
                    100
                } else {
                    400
                };
                assert_eq!(
                    cfg.max_block_range, expected_range,
                    "chain {}",
                    cfg.chain_id
                );
            }
        },
    );
}
