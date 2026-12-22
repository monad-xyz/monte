//! Kalshi market definitions, canonical naming, authentication, and order entry
//! for both binary prediction/event markets (`trade-api/v2`) and perpetual
//! futures (`trade-api/v2/margin`).

pub mod live;
pub mod orders;
pub mod rest;
pub mod signing;
pub mod units;

#[cfg(test)]
mod order_entry_tests;

use serde::{Deserialize, Serialize};
use std::fmt;

pub use live::{
    KalshiBalanceParams, KalshiLiveConfig, KalshiStartupInfo, connect_kalshi_live_venue,
    fetch_kalshi_balances,
};
pub use rest::{KalshiMarketInfo, KalshiRestClient};
pub use signing::{KalshiCredentials, KalshiKeyAlgorithm, KalshiSigner};

pub const VENUE: &str = "KALSHI";
pub const SCHEMA_VERSION: u32 = 1;

pub const DEFAULT_REST_URL: &str = "https://external-api.kalshi.com/trade-api/v2";
pub const DEMO_REST_URL: &str = "https://external-api.demo.kalshi.co/trade-api/v2";

pub const DEFAULT_EVENT_WS_URL: &str = "wss://external-api-ws.kalshi.com/trade-api/ws/v2";
pub const DEMO_EVENT_WS_URL: &str = "wss://external-api-ws.demo.kalshi.co/trade-api/ws/v2";

pub const DEFAULT_EVENT_USER_WS_URL: &str = "wss://user-ws.kalshi.com/trade-api/ws/v2";
pub const DEMO_EVENT_USER_WS_URL: &str = "wss://user-ws.demo.kalshi.co/trade-api/ws/v2";

pub const DEFAULT_PERP_WS_URL: &str =
    "wss://external-api-margin-ws.kalshi.com/trade-api/ws/v2/margin";
pub const DEMO_PERP_WS_URL: &str =
    "wss://external-api-margin-ws.demo.kalshi.co/trade-api/ws/v2/margin";

pub const DEFAULT_PERP_USER_WS_URL: &str = "wss://margin-user-ws.kalshi.com/trade-api/ws/v2/margin";
pub const DEMO_PERP_USER_WS_URL: &str =
    "wss://margin-user-ws.demo.kalshi.co/trade-api/ws/v2/margin";

/// Kalshi API environment (`prod` vs `demo`). Credentials are not shared across
/// environments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KalshiEnvironment {
    #[default]
    Prod,
    Demo,
}

impl KalshiEnvironment {
    pub fn default_rest_url(self) -> &'static str {
        match self {
            Self::Prod => DEFAULT_REST_URL,
            Self::Demo => DEMO_REST_URL,
        }
    }

    pub fn default_market_ws_url(self, category: KalshiCategory) -> &'static str {
        match (self, category) {
            (Self::Prod, KalshiCategory::Event) => DEFAULT_EVENT_WS_URL,
            (Self::Demo, KalshiCategory::Event) => DEMO_EVENT_WS_URL,
            (Self::Prod, KalshiCategory::Perp) => DEFAULT_PERP_WS_URL,
            (Self::Demo, KalshiCategory::Perp) => DEMO_PERP_WS_URL,
        }
    }

    pub fn default_user_ws_url(self, category: KalshiCategory) -> &'static str {
        match (self, category) {
            (Self::Prod, KalshiCategory::Event) => DEFAULT_EVENT_USER_WS_URL,
            (Self::Demo, KalshiCategory::Event) => DEMO_EVENT_USER_WS_URL,
            (Self::Prod, KalshiCategory::Perp) => DEFAULT_PERP_USER_WS_URL,
            (Self::Demo, KalshiCategory::Perp) => DEMO_PERP_USER_WS_URL,
        }
    }
}

/// Product category on Kalshi: binary event contracts (`event`) or perpetual
/// futures (`perp`, served under `/trade-api/v2/margin`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KalshiCategory {
    #[default]
    Event,
    Perp,
}

impl KalshiCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::Perp => "perp",
        }
    }

    pub fn kind_str(self) -> &'static str {
        match self {
            Self::Event => "prediction",
            Self::Perp => "perp",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "event" | "events" | "prediction" | "predictions" => Ok(Self::Event),
            "perp" | "perps" | "margin" => Ok(Self::Perp),
            other => Err(format!(
                "invalid Kalshi category {other:?} (expected \"event\" or \"perp\")"
            )),
        }
    }
}

impl fmt::Display for KalshiCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One band of Kalshi's dynamic `price_ranges` grid for event markets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriceRange {
    pub start: String,
    pub end: String,
    pub step: String,
}

/// Self-describing market definition written into every Kalshi Avro segment
/// header (`market_definition`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MarketDefinition {
    pub schema_version: u32,
    pub instrument: String,
    pub category: KalshiCategory,
    pub ticker: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_ticker: Option<String>,
    pub kind: String,
    pub quote: String,
    /// Finest tick size in fixed-point dollars (e.g. `"0.01"` or `"0.0001"`).
    pub tick_size: String,
    /// Price grid bands for event markets (`start`, `end`, `step` in dollars).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub price_ranges: Vec<PriceRange>,
    /// Whether the market accepts 0.01-contract fractional sizes.
    #[serde(default)]
    pub fractional_trading_enabled: bool,
    /// Minimum order size in contracts (e.g. `"1.00"` or `"0.01"`).
    pub min_order_size: String,
    /// Margin/perp contract size in units of the underlying (e.g. `"0.010000"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_size: Option<String>,
    /// Margin/perp underlying multiplier (e.g. `"1.000000"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underlying_multiplier: Option<String>,
    /// Exchange shard index when reported by Kalshi.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exchange_index: Option<i32>,
    /// Margin/perp market version when reported by Kalshi.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_version: Option<i32>,
}

impl MarketDefinition {
    /// Base units represented by 1 Kalshi wire contract (`1.0` for binary event
    /// markets; `contract_size` for perp/margin markets, e.g. `0.0001` BTC for
    /// `KXBTCPERP` or `0.02` AAPL for `KXAAPLPERP`).
    pub fn contract_size_f64(&self) -> Result<f64, String> {
        match self.category {
            KalshiCategory::Event => Ok(1.0),
            KalshiCategory::Perp => match self.contract_size.as_deref().map(str::trim) {
                None | Some("") => Ok(1.0),
                Some(raw) => {
                    let v: f64 = raw.parse().map_err(|_| {
                        format!("invalid Kalshi contract_size {raw:?} on {}", self.ticker)
                    })?;
                    if !v.is_finite() || v <= 0.0 {
                        return Err(format!(
                            "Kalshi contract_size must be finite and > 0, got {raw:?} on {}",
                            self.ticker
                        ));
                    }
                    Ok(v)
                }
            },
        }
    }
}

/// Validate a Kalshi native market ticker.
pub fn validate_ticker(ticker: &str) -> Result<&str, String> {
    let trimmed = ticker.trim();
    if trimmed.is_empty() {
        return Err("Kalshi ticker must not be empty".to_owned());
    }
    if trimmed.len() > 128 {
        return Err(format!("Kalshi ticker {trimmed:?} exceeds 128 characters"));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!(
            "Kalshi ticker {trimmed:?} contains invalid characters (allowed: ASCII alphanumerics, '-', '_', '.')"
        ));
    }
    Ok(trimmed)
}

/// ISO-4217 FX currency codes used to recognize 6-letter FX perp stems
/// (`EURUSD`, `USDJPY`, `EURCHF`, etc.) that already include their quote
/// currency.
const FX_CURRENCIES: &[&str] = &[
    "AUD", "BRL", "CAD", "CHF", "CNH", "EUR", "GBP", "HKD", "INR", "JPY", "KRW", "MXN", "NOK",
    "NZD", "SEK", "SGD", "TRY", "USD", "ZAR",
];

fn is_six_letter_fx_pair(stem: &str) -> bool {
    stem.len() == 6
        && stem.is_ascii()
        && FX_CURRENCIES.contains(&&stem[..3])
        && FX_CURRENCIES.contains(&&stem[3..])
}

/// Extract the stripped base/pair stem from a Kalshi margin ticker
/// (`KXBTCPERP` → `BTC`, `KXXRPPERP1` → `XRP`, `KXBRENTFUTURE` → `BRENT`,
/// `KXEURUSDPERP` → `EURUSD`).
fn strip_perp_ticker_stem(upper: &str) -> &str {
    let without_kx = upper.strip_prefix("KX").unwrap_or(upper);
    let without_digits = without_kx.trim_end_matches(|c: char| c.is_ascii_digit());
    if let Some(stem) = without_digits.strip_suffix("PERP")
        && !stem.is_empty()
    {
        return stem;
    }
    if let Some(stem) = without_digits.strip_suffix("FUTURE")
        && !stem.is_empty()
    {
        return stem;
    }
    without_kx
}

/// Derive `(canonical_instrument_id, quote_currency)` for a Kalshi margin/perp
/// market using Monte's `<BASE><QUOTE>P` convention under `KALSHI.PERP.`:
/// - USD-quoted equities, crypto, metals, indices, and rolling energy futures:
///   `KXBTCPERP` → `KALSHI.PERP.BTCUSDP`, `KXAAPLPERP` → `KALSHI.PERP.AAPLUSDP`,
///   `KXBRENTFUTURE` → `KALSHI.PERP.BRENTUSDP`, demo `KXXRPPERP1` → `KALSHI.PERP.XRPUSDP`.
/// - FX pairs (`asset_class == "FX"`, `underlying_ticker` starting with `FX.`,
///   or 6-letter ISO FX pair stem):
///   `KXEURUSDPERP` → `KALSHI.PERP.EURUSDP`, `KXUSDJPYPERP` → `KALSHI.PERP.USDJPYP`.
pub fn canonical_perp_instrument_and_quote(
    ticker: &str,
    asset_class: Option<&str>,
    underlying_ticker: Option<&str>,
) -> Result<(String, String), String> {
    let valid = validate_ticker(ticker)?;
    let upper = valid.to_ascii_uppercase();
    let stem = strip_perp_ticker_stem(&upper);
    let is_fx = asset_class.is_some_and(|a| a.eq_ignore_ascii_case("fx"))
        || underlying_ticker.is_some_and(|u| u.to_ascii_uppercase().starts_with("FX."))
        || is_six_letter_fx_pair(stem);
    if is_fx && stem.len() == 6 && stem.is_ascii() {
        let quote = stem[3..].to_owned();
        Ok((format!("{VENUE}.PERP.{stem}P"), quote))
    } else if is_fx {
        Ok((format!("{VENUE}.PERP.{stem}P"), "USD".to_owned()))
    } else {
        Ok((format!("{VENUE}.PERP.{stem}USDP"), "USD".to_owned()))
    }
}

/// Canonical Monte instrument ID for a Kalshi market:
/// - Event markets: `KALSHI.<TICKER>` (e.g. `KALSHI.KXBTC-26DEC31-T100000`)
/// - Perp/margin markets: `KALSHI.PERP.<BASE><QUOTE>P` (e.g. `KALSHI.PERP.BTCUSDP`,
///   `KALSHI.PERP.EURUSDP`, `KALSHI.PERP.BRENTUSDP`)
pub fn canonical_instrument_id(category: KalshiCategory, ticker: &str) -> Result<String, String> {
    let valid = validate_ticker(ticker)?;
    let upper = valid.to_ascii_uppercase();
    match category {
        KalshiCategory::Event => {
            if upper.starts_with("PERP.") {
                return Err(format!(
                    "Kalshi event ticker {ticker:?} must not start with reserved PERP. namespace"
                ));
            }
            Ok(format!("{VENUE}.{upper}"))
        }
        KalshiCategory::Perp => {
            let (id, _) = canonical_perp_instrument_and_quote(valid, None, None)?;
            Ok(id)
        }
    }
}

/// Derive the `(KalshiCategory, symbol)` implied by a canonical `KALSHI.*`
/// instrument ID (`KALSHI.<TICKER>` or `KALSHI.PERP.<SYMBOL>`).
pub fn parse_instrument_id(instrument: &str) -> Result<(KalshiCategory, &str), String> {
    let Some((venue, rest)) = instrument.split_once('.') else {
        return Err(format!(
            "invalid Kalshi instrument ID {instrument:?}: expected KALSHI.<TICKER> or KALSHI.PERP.<SYMBOL>"
        ));
    };
    if venue != VENUE {
        return Err(format!(
            "instrument {instrument:?} does not belong to venue {VENUE}"
        ));
    }
    if let Some(symbol) = rest.strip_prefix("PERP.") {
        validate_ticker(symbol)?;
        Ok((KalshiCategory::Perp, symbol))
    } else {
        validate_ticker(rest)?;
        Ok((KalshiCategory::Event, rest))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_names_pin_event_and_perp_formats() {
        assert_eq!(
            canonical_instrument_id(KalshiCategory::Event, "HIGHNY-24JAN01-T60").unwrap(),
            "KALSHI.HIGHNY-24JAN01-T60"
        );
        assert_eq!(
            canonical_instrument_id(KalshiCategory::Event, "kxbtc-26dec31-t100000").unwrap(),
            "KALSHI.KXBTC-26DEC31-T100000"
        );
        // Crypto, equities, metals, indices, demo-suffixed perps
        for (ticker, expected) in [
            ("KXBTCPERP", "KALSHI.PERP.BTCUSDP"),
            ("KXETHPERP", "KALSHI.PERP.ETHUSDP"),
            ("KXXRPPERP", "KALSHI.PERP.XRPUSDP"),
            ("KXXRPPERP1", "KALSHI.PERP.XRPUSDP"),
            ("KXAAPLPERP", "KALSHI.PERP.AAPLUSDP"),
            ("KXBRKBPERP", "KALSHI.PERP.BRKBUSDP"),
            ("KXKSHIBPERP", "KALSHI.PERP.KSHIBUSDP"),
            ("KXGOLDPERP", "KALSHI.PERP.GOLDUSDP"),
            ("KXUS500PERP", "KALSHI.PERP.US500USDP"),
            ("KXUSTECH100PERP", "KALSHI.PERP.USTECH100USDP"),
            ("kxxomperp1", "KALSHI.PERP.XOMUSDP"),
            // Energy rolling 1M futures
            ("KXBRENTFUTURE", "KALSHI.PERP.BRENTUSDP"),
            ("KXDIESELFUTURE", "KALSHI.PERP.DIESELUSDP"),
            ("KXHHGASFUTURE", "KALSHI.PERP.HHGASUSDP"),
            ("KXRBOBFUTURE", "KALSHI.PERP.RBOBUSDP"),
            ("KXTTFFUTURE", "KALSHI.PERP.TTFUSDP"),
            ("KXWTIFUTURE", "KALSHI.PERP.WTIUSDP"),
            // FX pairs (quote already in ticker)
            ("KXAUDUSDPERP", "KALSHI.PERP.AUDUSDP"),
            ("KXEURUSDPERP", "KALSHI.PERP.EURUSDP"),
            ("KXGBPUSDPERP", "KALSHI.PERP.GBPUSDP"),
            ("KXUSDCADPERP", "KALSHI.PERP.USDCADP"),
            ("KXUSDJPYPERP", "KALSHI.PERP.USDJPYP"),
            ("KXEURCHFPERP", "KALSHI.PERP.EURCHFP"),
        ] {
            assert_eq!(
                canonical_instrument_id(KalshiCategory::Perp, ticker).unwrap(),
                expected,
                "ticker={ticker}"
            );
        }
        assert_eq!(
            canonical_perp_instrument_and_quote("KXUSDJPYPERP", Some("FX"), Some("FX.USD/JPY"))
                .unwrap(),
            ("KALSHI.PERP.USDJPYP".to_owned(), "JPY".to_owned())
        );
    }

    #[test]
    fn parse_instrument_id_round_trips() {
        assert_eq!(
            parse_instrument_id("KALSHI.KXBTC-26DEC31-T100000").unwrap(),
            (KalshiCategory::Event, "KXBTC-26DEC31-T100000")
        );
        assert_eq!(
            parse_instrument_id("KALSHI.PERP.BTCUSDP").unwrap(),
            (KalshiCategory::Perp, "BTCUSDP")
        );
        assert!(parse_instrument_id("POLYMARKET.FOO").is_err());
        assert!(parse_instrument_id("KALSHI.").is_err());
        assert!(parse_instrument_id("KALSHI.PERP.").is_err());
    }

    #[test]
    fn rejects_invalid_tickers() {
        assert!(canonical_instrument_id(KalshiCategory::Event, "").is_err());
        assert!(canonical_instrument_id(KalshiCategory::Event, "BAD/TICKER").is_err());
        assert!(canonical_instrument_id(KalshiCategory::Event, "PERP.FOO").is_err());
    }
}
