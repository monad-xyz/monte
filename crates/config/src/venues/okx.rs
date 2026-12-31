use crate::validation::{
    ValidationError, validate_env_names, validate_nonzero_options, validate_order_caps,
    validate_positive_option, validate_required_string_option, validate_venue_instrument,
    validate_whole_leverage,
};
use monte_core::InstrumentId;
use serde::Deserialize;

/// Default environment variables holding an OKX venue's API credentials.
pub const DEFAULT_OKX_API_KEY_ENV: &str = "OKX_API_KEY";
pub const DEFAULT_OKX_API_SECRET_ENV: &str = "OKX_API_SECRET";
pub const DEFAULT_OKX_API_PASSPHRASE_ENV: &str = "OKX_API_PASSPHRASE";

/// An OKX spot pair or perpetual swap, traded over OKX's v5 private WebSocket
/// with HMAC-SHA256 API credentials.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OkxVenueConfig {
    #[serde(default)]
    pub instrument: Option<InstrumentId>,
    /// Price tick the strategy rounds to; startup checks it is a whole
    /// multiple of OKX's `tickSz`.
    #[serde(default)]
    pub tick_size: Option<f64>,
    /// OKX instrument ID, e.g. `BTC-USDT` (spot) or `BTC-USDT-SWAP` (perp).
    #[serde(default)]
    pub native_id: Option<String>,
    /// Cross-margin leverage for perpetual swaps (whole number >= 1).
    /// Required for swaps; refused on spot.
    #[serde(default)]
    pub leverage: Option<f64>,
    /// Base balance held when flat, for spot pairs. Required at live startup
    /// for spot; refused on swaps.
    #[serde(default)]
    pub target_base_quantity: Option<f64>,
    /// Defaults to mainnet (production); `testnet` connects to OKX Demo
    /// Trading (`wspap.okx.com` + `x-simulated-trading: 1`).
    #[serde(default)]
    pub network: Option<OkxNetworkConfig>,
    /// Environment variable holding the OKX API key; defaults to `OKX_API_KEY`.
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// Environment variable holding the OKX API secret; defaults to `OKX_API_SECRET`.
    #[serde(default)]
    pub api_secret_env: Option<String>,
    /// Environment variable holding the OKX API passphrase; defaults to
    /// `OKX_API_PASSPHRASE`.
    #[serde(default)]
    pub api_passphrase_env: Option<String>,
    /// How long graceful shutdown waits for cancels to be confirmed.
    #[serde(default)]
    pub shutdown_grace_secs: Option<u64>,
    #[serde(default)]
    pub max_order_quantity: Option<f64>,
    #[serde(default)]
    pub max_order_quote_notional: Option<f64>,
}

pub type OkxNetworkConfig = super::NetworkConfig;

impl OkxVenueConfig {
    pub fn api_key_env(&self) -> &str {
        self.api_key_env
            .as_deref()
            .unwrap_or(DEFAULT_OKX_API_KEY_ENV)
    }

    pub fn api_secret_env(&self) -> &str {
        self.api_secret_env
            .as_deref()
            .unwrap_or(DEFAULT_OKX_API_SECRET_ENV)
    }

    pub fn api_passphrase_env(&self) -> &str {
        self.api_passphrase_env
            .as_deref()
            .unwrap_or(DEFAULT_OKX_API_PASSPHRASE_ENV)
    }

    /// Whether this config trades an OKX perpetual swap (`-SWAP` / `P` suffix).
    pub fn is_perp(&self) -> bool {
        if let Some(native_id) = self.native_id.as_deref() {
            return native_id.ends_with("-SWAP");
        }
        self.instrument
            .as_ref()
            .and_then(|id| id.as_str().split_once('.'))
            .is_some_and(|(_, sym)| monte_core::is_perp_symbol(sym))
    }
}

pub(crate) fn validate_okx_venue(venue: &OkxVenueConfig, errors: &mut Vec<ValidationError>) {
    validate_venue_instrument(venue.instrument.as_ref(), "OKX.", "Okx", errors);
    validate_positive_option(venue.tick_size, "venue.tick_size", errors);
    validate_required_string_option(venue.native_id.as_deref(), "venue.native_id", errors);
    if let (Some(instrument), Some(native_id)) =
        (venue.instrument.as_ref(), venue.native_id.as_deref())
    {
        if let Some((_, symbol)) = instrument.as_str().split_once('.') {
            let inst_perp = monte_core::is_perp_symbol(symbol);
            let native_perp = native_id.ends_with("-SWAP");
            if inst_perp != native_perp {
                errors.push(ValidationError::new(
                    "venue.native_id",
                    format!(
                        "native_id {native_id:?} does not match {} instrument {instrument}",
                        if inst_perp { "perpetual" } else { "spot" }
                    ),
                ));
            }
        }
    }
    if venue.is_perp() {
        validate_whole_leverage(venue.leverage, errors);
        if venue.target_base_quantity.is_some() {
            errors.push(ValidationError::new(
                "venue.target_base_quantity",
                "only used for spot pairs, not perpetual swaps",
            ));
        }
    } else {
        if venue.leverage.is_some() {
            errors.push(ValidationError::new(
                "venue.leverage",
                "only used for perpetual swaps, not spot pairs",
            ));
        }
        // `target_base_quantity` is validated once in `validate_venue`.
    }
    validate_env_names(
        &[
            (venue.api_key_env.as_deref(), "venue.api_key_env"),
            (venue.api_secret_env.as_deref(), "venue.api_secret_env"),
            (
                venue.api_passphrase_env.as_deref(),
                "venue.api_passphrase_env",
            ),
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
