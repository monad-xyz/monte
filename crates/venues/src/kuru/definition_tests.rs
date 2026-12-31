use super::*;
use crate::evm::abi::Word;
use crate::evm::market_definition::testing::{MONAD_RPC, RecordedViews, live};

const MON_USDC: &str = "0x065c9d28e428a0db40191a54d33d5b7c71a9c394";
const CBBTC_USDC: &str = "0x40c49f171202f91ff5d2fae34c22dd2bfdd22af0";
const USDC: &str = "0x754704bc059f8c67012fed69bc8a327a5aafb603";
const CBBTC: &str = "0xd18b7ec58cdf4876f6afebd3ed1730e4ce10414b";
const NATIVE: &str = "0x0000000000000000000000000000000000000000";

fn word(value: u128) -> String {
    format!("{value:064x}")
}

fn address_word(address: &str) -> String {
    format!("{:0>64}", address.trim_start_matches("0x"))
}

/// A `getMarketParams()` return: the scales, then both tokens, then the
/// tick, minimum and maximum size, and fees.
fn params_result(
    price_precision: u128,
    size_precision: u128,
    base: &str,
    base_decimals: u128,
    tick_size: u128,
) -> String {
    format!(
        "0x{}{}{}{}{}{}{}{}{}{}{}",
        word(price_precision),
        word(size_precision),
        address_word(base),
        word(base_decimals),
        address_word(USDC),
        word(6),
        word(tick_size),
        word(12_500),
        word(10_000_000_000),
        word(0),
        word(0),
    )
}

/// An ABI `string` return.
fn string_result(text: &str) -> String {
    let mut padded = hex::encode(text);
    while !padded.len().is_multiple_of(64) {
        padded.push('0');
    }
    format!("0x{}{}{padded}", word(32), word(text.len() as u128))
}

/// The views of MON/USDC and cbBTC/USDC, as mainnet answered them on
/// 2026-11-20.
fn recorded() -> RecordedViews {
    let none: &[Word] = &[];
    let entries: Vec<(&str, &str, &[Word], String)> = vec![
        (
            MON_USDC,
            GET_MARKET_PARAMS,
            none,
            params_result(100_000_000, 10_000_000_000, NATIVE, 18, 100),
        ),
        (
            CBBTC_USDC,
            GET_MARKET_PARAMS,
            none,
            params_result(10_000, 100_000_000, CBBTC, 8, 100),
        ),
        (USDC, "symbol()", none, string_result("USDC")),
        (USDC, "decimals()", none, format!("0x{}", word(6))),
        (CBBTC, "symbol()", none, string_result("cbBTC")),
        (CBBTC, "decimals()", none, format!("0x{}", word(8))),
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

/// Each market recorded before the rule, by OrderBook address, and the
/// instrument ID its segments carry.
const RECORDED: &[(&str, &str)] = &[
    ("0x065c9d28e428a0db40191a54d33d5b7c71a9c394", "KURU.MONUSDC"),
    (
        "0xa6aFD386135B7D41A6C40C525abC4A1019b0D132",
        "KURU.WETHUSDC",
    ),
    (
        "0x851145eaefdc37956b08da829fa31722199f3f07",
        "KURU.XAUT0USDC",
    ),
    (
        "0x40c49f171202f91ff5d2fae34c22dd2bfdd22af0",
        "KURU.CBBTCUSDC",
    ),
    (
        "0x699abc15308156e9a3ab89ec7387e9cfe1c86a3b",
        "KURU.AUSDUSDC",
    ),
];

/// What mainnet reported on 2026-11-20 for each market recorded before the rule: its base
/// token's address, `symbol()`, and decimals, and its price and size
/// precision. Every one is quoted in USDC with a tick of 100.
fn mainnet(market_address: &str) -> (&'static str, &'static str, u32, u128, u128) {
    match market_address.to_ascii_lowercase().as_str() {
        MON_USDC => (NATIVE, "MON", 18, 100_000_000, 10_000_000_000),
        "0xa6afd386135b7d41a6c40c525abc4a1019b0d132" => (
            "0xee8c0e9f1bffb4eb878d8f15f368a02a35481242",
            "WETH",
            18,
            10_000,
            10_000_000_000,
        ),
        "0x851145eaefdc37956b08da829fa31722199f3f07" => (
            "0x01bff41798a0bcf287b996046ca68b395dbc1071",
            "XAUt0",
            6,
            10_000,
            1_000_000,
        ),
        CBBTC_USDC => (CBBTC, "cbBTC", 8, 10_000, 100_000_000),
        "0x699abc15308156e9a3ab89ec7387e9cfe1c86a3b" => (
            "0x00000000efe302beaa2b3e6e1b18d08d69a9012a",
            "AUSD",
            6,
            100_000_000,
            1_000_000,
        ),
        other => panic!("no recorded market {other}"),
    }
}

fn chain_market(market_address: &str) -> ChainMarket {
    let (base_address, base_symbol, base_decimals, price_precision, size_precision) =
        mainnet(market_address);
    let mut base_token = [0u8; 20];
    hex::decode_to_slice(base_address.trim_start_matches("0x"), &mut base_token).unwrap();
    let mut quote_token = [0u8; 20];
    hex::decode_to_slice(USDC.trim_start_matches("0x"), &mut quote_token).unwrap();
    ChainMarket {
        params: MarketParams {
            price_precision,
            size_precision,
            base_token,
            base_decimals: u128::from(base_decimals),
            quote_token,
            quote_decimals: 6,
            tick_size: 100,
            min_size: 12_500,
            max_size: 10_000_000_000,
        },
        base: Token {
            address: base_address.to_owned(),
            symbol: base_symbol.to_owned(),
            decimals: base_decimals,
        },
        quote: Token {
            address: USDC.to_owned(),
            symbol: "USDC".to_owned(),
            decimals: 6,
        },
    }
}

/// Every market recorded before definitions were resolved keeps its name.
#[test]
fn markets_recorded_before_the_rule_keep_their_names() {
    for &(address, instrument) in RECORDED {
        let definition = resolve(address, &chain_market(address)).unwrap();
        assert_eq!(definition.instrument, instrument, "{address}");
        assert_eq!(definition.market_address, address.to_ascii_lowercase());
    }
}

#[test]
fn a_definition_is_read_from_the_market_params() {
    let views = recorded();
    let mon = block_on(fetch_definition(&views, MON_USDC)).unwrap();
    assert_eq!(
        mon,
        MarketDefinition {
            schema_version: 1,
            instrument: "KURU.MONUSDC".to_owned(),
            market_address: MON_USDC.to_owned(),
            kind: MarketKind::Spot,
            base: "MON".to_owned(),
            base_token: NATIVE.to_owned(),
            quote: "USDC".to_owned(),
            quote_token: USDC.to_owned(),
            base_decimals: 18,
            quote_decimals: 6,
            price_precision: 100_000_000,
            size_precision: "10000000000".to_owned(),
            tick_size: 100,
            // Words 7 and 8 of the views above.
            min_size: Some("12500".to_owned()),
            max_size: Some("10000000000".to_owned()),
        }
    );
    let cbbtc = block_on(fetch_definition(&views, CBBTC_USDC)).unwrap();
    assert_eq!(cbbtc.instrument, "KURU.CBBTCUSDC");
    assert_eq!(cbbtc.base, "cbBTC");
    assert_eq!(cbbtc.base_decimals, 8);
    assert_eq!(cbbtc.size_precision, "100000000");
}

/// Segments recorded before the size limits were written carry none: their
/// definitions still parse, and write back the same JSON.
#[test]
fn a_definition_recorded_without_its_size_limits_still_reads() {
    let mut definition = block_on(fetch_definition(&recorded(), MON_USDC)).unwrap();
    definition.min_size = None;
    definition.max_size = None;
    let json = serde_json::to_string(&definition).unwrap();
    assert!(
        !json.contains("min_size") && !json.contains("max_size"),
        "{json}"
    );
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
    assert!(error.contains("no KURU OrderBook"), "{error}");
}

#[test]
fn params_that_disagree_with_the_tokens_are_refused() {
    let mut chain = chain_market(CBBTC_USDC);
    chain.params.base_decimals = 18;
    let error = resolve(CBBTC_USDC, &chain).unwrap_err();
    assert!(
        error.contains("base decimals 18 but cbBTC has 8"),
        "{error}"
    );

    let mut chain = chain_market(CBBTC_USDC);
    chain.params.size_precision = 3;
    let error = resolve(CBBTC_USDC, &chain).unwrap_err();
    assert!(error.contains("does not divide"), "{error}");

    assert!(MarketParams::decode(&[0; 32 * 10]).is_err());
}

/// The live chain still names every market recorded before the rule as before, with the
/// scales recorded above. The markets are retired but still deployed. Run
/// with `cargo test -p monte-venues -- --ignored kuru::definition`.
#[tokio::test]
#[ignore = "calls the live Monad RPC"]
async fn live_chain_names_recorded_markets_as_before() {
    let views = live(MONAD_RPC);
    for &(address, instrument) in RECORDED {
        let definition = fetch_definition(&views, address).await.unwrap();
        assert_eq!(
            definition,
            resolve(address, &chain_market(address)).unwrap(),
            "{address}"
        );
        assert_eq!(definition.instrument, instrument);
    }
}
