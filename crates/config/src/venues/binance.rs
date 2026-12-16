use crate::validation::{
    ValidationError, validate_env_names, validate_nonzero_options, validate_order_caps,
    validate_positive_option, validate_required_string_option, validate_venue_instrument,
    validate_whole_leverage,
};
use monte_core::InstrumentId;
use serde::Deserialize;

/// A Binance Spot or USD-M perpetual market, traded over Binance's WebSocket
/// API and User Data Stream. Market filters (tick, step, minimums) are read
/// from `exchangeInfo` at startup.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BinanceVenueConfig {
    #[serde(default)]
    pub instrument: Option<InstrumentId>,
    /// Price tick the strategy rounds to: a whole multiple of `PRICE_FILTER.tickSize`.
    #[serde(default)]
    pub tick_size: Option<f64>,
    /// `spot` or `perp` (USD-M perpetual). Optional: inferred from `instrument`
    /// when unset, and checked against `instrument` when set.
    #[serde(default)]
    pub category: Option<BinanceCategoryConfig>,
    /// Binance symbol as the venue spells it, e.g. `BTCUSDT`. Required.
    #[serde(default)]
    pub symbol: Option<String>,
    /// USD-M perpetual only: initial leverage, a whole number such as 5 for 5x.
    /// Required for `perp`, forbidden for `spot`.
    #[serde(default)]
    pub leverage: Option<f64>,
    /// Spot only: the base balance the account holds when flat. Required for
    /// `spot` live trading, forbidden for `perp`.
    #[serde(default)]
    pub target_base_quantity: Option<f64>,
    /// Defaults to mainnet (production).
    #[serde(default)]
    pub network: Option<BinanceNetworkConfig>,
    /// How long graceful shutdown waits for cancels to be confirmed.
    #[serde(default)]
    pub shutdown_grace_secs: Option<u64>,
    #[serde(default)]
    pub max_order_quantity: Option<f64>,
    #[serde(default)]
    pub max_order_quote_notional: Option<f64>,
    /// Environment variable holding the Binance API key; defaults to `BINANCE_API_KEY`.
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// Environment variable holding the Binance API secret (HMAC-SHA256 secret
    /// or Ed25519 PKCS#8 PEM); defaults to `BINANCE_API_SECRET`.
    #[serde(default)]
    pub api_secret_env: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BinanceCategoryConfig {
    Spot,
    Perp,
}

pub type BinanceNetworkConfig = super::NetworkConfig;

pub const DEFAULT_BINANCE_API_KEY_ENV: &str = "BINANCE_API_KEY";
pub const DEFAULT_BINANCE_API_SECRET_ENV: &str = "BINANCE_API_SECRET";

impl BinanceVenueConfig {
    /// Resolved category: explicit `category`, or inferred from `instrument`
    /// (`BINANCE.BTCUSDTP` -> `Perp`, `BINANCE.BTCUSDT` -> `Spot`).
    pub fn resolved_category(&self) -> Option<BinanceCategoryConfig> {
        if let Some(category) = self.category {
            return Some(category);
        }
        let symbol = self
            .instrument
            .as_ref()?
            .as_str()
            .strip_prefix("BINANCE.")?;
        Some(if monte_core::is_perp_symbol(symbol) {
            BinanceCategoryConfig::Perp
        } else {
            BinanceCategoryConfig::Spot
        })
    }

    pub fn is_perp(&self) -> bool {
        self.resolved_category() == Some(BinanceCategoryConfig::Perp)
    }

    pub fn api_key_env(&self) -> &str {
        self.api_key_env
            .as_deref()
            .unwrap_or(DEFAULT_BINANCE_API_KEY_ENV)
    }

    pub fn api_secret_env(&self) -> &str {
        self.api_secret_env
            .as_deref()
            .unwrap_or(DEFAULT_BINANCE_API_SECRET_ENV)
    }
}

pub(crate) fn validate_binance_venue(
    venue: &BinanceVenueConfig,
    errors: &mut Vec<ValidationError>,
) {
    validate_venue_instrument(venue.instrument.as_ref(), "BINANCE.", "Binance", errors);
    validate_positive_option(venue.tick_size, "venue.tick_size", errors);
    validate_required_string_option(venue.symbol.as_deref(), "venue.symbol", errors);
    if let Some(symbol) = venue.symbol.as_deref()
        && (symbol.is_empty()
            || !symbol
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
    {
        errors.push(ValidationError::new(
            "venue.symbol",
            "must be uppercase ASCII letters and digits, e.g. BTCUSDT",
        ));
    }

    let inferred = venue
        .instrument
        .as_ref()
        .and_then(|id| id.as_str().strip_prefix("BINANCE."))
        .map(|sym| {
            if monte_core::is_perp_symbol(sym) {
                BinanceCategoryConfig::Perp
            } else {
                BinanceCategoryConfig::Spot
            }
        });
    if let (Some(explicit), Some(inferred)) = (venue.category, inferred)
        && explicit != inferred
    {
        errors.push(ValidationError::new(
            "venue.category",
            "does not match venue.instrument (perp instruments end in P)",
        ));
    }

    match venue.resolved_category() {
        Some(BinanceCategoryConfig::Perp) => {
            validate_whole_leverage(venue.leverage, errors);
            if venue.target_base_quantity.is_some() {
                errors.push(ValidationError::new(
                    "venue.target_base_quantity",
                    "only used for Binance spot; perps read position from the account",
                ));
            }
        }
        Some(BinanceCategoryConfig::Spot) => {
            if venue.leverage.is_some() {
                errors.push(ValidationError::new(
                    "venue.leverage",
                    "only used for Binance perp, not spot",
                ));
            }
        }
        None => {}
    }

    validate_env_names(
        &[
            (venue.api_key_env.as_deref(), "venue.api_key_env"),
            (venue.api_secret_env.as_deref(), "venue.api_secret_env"),
        ],
        errors,
    );
    validate_nonzero_options(
        &[(venue.shutdown_grace_secs, "venue.shutdown_grace_secs")],
        errors,
    );
    validate_order_caps(
        venue.max_order_quantity,
        venue.max_order_quote_notional,
        errors,
    );
}
