use crate::validation::{
    ValidationError, is_address, validate_env_names, validate_nonzero_options, validate_order_caps,
    validate_positive_option, validate_venue_instrument,
};
use monte_core::InstrumentId;
use serde::Deserialize;

/// A Perpl perpetual, traded through the exchange contract. The market ID and
/// units come from the market list and the chain, so only what neither can
/// say is configured here.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PerplVenueConfig {
    #[serde(default)]
    pub instrument: Option<InstrumentId>,
    /// Price tick the strategy rounds to; must land on the market's price grid.
    #[serde(default)]
    pub tick_size: Option<f64>,
    /// The leverage every order is placed at, e.g. 5 for 5x; it sets the
    /// collateral each order locks. Required: the exchange reads zero as its
    /// maximum.
    #[serde(default)]
    pub leverage: Option<f64>,
    /// Defaults to Perpl's mainnet exchange.
    #[serde(default)]
    pub exchange_address: Option<String>,
    /// How long a sent transaction may go unconfirmed before the venue stops.
    #[serde(default)]
    pub pending_timeout_secs: Option<u64>,
    /// How long graceful shutdown waits for cancels to confirm.
    #[serde(default)]
    pub shutdown_grace_secs: Option<u64>,
    #[serde(default)]
    pub max_order_quantity: Option<f64>,
    #[serde(default)]
    pub max_order_quote_notional: Option<f64>,
    /// The environment variable holding this venue's signing key; defaults
    /// to `STRATEGY_PRIVATE_KEY`. Venues of one strategy share a key only
    /// where their nonces cannot collide (see [`crate::KeyUse::can_share`]). Not
    /// used with `order_entry` `forwarded`.
    #[serde(default)]
    pub private_key_env: Option<String>,
    /// How orders reach the exchange: `direct` (the default) sends each as
    /// this wallet's own transaction, paying gas; `forwarded` sends them to
    /// Perpl's trading API, whose forwarder submits them and pays the gas.
    #[serde(default)]
    pub order_entry: Option<PerplOrderEntry>,
    /// `forwarded` only, and required there: the wallet that owns the
    /// account. Startup checks that the API key was enrolled for it.
    #[serde(default)]
    pub account_address: Option<String>,
    /// `forwarded` only: the environment variable holding the API key's
    /// token (`X-API-Key`); defaults to `PERPL_API_KEY`.
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// `forwarded` only: the environment variable holding the API key's
    /// Ed25519 secret, hex; defaults to `PERPL_API_SECRET`.
    #[serde(default)]
    pub api_secret_env: Option<String>,
    /// Which Monad network the exchange is deployed on; defaults to mainnet
    /// (chain `143`). `testnet` (chain `10143`) requires `exchange_address`,
    /// because the default exchange is the mainnet deployment.
    #[serde(default)]
    pub network: Option<PerplNetworkConfig>,
}

/// How a Perpl venue's orders reach the exchange.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PerplOrderEntry {
    /// This wallet's own transactions.
    #[default]
    Direct,
    /// Perpl's order forwarding: the exchange submits and pays the gas.
    Forwarded,
}

pub type PerplNetworkConfig = super::NetworkConfig;

/// The environment variables a forwarded Perpl venue reads its API key from
/// when its config names none.
pub const DEFAULT_PERPL_API_KEY_ENV: &str = "PERPL_API_KEY";
pub const DEFAULT_PERPL_API_SECRET_ENV: &str = "PERPL_API_SECRET";

impl PerplVenueConfig {
    pub fn order_entry(&self) -> PerplOrderEntry {
        self.order_entry.unwrap_or_default()
    }

    pub fn forwarded(&self) -> bool {
        self.order_entry() == PerplOrderEntry::Forwarded
    }

    pub fn api_key_env(&self) -> &str {
        self.api_key_env
            .as_deref()
            .unwrap_or(DEFAULT_PERPL_API_KEY_ENV)
    }

    pub fn api_secret_env(&self) -> &str {
        self.api_secret_env
            .as_deref()
            .unwrap_or(DEFAULT_PERPL_API_SECRET_ENV)
    }
}

pub(crate) fn validate_perpl_venue(venue: &PerplVenueConfig, errors: &mut Vec<ValidationError>) {
    validate_venue_instrument(venue.instrument.as_ref(), "PERPL.", "Perpl", errors);
    validate_positive_option(venue.tick_size, "venue.tick_size", errors);
    // The exchange takes leverage in hundredths, and its own cap is checked
    // per order.
    if let Some(leverage) = validate_positive_option(venue.leverage, "venue.leverage", errors)
        && ((leverage * 100.0).round() - leverage * 100.0).abs() > 1e-6
    {
        errors.push(ValidationError::new(
            "venue.leverage",
            "must be a whole number of hundredths, e.g. 5 or 2.5",
        ));
    }
    match venue.exchange_address.as_deref() {
        Some(exchange) if !is_address(exchange) => errors.push(ValidationError::new(
            "venue.exchange_address",
            "must be a 0x-prefixed 20-byte address",
        )),
        Some(_) => {}
        None if venue.network == Some(PerplNetworkConfig::Testnet) => errors.push(
            ValidationError::new(
                "venue.exchange_address",
                "required with network testnet: the default exchange is Perpl's mainnet deployment",
            ),
        ),
        None => {}
    }
    validate_nonzero_options(
        &[
            (venue.pending_timeout_secs, "venue.pending_timeout_secs"),
            (venue.shutdown_grace_secs, "venue.shutdown_grace_secs"),
        ],
        errors,
    );
    validate_order_caps(
        venue.max_order_quantity,
        venue.max_order_quote_notional,
        errors,
    );
    if venue.forwarded() {
        match venue.account_address.as_deref() {
            None => errors.push(ValidationError::new(
                "venue.account_address",
                "required with order_entry forwarded: the wallet that owns the Perpl account",
            )),
            Some(address) if !is_address(address) => errors.push(ValidationError::new(
                "venue.account_address",
                "must be a 0x-prefixed 20-byte address",
            )),
            Some(_) => {}
        }
        if venue.private_key_env.is_some() {
            errors.push(ValidationError::new(
                "venue.private_key_env",
                "not used with order_entry forwarded, which signs no transaction; the API key \
                 comes from api_key_env and api_secret_env",
            ));
        }
        validate_env_names(
            &[
                (venue.api_key_env.as_deref(), "venue.api_key_env"),
                (venue.api_secret_env.as_deref(), "venue.api_secret_env"),
            ],
            errors,
        );
    } else {
        for (set, field) in [
            (venue.account_address.is_some(), "venue.account_address"),
            (venue.api_key_env.is_some(), "venue.api_key_env"),
            (venue.api_secret_env.is_some(), "venue.api_secret_env"),
        ] {
            if set {
                errors.push(ValidationError::new(
                    field,
                    "only used with order_entry forwarded",
                ));
            }
        }
    }
}
