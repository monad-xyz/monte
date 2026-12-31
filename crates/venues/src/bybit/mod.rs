//! Bybit market definitions and order entry (spot and linear perpetuals).
//!
//! A host names the markets it wants by Bybit category and symbol, as Bybit's
//! own API does: `{"category": "spot", "symbol": "BTCUSDT"}`, or `"linear"`
//! for the USDT or USDC perpetual. Spot and linear list the same symbols, so
//! the symbol alone does not name a market.
//!
//! The naming rule: a spot market is its symbol, a linear perpetual its
//! symbol and `P`: spot `BTCUSDT` is `BYBIT.BTCUSDT`, the perpetual
//! `BYBIT.BTCUSDTP`. A symbol must be uppercase ASCII letters and digits. The
//! rule has no exceptions; a test pins every market already recorded.

pub(crate) mod balances;
pub mod live;
pub(crate) mod orders;
pub mod signing;
mod units;

#[cfg(test)]
mod order_entry_tests;

pub use live::{BybitLiveConfig, connect_bybit_live_venue};

use crate::market_rest::{get_json, validate_symbol};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The instrument ID prefix.
pub const VENUE: &str = "BYBIT";
pub const DEFAULT_REST_URL: &str = "https://api.bybit.com";
/// Bumped when [`MarketDefinition`] changes shape:
/// 1 -> 2 added `min_order_qty` and `min_notional`.
pub const DEFINITION_SCHEMA_VERSION: u32 = 2;

/// A Bybit deployment: mainnet is production.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BybitNetwork {
    #[default]
    Mainnet,
    Testnet,
}

impl BybitNetwork {
    pub fn rest_url(self) -> &'static str {
        match self {
            Self::Mainnet => "https://api.bybit.com",
            Self::Testnet => "https://api-testnet.bybit.com",
        }
    }

    pub fn private_ws_url(self) -> &'static str {
        match self {
            Self::Mainnet => "wss://stream.bybit.com/v5/private",
            Self::Testnet => "wss://stream-testnet.bybit.com/v5/private",
        }
    }

    pub fn trade_ws_url(self) -> &'static str {
        match self {
            Self::Mainnet => "wss://stream.bybit.com/v5/trade",
            Self::Testnet => "wss://stream-testnet.bybit.com/v5/trade",
        }
    }
}

/// Bybit's category, as its API spells it. Linear dated futures share the
/// category but are refused: only perpetuals are recorded and traded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Spot,
    Linear,
}

impl Category {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spot => "spot",
            Self::Linear => "linear",
        }
    }
}

/// A market as a host lists it: one entry of a Bybit recorder's recorded
/// instruments file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketId {
    pub category: Category,
    /// As Bybit spells it: `BTCUSDT`.
    pub symbol: String,
}

/// Everything needed to read one Bybit market's recording, as
/// `instruments-info` described it when the market was resolved. Recorders
/// write it into each segment's header.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketDefinition {
    pub schema_version: u32,
    /// `BYBIT.<symbol>` for spot, `BYBIT.<symbol>P` for linear perpetuals.
    pub instrument: String,
    /// The market's kind (`linear` is a perpetual); with `symbol`, its native
    /// ID.
    pub category: Category,
    pub symbol: String,
    pub base: String,
    pub quote: String,
    /// `priceFilter.tickSize`, as Bybit writes it.
    pub tick_size: String,
    /// The size step, in base units: spot's `lotSizeFilter.basePrecision`,
    /// linear's `lotSizeFilter.qtyStep`.
    pub qty_step: String,
    /// `lotSizeFilter.minOrderQty`, in base units. Added in schema version 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_order_qty: Option<String>,
    /// Minimum order value in quote: spot's `lotSizeFilter.minOrderAmt`,
    /// linear's `lotSizeFilter.minNotionalValue`. Added in schema version 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_notional: Option<String>,
}

impl MarketDefinition {
    /// The part of the instrument ID after the dot.
    pub fn instrument_symbol(&self) -> &str {
        crate::market_rest::instrument_symbol(&self.instrument)
    }
}

/// The instrument ID the naming rule gives a market.
pub fn instrument_id(market: &MarketId) -> Result<String, String> {
    validate_symbol("Bybit symbol", &market.symbol)?;
    Ok(match market.category {
        Category::Spot => format!("{VENUE}.{}", market.symbol),
        Category::Linear => format!("{VENUE}.{}P", market.symbol),
    })
}

/// An `/v5/market/instruments-info` response.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstrumentsInfo {
    pub ret_code: i64,
    #[serde(default)]
    pub ret_msg: String,
    #[serde(default)]
    pub result: Option<InstrumentsResult>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct InstrumentsResult {
    pub category: Category,
    #[serde(default)]
    pub list: Vec<InstrumentInfo>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstrumentInfo {
    pub symbol: String,
    #[serde(default)]
    pub status: Option<String>,
    pub base_coin: String,
    pub quote_coin: String,
    /// Linear only: `LinearPerpetual` or `LinearFutures`.
    #[serde(default)]
    pub contract_type: Option<String>,
    /// Linear only.
    #[serde(default)]
    pub settle_coin: Option<String>,
    pub price_filter: PriceFilter,
    pub lot_size_filter: LotSizeFilter,
    /// Linear only.
    #[serde(default)]
    pub leverage_filter: Option<LeverageFilter>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PriceFilter {
    pub tick_size: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LotSizeFilter {
    /// Spot only.
    #[serde(default)]
    pub base_precision: Option<String>,
    /// Linear only.
    #[serde(default)]
    pub qty_step: Option<String>,
    #[serde(default)]
    pub min_order_qty: Option<String>,
    /// Spot only.
    #[serde(default)]
    pub min_order_amt: Option<String>,
    /// Linear only.
    #[serde(default)]
    pub min_notional_value: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeverageFilter {
    pub min_leverage: String,
    pub max_leverage: String,
    pub leverage_step: String,
}

/// The definitions of `markets`, in order, from the `instruments-info` rows
/// of each category. Refuses a market the venue does not list, a linear
/// symbol that is not a perpetual, and two markets given one name.
pub fn resolve(
    markets: &[MarketId],
    listed: &BTreeMap<Category, Vec<InstrumentInfo>>,
) -> Result<Vec<MarketDefinition>, String> {
    let mut names = crate::market_rest::DistinctNames::new("Bybit markets");
    markets
        .iter()
        .map(|market| {
            let instrument = instrument_id(market)?;
            let info = listed
                .get(&market.category)
                .into_iter()
                .flatten()
                .find(|info| info.symbol == market.symbol)
                .ok_or_else(|| {
                    format!(
                        "Bybit lists no {} symbol {}",
                        market.category.as_str(),
                        market.symbol
                    )
                })?;
            crate::asset_symbol::validate(VENUE, &info.base_coin)?;
            crate::asset_symbol::validate(VENUE, &info.quote_coin)?;
            let (qty_step, min_notional) = match market.category {
                Category::Spot => (
                    info.lot_size_filter.base_precision.clone(),
                    info.lot_size_filter.min_order_amt.clone(),
                ),
                Category::Linear => {
                    if info.contract_type.as_deref() != Some("LinearPerpetual") {
                        return Err(format!(
                            "Bybit linear {} is a {:?} contract, not a perpetual",
                            market.symbol, info.contract_type
                        ));
                    }
                    if info.settle_coin.as_deref() != Some(info.quote_coin.as_str()) {
                        return Err(format!(
                            "Bybit linear {} settlement coin differs from its quote",
                            market.symbol
                        ));
                    }
                    (
                        info.lot_size_filter.qty_step.clone(),
                        info.lot_size_filter.min_notional_value.clone(),
                    )
                }
            };
            let qty_step =
                qty_step.ok_or_else(|| format!("Bybit {} has no size step", market.symbol))?;
            names.insert(&instrument, format!("{market:?}"))?;
            Ok(MarketDefinition {
                schema_version: DEFINITION_SCHEMA_VERSION,
                instrument,
                category: market.category,
                symbol: market.symbol.clone(),
                base: info.base_coin.clone(),
                quote: info.quote_coin.clone(),
                tick_size: info.price_filter.tick_size.clone(),
                qty_step,
                min_order_qty: info.lot_size_filter.min_order_qty.clone(),
                min_notional,
            })
        })
        .collect()
}

/// Look each of `markets` up on `instruments-info` under `rest_url` and
/// resolve them. One request a market: the linear listing is paginated.
pub async fn fetch_definitions(
    http: &reqwest::Client,
    rest_url: &str,
    markets: &[MarketId],
) -> Result<Vec<MarketDefinition>, String> {
    let mut listed: BTreeMap<Category, Vec<InstrumentInfo>> = BTreeMap::new();
    for market in markets {
        let info = fetch_instrument_info(http, rest_url, market).await?;
        listed.entry(market.category).or_default().push(info);
    }
    resolve(markets, &listed)
}

/// Check a Bybit V5 REST envelope's `retCode == 0`.
pub(crate) fn check_ret_code(value: &serde_json::Value, what: &str) -> Result<(), String> {
    let code = value["retCode"].as_i64().unwrap_or(-1);
    if code == 0 {
        Ok(())
    } else {
        let msg = value["retMsg"].as_str().unwrap_or("");
        Err(format!("{what} refused ({code}): {msg}"))
    }
}

fn instruments_info_url(rest_url: &str, market: &MarketId) -> Result<String, String> {
    // Checked before the symbol goes into a URL.
    instrument_id(market)?;
    Ok(format!(
        "{}/v5/market/instruments-info?category={}&symbol={}",
        rest_url.trim_end_matches('/'),
        market.category.as_str(),
        market.symbol
    ))
}

fn extract_instrument_info(
    response: InstrumentsInfo,
    market: &MarketId,
) -> Result<InstrumentInfo, String> {
    if response.ret_code != 0 {
        return Err(format!(
            "Bybit refused {} {}: {} {}",
            market.category.as_str(),
            market.symbol,
            response.ret_code,
            response.ret_msg
        ));
    }
    response
        .result
        .map(|result| result.list)
        .unwrap_or_default()
        .into_iter()
        .find(|info| info.symbol == market.symbol)
        .ok_or_else(|| {
            format!(
                "Bybit lists no {} symbol {}",
                market.category.as_str(),
                market.symbol
            )
        })
}

/// Fetch one market's raw `InstrumentInfo` from `/v5/market/instruments-info`.
pub(crate) async fn fetch_instrument_info(
    http: &reqwest::Client,
    rest_url: &str,
    market: &MarketId,
) -> Result<InstrumentInfo, String> {
    let url = instruments_info_url(rest_url, market)?;
    let response: InstrumentsInfo = get_json(http, "Bybit", &url).await?;
    extract_instrument_info(response, market)
}

/// Blocking lookup of one market's definition for runtime startup and wallet
/// telemetry.
pub fn fetch_definition_blocking(
    rest_url: &str,
    category: Category,
    symbol: &str,
) -> Result<MarketDefinition, String> {
    let market = MarketId {
        category,
        symbol: symbol.to_owned(),
    };
    let url = instruments_info_url(rest_url, &market)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|error| format!("Bybit HTTP client: {error}"))?;
    let response: InstrumentsInfo = client
        .get(&url)
        .send()
        .map_err(|error| format!("Bybit instruments-info request failed: {error}"))?
        .error_for_status()
        .map_err(|error| format!("Bybit instruments-info HTTP error: {error}"))?
        .json()
        .map_err(|error| format!("Bybit instruments-info JSON error: {error}"))?;
    let info = extract_instrument_info(response, &market)?;
    let mut listed = BTreeMap::new();
    listed.insert(category, vec![info]);
    resolve(&[market], &listed)?
        .into_iter()
        .next()
        .ok_or_else(|| format!("Bybit lists no {} symbol {symbol}", category.as_str()))
}

/// Blocking lookup of the API key's account UID (`userID`) via
/// `/v5/user/query-api`, used before startup cancels and leverage changes so
/// the host account lock is acquired first.
pub fn query_api_uid_blocking(
    rest_url: &str,
    api_key: &str,
    api_secret: &str,
) -> Result<String, String> {
    let signer = signing::BybitSigner::new(api_key, api_secret)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|error| format!("Bybit HTTP client: {error}"))?;
    let url = format!("{}/v5/user/query-api", rest_url.trim_end_matches('/'));
    let mut req = client.get(&url);
    for (name, val) in signer.rest_headers(signing::now_unix_ms(), "") {
        req = req.header(name, val);
    }
    let value: serde_json::Value = req
        .send()
        .map_err(|error| format!("Bybit query-api request failed: {error}"))?
        .error_for_status()
        .map_err(|error| format!("Bybit query-api HTTP error: {error}"))?
        .json()
        .map_err(|error| format!("Bybit query-api JSON error: {error}"))?;
    check_ret_code(&value, "Bybit query-api")?;
    value["result"]["userID"]
        .as_i64()
        .map(|id| id.to_string())
        .or_else(|| orders::non_empty_str(&value["result"]["userID"]).map(str::to_owned))
        .ok_or_else(|| "Bybit query-api response missing userID".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Live `instruments-info` responses (2026-11-20), trimmed to the
    /// recorded symbols and the fields resolution reads.
    fn listed() -> BTreeMap<Category, Vec<InstrumentInfo>> {
        [
            include_str!("../testdata/bybit_spot_instruments_info.json"),
            include_str!("../testdata/bybit_linear_instruments_info.json"),
        ]
        .into_iter()
        .map(|raw| {
            let response: InstrumentsInfo = serde_json::from_str(raw).unwrap();
            assert_eq!(response.ret_code, 0);
            let result = response.result.unwrap();
            (result.category, result.list)
        })
        .collect()
    }

    fn market(category: Category, symbol: &str) -> MarketId {
        MarketId {
            category,
            symbol: symbol.to_owned(),
        }
    }

    /// Each market recorded before definitions were resolved, and the name
    /// its segments carry.
    const RECORDED: &[(Category, &str, &str)] = &[
        (Category::Spot, "MONUSDT", "BYBIT.MONUSDT"),
        (Category::Spot, "BTCUSDT", "BYBIT.BTCUSDT"),
        (Category::Spot, "ETHUSDT", "BYBIT.ETHUSDT"),
        (Category::Spot, "HYPEUSDT", "BYBIT.HYPEUSDT"),
        (Category::Spot, "SOLUSDT", "BYBIT.SOLUSDT"),
        (Category::Spot, "XAUTUSDT", "BYBIT.XAUTUSDT"),
        (Category::Linear, "MONUSDT", "BYBIT.MONUSDTP"),
        (Category::Linear, "BTCUSDT", "BYBIT.BTCUSDTP"),
        (Category::Linear, "ETHUSDT", "BYBIT.ETHUSDTP"),
        (Category::Linear, "HYPEUSDT", "BYBIT.HYPEUSDTP"),
        (Category::Linear, "SOLUSDT", "BYBIT.SOLUSDTP"),
        (Category::Linear, "XAUTUSDT", "BYBIT.XAUTUSDTP"),
    ];

    /// Every market recorded before definitions were resolved keeps the name
    /// its segments carry.
    #[test]
    fn markets_recorded_before_the_rule_keep_their_names() {
        let markets: Vec<MarketId> = RECORDED
            .iter()
            .map(|(category, symbol, _)| market(*category, symbol))
            .collect();
        let definitions = resolve(&markets, &listed()).unwrap();
        for ((_, _, expected), definition) in RECORDED.iter().zip(&definitions) {
            assert_eq!(definition.instrument, *expected);
        }
        assert_eq!(definitions.len(), RECORDED.len());
    }

    #[test]
    fn a_definition_records_what_reading_the_market_needs() {
        let markets = [
            market(Category::Linear, "MONUSDT"),
            market(Category::Spot, "MONUSDT"),
        ];
        let definitions = resolve(&markets, &listed()).unwrap();
        assert_eq!(
            definitions[0],
            MarketDefinition {
                schema_version: 2,
                instrument: "BYBIT.MONUSDTP".to_owned(),
                category: Category::Linear,
                symbol: "MONUSDT".to_owned(),
                base: "MON".to_owned(),
                quote: "USDT".to_owned(),
                tick_size: "0.000010".to_owned(),
                qty_step: "1".to_owned(),
                min_order_qty: Some("1".to_owned()),
                min_notional: Some("5".to_owned()),
            }
        );
        assert_eq!(definitions[1].instrument_symbol(), "MONUSDT");
        assert_eq!(definitions[1].qty_step, "0.1");
        assert_eq!(definitions[1].min_order_qty.as_deref(), Some("0.1"));
        assert_eq!(definitions[1].min_notional.as_deref(), Some("5"));
    }

    #[test]
    fn an_unlisted_market_is_refused() {
        for (category, symbol, error) in [
            (Category::Spot, "NOPEUSDT", "lists no spot symbol NOPEUSDT"),
            (
                Category::Linear,
                "NOPEUSDT",
                "lists no linear symbol NOPEUSDT",
            ),
            (Category::Spot, "BTC-USDT", "not uppercase"),
        ] {
            let message = resolve(&[market(category, symbol)], &listed()).unwrap_err();
            assert!(message.contains(error), "{symbol}: {message}");
        }
        let mut futures = listed();
        let btc = &mut futures.get_mut(&Category::Linear).unwrap()[0];
        assert_eq!(btc.symbol, "BTCUSDT");
        btc.contract_type = Some("LinearFutures".to_owned());
        let error = resolve(&[market(Category::Linear, "BTCUSDT")], &futures).unwrap_err();
        assert!(error.contains("not a perpetual"), "{error}");
        assert!(resolve(&[market(Category::Spot, "BTCUSDT")], &BTreeMap::new()).is_err());
    }

    #[test]
    fn an_entry_is_a_category_and_a_symbol() {
        let entry: MarketId =
            serde_json::from_value(json!({"category": "linear", "symbol": "BTCUSDT"})).unwrap();
        assert_eq!(entry, market(Category::Linear, "BTCUSDT"));
        for refused in [
            json!({"category": "perp", "symbol": "BTCUSDT"}),
            json!({"symbol": "BTCUSDT"}),
            json!({"category": "spot", "symbol": "BTCUSDT", "extra": 1}),
        ] {
            assert!(
                serde_json::from_value::<MarketId>(refused.clone()).is_err(),
                "{refused}"
            );
        }
    }

    /// The live venue still names every market recorded before definitions
    /// as before. Bybit refuses some regions (HTTP 403). Run with
    /// `cargo test -p monte-venues -- --ignored bybit::tests::live_api`.
    #[tokio::test]
    #[ignore = "calls the live Bybit API"]
    async fn live_api_names_recorded_markets_as_before() {
        let markets: Vec<MarketId> = RECORDED
            .iter()
            .map(|(category, symbol, _)| market(*category, symbol))
            .collect();
        let definitions = fetch_definitions(&reqwest::Client::new(), DEFAULT_REST_URL, &markets)
            .await
            .unwrap();
        for (market, definition) in markets.iter().zip(&definitions) {
            assert_eq!(definition.instrument, instrument_id(market).unwrap());
            assert_eq!(
                format!("{}{}", definition.base, definition.quote),
                market.symbol
            );
        }
    }
}
