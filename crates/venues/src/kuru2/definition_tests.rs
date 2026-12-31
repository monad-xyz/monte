use super::*;
use crate::evm::abi::Word;
use crate::evm::market_definition::testing::{MONAD_RPC, RecordedViews, live};
use serde_json::{Value, json};

const MON_USDC: &str = "0xc9dE998e272d59a19CEA3783C8dd44f87A86405D";
const CBBTC_USDC: &str = "0xAE8E0cf4A9ff696b5f6EC0B1339200EB4c09E422";
const USDC: &str = "0x754704bc059f8c67012fed69bc8a327a5aafb603";
const CBBTC: &str = "0xd18b7ec58cdf4876f6afebd3ed1730e4ce10414b";

/// Each market recorded before definitions were resolved, with the name
/// (symbol) its segments carry: test data, from the retired
/// checked-in config, which this pins every name to.
fn recorded_config() -> Value {
    json!({
        "markets": [
            {"symbol": "MONUSDC", "address": "0xc9dE998e272d59a19CEA3783C8dd44f87A86405D", "base_decimals": 18, "quote_decimals": 6, "price_precision": 100000000, "size_precision": "10000000000", "tick_size": 100, "passive_spread_ticks": 100},
            {"symbol": "WETHUSDC", "address": "0x8121EE960066e4344A213F9aC7502395502aEe7a", "base_decimals": 18, "quote_decimals": 6, "price_precision": 10000, "size_precision": "10000000000", "tick_size": 100, "passive_spread_ticks": 100},
            {"symbol": "CBBTCUSDC", "address": "0xAE8E0cf4A9ff696b5f6EC0B1339200EB4c09E422", "base_decimals": 8, "quote_decimals": 6, "price_precision": 1000, "size_precision": "100000000", "tick_size": 100, "passive_spread_ticks": 100},
            {"symbol": "XAUT0USDC", "address": "0x9d29630Ae2DCf02cB0Cf05e17F45D95f01f15798", "base_decimals": 6, "quote_decimals": 6, "price_precision": 10000, "size_precision": "1000000", "tick_size": 100, "passive_spread_ticks": 100},
            {"symbol": "NVDAXUSDC", "address": "0xf3FB2ec6ffb2A24506769bfaA3aD9B1EeB7D41Eb", "base_decimals": 18, "quote_decimals": 6, "price_precision": 10000, "size_precision": "10000000000", "tick_size": 100, "passive_spread_ticks": 10},
            {"symbol": "SPYXUSDC", "address": "0xBb180c8B6D3eE0b4316B224C53B80dC4e354d24F", "base_decimals": 18, "quote_decimals": 6, "price_precision": 10000, "size_precision": "10000000000", "tick_size": 100, "passive_spread_ticks": 10},
            {"symbol": "QQQXUSDC", "address": "0xEdf008258139ee23cf2bDB9C360f69131dC72708", "base_decimals": 18, "quote_decimals": 6, "price_precision": 10000, "size_precision": "10000000000", "tick_size": 100, "passive_spread_ticks": 10},
            {"symbol": "TSLAXUSDC", "address": "0xf884c7631a7150F28c139a3A9f8B669258b5b285", "base_decimals": 18, "quote_decimals": 6, "price_precision": 10000, "size_precision": "10000000000", "tick_size": 100, "passive_spread_ticks": 10},
            {"symbol": "EWYXUSDC", "address": "0xED3727e833200c849fbd18e15eD0D091c9B0F3aF", "base_decimals": 18, "quote_decimals": 6, "price_precision": 10000, "size_precision": "10000000000", "tick_size": 100, "passive_spread_ticks": 10},
            {"symbol": "ANTXUSDC", "address": "0xf2f7aa2d909af0791cb32e1fabae84aa3ffd834a", "base_decimals": 18, "quote_decimals": 6, "price_precision": 10000, "size_precision": "10000000000", "tick_size": 100, "passive_spread_ticks": 10}
        ]
    })
}

fn word(value: u128) -> String {
    format!("{value:064x}")
}

fn hex_words(values: &[u128]) -> String {
    format!(
        "0x{}",
        values.iter().map(|value| word(*value)).collect::<String>()
    )
}

fn address_result(address: &str) -> String {
    format!("0x{:0>64}", address.trim_start_matches("0x"))
}

/// An ABI `string` return.
fn string_result(text: &str) -> String {
    let mut padded = hex::encode(text);
    while !padded.len().is_multiple_of(64) {
        padded.push('0');
    }
    format!("0x{}{}{padded}", word(32), word(text.len() as u128))
}

/// The views of MON/USDC and cbBTC/USDC, as mainnet answered them.
fn recorded() -> RecordedViews {
    let none: &[Word] = &[];
    let params_mon = hex_words(&[100_000_000, 10_000_000_000, 100, 10_000_000]);
    let params_cbbtc = hex_words(&[1_000, 100_000_000, 100, 10_000_000]);
    let entries: Vec<(&str, &str, &[Word], String)> = vec![
        (MON_USDC, "getMarketParams()", none, params_mon),
        (
            MON_USDC,
            "baseSizeMultiplier()",
            none,
            hex_words(&[100_000_000]),
        ),
        (MON_USDC, "passiveSpreadTicks()", none, hex_words(&[100])),
        (
            MON_USDC,
            "baseToken()",
            none,
            address_result(&"0".repeat(40)),
        ),
        (MON_USDC, "quoteToken()", none, address_result(USDC)),
        (MON_USDC, "quoteTokenDecimals()", none, hex_words(&[6])),
        (CBBTC_USDC, "getMarketParams()", none, params_cbbtc),
        (CBBTC_USDC, "baseSizeMultiplier()", none, hex_words(&[1])),
        (CBBTC_USDC, "passiveSpreadTicks()", none, hex_words(&[100])),
        (CBBTC_USDC, "baseToken()", none, address_result(CBBTC)),
        (CBBTC_USDC, "quoteToken()", none, address_result(USDC)),
        (CBBTC_USDC, "quoteTokenDecimals()", none, hex_words(&[6])),
        (USDC, "symbol()", none, string_result("USDC")),
        (USDC, "decimals()", none, hex_words(&[6])),
        (CBBTC, "symbol()", none, string_result("cbBTC")),
        (CBBTC, "decimals()", none, hex_words(&[8])),
    ];
    let entries: Vec<(&str, &str, &[Word], &str)> = entries
        .iter()
        .map(|(to, signature, args, result)| (*to, *signature, *args, result.as_str()))
        .collect();
    RecordedViews::new(&entries)
}

fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn recorded_markets() -> Vec<Value> {
    let config: Value = recorded_config();
    config["markets"].as_array().unwrap().clone()
}

/// The base token each checked-in market's `baseToken()` names, and that
/// token's `symbol()`, as mainnet answered on 2026-11-20.
fn base_token(market_address: &str) -> (&'static str, &'static str) {
    match market_address.to_ascii_lowercase().as_str() {
        "0xc9de998e272d59a19cea3783c8dd44f87a86405d" => {
            ("0x0000000000000000000000000000000000000000", "MON")
        }
        "0x8121ee960066e4344a213f9ac7502395502aee7a" => {
            ("0xee8c0e9f1bffb4eb878d8f15f368a02a35481242", "WETH")
        }
        "0xae8e0cf4a9ff696b5f6ec0b1339200eb4c09e422" => (CBBTC, "cbBTC"),
        "0x9d29630ae2dcf02cb0cf05e17f45d95f01f15798" => {
            ("0x01bff41798a0bcf287b996046ca68b395dbc1071", "XAUt0")
        }
        "0xf3fb2ec6ffb2a24506769bfaa3ad9b1eeb7d41eb" => {
            ("0xc845b2894dbddd03858fd2d643b4ef725fe0849d", "NVDAx")
        }
        "0xbb180c8b6d3ee0b4316b224c53b80dc4e354d24f" => {
            ("0x90a2a4c76b5d8c0bc892a69ea28aa775a8f2dd48", "SPYx")
        }
        "0xedf008258139ee23cf2bdb9c360f69131dc72708" => {
            ("0xa753a7395cae905cd615da0b82a53e0560f250af", "QQQx")
        }
        "0xf884c7631a7150f28c139a3a9f8b669258b5b285" => {
            ("0x8ad3c73f833d3f9a523ab01476625f269aeb7cf0", "TSLAx")
        }
        "0xed3727e833200c849fbd18e15ed0d091c9b0f3af" => {
            ("0x299c95eb52bfd5bc98d924bce17197b64864589b", "EWYx")
        }
        "0xf2f7aa2d909af0791cb32e1fabae84aa3ffd834a" => {
            ("0x909369940f22dc1c143ac78753a33f41597138b1", "ANTx")
        }
        other => panic!("no recorded base token for {other}"),
    }
}

/// What the chain reports for a checked-in market: its scales as the config
/// holds them (which recording checked against the chain), and its tokens.
fn chain_market(market: &Value) -> ChainMarket {
    let address = market["address"].as_str().unwrap();
    let (base_address, base_symbol) = base_token(address);
    let base_decimals = market["base_decimals"].as_u64().unwrap() as u32;
    let size_precision: u128 = market["size_precision"].as_str().unwrap().parse().unwrap();
    ChainMarket {
        params: MarketParams {
            price_precision: u128::from(market["price_precision"].as_u64().unwrap()),
            size_precision,
            tick_size: u128::from(market["tick_size"].as_u64().unwrap()),
            min_quote_notional: 10_000_000,
        },
        base_size_multiplier: 10u128.pow(base_decimals) / size_precision,
        passive_spread_ticks: u128::from(market["passive_spread_ticks"].as_u64().unwrap()),
        base: Token {
            address: base_address.to_owned(),
            symbol: base_symbol.to_owned(),
            decimals: base_decimals,
        },
        quote: Token {
            address: USDC.to_owned(),
            symbol: "USDC".to_owned(),
            decimals: market["quote_decimals"].as_u64().unwrap() as u32,
        },
    }
}

/// The definition holds what the retired checked-in config held, under the
/// name the config gave it.
fn assert_matches_config(definition: &MarketDefinition, market: &Value) {
    let address = market["address"].as_str().unwrap();
    assert_eq!(
        definition.symbol(),
        market["symbol"].as_str().unwrap(),
        "{address}"
    );
    assert_eq!(definition.market_address, address.to_ascii_lowercase());
    assert_eq!(
        u64::from(definition.base_decimals),
        market["base_decimals"].as_u64().unwrap()
    );
    assert_eq!(
        u64::from(definition.quote_decimals),
        market["quote_decimals"].as_u64().unwrap()
    );
    assert_eq!(
        definition.price_precision,
        market["price_precision"].as_u64().unwrap()
    );
    assert_eq!(
        definition.size_precision,
        market["size_precision"].as_str().unwrap()
    );
    assert_eq!(definition.tick_size, market["tick_size"].as_u64().unwrap());
    assert_eq!(
        definition.passive_spread_ticks,
        market["passive_spread_ticks"].as_u64().unwrap()
    );
}

/// Every market recorded before definitions were resolved keeps its name.
/// These are the entries of the retired KURU2 config.
#[test]
fn markets_recorded_before_the_rule_keep_their_names() {
    for market in recorded_markets() {
        let address = market["address"].as_str().unwrap();
        let definition = resolve(address, &chain_market(&market)).unwrap();
        assert_matches_config(&definition, &market);
    }
}

#[test]
fn a_definition_is_read_from_the_market_views() {
    let views = recorded();
    let mon = block_on(fetch_definition(&views, MON_USDC)).unwrap();
    assert_eq!(
        mon,
        MarketDefinition {
            schema_version: 1,
            instrument: "KURU2.MONUSDC".to_owned(),
            market_address: MON_USDC.to_ascii_lowercase(),
            kind: MarketKind::Spot,
            base: "MON".to_owned(),
            base_token: format!("0x{}", "0".repeat(40)),
            quote: "USDC".to_owned(),
            quote_token: USDC.to_owned(),
            base_decimals: 18,
            quote_decimals: 6,
            price_precision: 100_000_000,
            size_precision: "10000000000".to_owned(),
            tick_size: 100,
            passive_spread_ticks: 100,
            min_quote_notional: Some("10000000".to_owned()),
        }
    );
    let cbbtc = block_on(fetch_definition(&views, CBBTC_USDC)).unwrap();
    assert_eq!(cbbtc.instrument, "KURU2.CBBTCUSDC");
    assert_eq!(cbbtc.base, "cbBTC");
    assert_eq!(cbbtc.base_decimals, 8);
}

/// Segments recorded before the minimum order value was written carry no
/// `min_quote_notional`: their definitions still parse, and write back the
/// same JSON.
#[test]
fn a_definition_recorded_without_its_minimum_still_reads() {
    let mut definition = block_on(fetch_definition(&recorded(), MON_USDC)).unwrap();
    definition.min_quote_notional = None;
    let json = serde_json::to_string(&definition).unwrap();
    assert!(!json.contains("min_quote_notional"), "{json}");
    let read: MarketDefinition = serde_json::from_str(&json).unwrap();
    assert_eq!(read, definition);
}

#[test]
fn an_address_with_no_market_is_refused() {
    let error = block_on(fetch_definition(
        &recorded(),
        &format!("0x{}", "11".repeat(20)),
    ))
    .unwrap_err();
    assert!(error.contains("no KURU2 OrderBook"), "{error}");
}

#[test]
fn scales_that_disagree_with_the_base_token_are_refused() {
    let market = &recorded_markets()[0];
    let mut chain = chain_market(market);
    chain.base.decimals = 6;
    let error = resolve(market["address"].as_str().unwrap(), &chain).unwrap_err();
    assert!(error.contains("base size multiplier"), "{error}");
}

/// The live chain still names every recorded market as before, with the
/// scales the config holds. Run with
/// `cargo test -p monte-venues -- --ignored live_chain`.
#[tokio::test]
#[ignore = "calls the live Monad RPC"]
async fn live_chain_names_recorded_markets_as_before() {
    let views = live(MONAD_RPC);
    for market in recorded_markets() {
        let definition = fetch_definition(&views, market["address"].as_str().unwrap())
            .await
            .unwrap();
        assert_matches_config(&definition, &market);
    }
}
