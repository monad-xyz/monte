use crate::validation::{
    ValidationError, validate_nonzero_options, validate_order_caps, validate_positive_option,
    validate_required_string_option, validate_venue_instrument,
};
use monte_core::InstrumentId;
use monte_core::fees::{MAX_FEE_BPS, valid_fee_bps};
use serde::Deserialize;

/// A HelloTrade perpetual, traded over HelloTrade's websocket with orders the
/// strategy key signs. Instrument units (ID, precisions, minimum size) are read
/// from HelloTrade at startup, so only what it cannot say is configured here.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelloTradeVenueConfig {
    #[serde(default)]
    pub instrument: Option<InstrumentId>,
    /// Price tick the strategy rounds to; must land on the venue's price grid.
    #[serde(default)]
    pub tick_size: Option<f64>,
    /// HelloTrade's symbol for the instrument, e.g. `BTC`.
    #[serde(default)]
    pub native_id: Option<String>,
    /// Cross-margin leverage, a whole number such as 5 for 5x. Startup sets it
    /// on the account, so the margin each order reserves does not depend on
    /// whatever the account was left at. Required.
    #[serde(default)]
    pub leverage: Option<f64>,
    /// Defaults to mainnet (production); testnet is HelloTrade's staging.
    #[serde(default)]
    pub network: Option<HelloTradeNetworkConfig>,
    /// Fees in bps of notional (2 is 0.02%). Fills do not report their fee,
    /// so each one is charged these; a side left out takes the instrument's
    /// default (`monte_venues::fees::default_fee_bps`), HelloTrade's tier
    /// 0, which every fill pays at execution.
    #[serde(default)]
    pub maker_fee_bps: Option<f64>,
    #[serde(default)]
    pub taker_fee_bps: Option<f64>,
    /// How long graceful shutdown waits for cancels to be confirmed.
    #[serde(default)]
    pub shutdown_grace_secs: Option<u64>,
    #[serde(default)]
    pub max_order_quantity: Option<f64>,
    #[serde(default)]
    pub max_order_quote_notional: Option<f64>,
    /// The environment variable holding this venue's signing key; defaults
    /// to `STRATEGY_PRIVATE_KEY`. Venues of one strategy share a key only
    /// where their nonces cannot collide (see [`crate::KeyUse::can_share`]).
    #[serde(default)]
    pub private_key_env: Option<String>,
}

pub type HelloTradeNetworkConfig = super::NetworkConfig;

pub(crate) fn validate_hellotrade_venue(
    venue: &HelloTradeVenueConfig,
    errors: &mut Vec<ValidationError>,
) {
    validate_venue_instrument(
        venue.instrument.as_ref(),
        "HELLOTRADE.",
        "HelloTrade",
        errors,
    );
    validate_positive_option(venue.tick_size, "venue.tick_size", errors);
    validate_required_string_option(venue.native_id.as_deref(), "venue.native_id", errors);
    // HelloTrade takes whole leverage; its cap is checked at startup.
    if let Some(leverage) = validate_positive_option(venue.leverage, "venue.leverage", errors)
        && (leverage.fract() != 0.0 || leverage > f64::from(u32::MAX / 100))
    {
        errors.push(ValidationError::new(
            "venue.leverage",
            "must be a whole number, e.g. 5",
        ));
    }
    for (value, path) in [
        (venue.maker_fee_bps, "venue.maker_fee_bps"),
        (venue.taker_fee_bps, "venue.taker_fee_bps"),
    ] {
        if value.is_some_and(|bps| !valid_fee_bps(bps)) {
            errors.push(ValidationError::new(
                path,
                format!("must be in bps, below {MAX_FEE_BPS} in magnitude (2 is 0.02%)"),
            ));
        }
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
