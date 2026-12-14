use crate::validation::{
    ValidationError, validate_nonzero_options, validate_order_caps, validate_positive_option,
    validate_venue_instrument,
};
use monte_core::InstrumentId;
use serde::Deserialize;

/// A Lighter perp, traded with transactions an API key signs, sent over
/// Lighter's REST API. The market's units and minimums are read from Lighter
/// at startup, so only what it cannot say is configured here. The key is the
/// API private key (40 bytes of hex), from `private_key_env`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LighterVenueConfig {
    #[serde(default)]
    pub instrument: Option<InstrumentId>,
    /// Price tick the strategy rounds to: a whole number of the market's.
    #[serde(default)]
    pub tick_size: Option<f64>,
    /// The market's index, e.g. 91 for the MON perp. Required.
    #[serde(default)]
    pub market_index: Option<i64>,
    /// The account traded (`accountsByL1Address` lists them). Required.
    #[serde(default)]
    pub account_index: Option<i64>,
    /// The API key's index on the account, 4 to 254 (0 to 3 are Lighter's
    /// apps'). Required.
    #[serde(default)]
    pub api_key_index: Option<u64>,
    /// Defaults to mainnet (production).
    #[serde(default)]
    pub network: Option<LighterNetworkConfig>,
    /// How long graceful shutdown waits for cancels to be confirmed.
    #[serde(default)]
    pub shutdown_grace_secs: Option<u64>,
    #[serde(default)]
    pub max_order_quantity: Option<f64>,
    #[serde(default)]
    pub max_order_quote_notional: Option<f64>,
    /// The environment variable holding this venue's API private key;
    /// defaults to `STRATEGY_PRIVATE_KEY`. Venues of one strategy share a key
    /// only where their nonces cannot collide (see [`crate::KeyUse::can_share`]).
    #[serde(default)]
    pub private_key_env: Option<String>,
}

pub type LighterNetworkConfig = super::NetworkConfig;

pub(crate) fn validate_lighter_venue(
    venue: &LighterVenueConfig,
    errors: &mut Vec<ValidationError>,
) {
    validate_venue_instrument(venue.instrument.as_ref(), "LIGHTER.", "Lighter", errors);
    validate_positive_option(venue.tick_size, "venue.tick_size", errors);
    match venue.market_index {
        None => errors.push(ValidationError::new(
            "venue.market_index",
            "missing integer field",
        )),
        Some(index) if index < 0 => errors.push(ValidationError::new(
            "venue.market_index",
            "must be a market index, such as 91",
        )),
        Some(_) => {}
    }
    match venue.account_index {
        None => errors.push(ValidationError::new(
            "venue.account_index",
            "missing integer field",
        )),
        Some(index) if index < 1 => errors.push(ValidationError::new(
            "venue.account_index",
            "must be the account's index, a positive integer",
        )),
        Some(_) => {}
    }
    // Lighter reserves API keys 0 to 3 for its own apps, and 255 is no key.
    match venue.api_key_index {
        None => errors.push(ValidationError::new(
            "venue.api_key_index",
            "missing integer field",
        )),
        Some(index) if !(4..=254).contains(&index) => errors.push(ValidationError::new(
            "venue.api_key_index",
            "must be from 4 to 254",
        )),
        Some(_) => {}
    }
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
