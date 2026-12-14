use crate::validation::{
    ValidationError, is_address, validate_nonzero_options, validate_order_caps,
    validate_positive_option, validate_required_string_option, validate_venue_instrument,
    validate_whole_leverage,
};
use monte_core::InstrumentId;
use serde::Deserialize;

/// A Hyperliquid perp on the main dex, traded over Hyperliquid's websocket
/// with actions the strategy key signs. The asset index and size decimals are
/// read from Hyperliquid at startup, so only what it cannot say is configured
/// here.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HyperliquidVenueConfig {
    #[serde(default)]
    pub instrument: Option<InstrumentId>,
    /// Price tick the strategy rounds to; startup checks that its multiples
    /// near the market fit Hyperliquid's price grid.
    #[serde(default)]
    pub tick_size: Option<f64>,
    /// The perp's coin, e.g. `BTC`.
    #[serde(default)]
    pub native_id: Option<String>,
    /// Cross-margin leverage, a whole number such as 5 for 5x. Startup sets it
    /// on the account. Required.
    #[serde(default)]
    pub leverage: Option<f64>,
    /// Defaults to mainnet (production).
    #[serde(default)]
    pub network: Option<HyperliquidNetworkConfig>,
    /// The account traded when `STRATEGY_PRIVATE_KEY` is an API wallet the
    /// account approved; unset when the key is the account's own.
    #[serde(default)]
    pub account_address: Option<String>,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HyperliquidNetworkConfig {
    #[default]
    Mainnet,
    Testnet,
}

pub(crate) fn validate_hyperliquid_venue(
    venue: &HyperliquidVenueConfig,
    errors: &mut Vec<ValidationError>,
) {
    validate_venue_instrument(
        venue.instrument.as_ref(),
        "HYPERLIQUID.",
        "Hyperliquid",
        errors,
    );
    validate_positive_option(venue.tick_size, "venue.tick_size", errors);
    validate_required_string_option(venue.native_id.as_deref(), "venue.native_id", errors);
    // Order entry trades main-dex perps only: spot pairs (`@107`,
    // `PURR/USDC`), builder-dex perps (`xyz:TSLA`), and HIP-4 outcome markets
    // (`#538920`) use different asset IDs and margin/settlement rules.
    if let Some(coin) = venue.native_id.as_deref().map(str::trim)
        && (coin.starts_with('@')
            || coin.starts_with('#')
            || coin.contains('/')
            || coin.contains(':'))
    {
        errors.push(ValidationError::new(
            "venue.native_id",
            "must be a perp on Hyperliquid's main dex, such as BTC",
        ));
    }
    // Hyperliquid takes whole leverage; its cap is checked at startup.
    validate_whole_leverage(venue.leverage, errors);
    if let Some(account) = venue.account_address.as_deref()
        && !is_address(account)
    {
        errors.push(ValidationError::new(
            "venue.account_address",
            "must be a 0x-prefixed 20-byte hex address",
        ));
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
