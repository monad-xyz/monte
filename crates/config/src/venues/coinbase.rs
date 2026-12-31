use crate::validation::{
    ValidationError, validate_env_names, validate_nonzero_options, validate_order_caps,
    validate_positive_option, validate_required_string_option, validate_venue_instrument,
};
use monte_core::InstrumentId;
use serde::Deserialize;

/// The default environment variable holding a Coinbase CDP API key name.
pub const DEFAULT_COINBASE_API_KEY_NAME_ENV: &str = "COINBASE_API_KEY_NAME";

/// A Coinbase Advanced Trade spot product, traded over REST with fills and
/// order updates on the authenticated `user` WebSocket channel. Product grids
/// and minimum sizes are read from Coinbase at startup.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoinbaseVenueConfig {
    #[serde(default)]
    pub instrument: Option<InstrumentId>,
    /// Price tick the strategy rounds to; must be a multiple of the product's
    /// `quote_increment`.
    #[serde(default)]
    pub tick_size: Option<f64>,
    /// Coinbase native product ID, e.g. `MON-USD` or `BTC-USD`. Required.
    #[serde(default)]
    pub product_id: Option<String>,
    /// The base balance the account holds when flat (required to trade live).
    #[serde(default)]
    pub target_base_quantity: Option<f64>,
    /// How long graceful shutdown waits for cancels to be confirmed.
    #[serde(default)]
    pub shutdown_grace_secs: Option<u64>,
    #[serde(default)]
    pub max_order_quantity: Option<f64>,
    #[serde(default)]
    pub max_order_quote_notional: Option<f64>,
    /// Environment variable holding the CDP API key name; defaults to
    /// `COINBASE_API_KEY_NAME`.
    #[serde(default)]
    pub api_key_name_env: Option<String>,
    /// Environment variable holding the CDP API private key (Ed25519 or ECDSA
    /// P-256); defaults to `STRATEGY_PRIVATE_KEY`.
    #[serde(default)]
    pub private_key_env: Option<String>,
}

impl CoinbaseVenueConfig {
    pub fn api_key_name_env(&self) -> &str {
        self.api_key_name_env
            .as_deref()
            .unwrap_or(DEFAULT_COINBASE_API_KEY_NAME_ENV)
    }
}

pub(crate) fn validate_coinbase_venue(
    venue: &CoinbaseVenueConfig,
    errors: &mut Vec<ValidationError>,
) {
    validate_venue_instrument(venue.instrument.as_ref(), "COINBASE.", "Coinbase", errors);
    validate_positive_option(venue.tick_size, "venue.tick_size", errors);
    validate_required_string_option(venue.product_id.as_deref(), "venue.product_id", errors);
    if let Some(product_id) = venue.product_id.as_deref()
        && !product_id.trim().is_empty()
    {
        let valid_spot = product_id.split_once('-').is_some_and(|(base, quote)| {
            !base.is_empty()
                && !quote.is_empty()
                && !quote.contains('-')
                && !quote.eq_ignore_ascii_case("PERP")
                && !quote.eq_ignore_ascii_case("INTX")
                && base.bytes().all(|b| b.is_ascii_alphanumeric())
                && quote.bytes().all(|b| b.is_ascii_alphanumeric())
        });
        if !valid_spot {
            errors.push(ValidationError::new(
                "venue.product_id",
                "must be a Coinbase spot product ID, such as MON-USD or BTC-USD",
            ));
        }
    }
    validate_env_names(
        &[(venue.api_key_name_env.as_deref(), "venue.api_key_name_env")],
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
