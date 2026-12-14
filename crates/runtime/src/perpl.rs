//! Assembling the Perpl live venue from runtime config and the environment.
//!
//! The market ID comes from the market list recording uses, so order entry
//! trades the book the strategy's data comes from; its units come from chain.
//! The config supplies only the tick, the leverage, and limits. Secrets come
//! from the environment (see [`crate::onchain`]). The key's wallet needs a
//! Perpl account with collateral deposited.

use crate::RuntimeBuildError;
use crate::onchain::{self, OnchainSecrets};
use crate::worker_venue::{WorkerLiveExecutionVenue, guard};
use monte_config::{PerplNetworkConfig, PerplVenueConfig, VenueConfig};
use monte_strategy::OrderSizeRules;
use monte_venues::evm::fees::{self, FeeCaps};
use monte_venues::perpl::forward::{self, PerplApiConfig};
use monte_venues::perpl::{
    DEFAULT_EXCHANGE, PerplExecutionVenue, PerplLiveSettings, PerplMarketParams,
    PerplMinimumAmounts, PerplRpcConfig, spawn_perpl_live_venue,
};
use monte_venues::strategy_key;
use std::time::Duration;

pub fn perpl_venue_config(venue: &VenueConfig) -> Result<&PerplVenueConfig, RuntimeBuildError> {
    match venue {
        VenueConfig::Perpl(venue) => Ok(venue),
        other => Err(RuntimeBuildError::UnsupportedVenue(
            other.venue_type().to_owned(),
        )),
    }
}

pub fn perpl_shutdown_grace(venue: &PerplVenueConfig) -> Duration {
    onchain::shutdown_grace(venue.shutdown_grace_secs)
}

/// The Monad chain the Perpl exchange is deployed on.
fn perpl_chain_id(venue: &PerplVenueConfig) -> u64 {
    match venue.network.unwrap_or_default() {
        PerplNetworkConfig::Mainnet => forward::MAINNET_CHAIN_ID,
        PerplNetworkConfig::Testnet => forward::TESTNET_CHAIN_ID,
    }
}

/// Exchange contract address: defaults to mainnet's `DEFAULT_EXCHANGE`, and
/// refuses testnet configs without an explicit override.
pub(crate) fn perpl_exchange_address(venue: &PerplVenueConfig) -> Result<String, RuntimeBuildError> {
    if let Some(address) = venue.exchange_address.clone() {
        return Ok(address);
    }
    match venue.network.unwrap_or_default() {
        PerplNetworkConfig::Mainnet => Ok(DEFAULT_EXCHANGE.to_owned()),
        PerplNetworkConfig::Testnet => {
            Err(RuntimeBuildError::MissingField("venue.exchange_address"))
        }
    }
}

/// Connect to Perpl and start the venue. Refuses an account that is missing,
/// frozen, or has pending transactions, and cancels the orders it already
/// rests on the perpetual before the strategy sends any. Returns the venue
/// and the perpetual's size rules.
pub fn build_perpl_live_venue(
    venue_config: &VenueConfig,
) -> Result<(WorkerLiveExecutionVenue, OrderSizeRules), RuntimeBuildError> {
    let venue = perpl_venue_config(venue_config)?;
    let instrument = venue
        .instrument
        .clone()
        .ok_or(RuntimeBuildError::MissingField("venue.instrument"))?;
    let tick_size = venue
        .tick_size
        .ok_or(RuntimeBuildError::MissingField("venue.tick_size"))?;
    let leverage_hdths = leverage_hdths(
        venue
            .leverage
            .ok_or(RuntimeBuildError::MissingField("venue.leverage"))?,
    )?;
    let perp_id = monte_market_data::perpl::market_id(instrument.as_str()).ok_or_else(|| {
        RuntimeBuildError::InvalidField {
            field: "venue.instrument",
            message: format!("{instrument} is not in Perpl's market list"),
        }
    })?;
    let chain_id = perpl_chain_id(venue);
    let exchange_address = perpl_exchange_address(venue)?;
    if venue.forwarded() {
        return build_forwarded(
            venue,
            instrument,
            tick_size,
            leverage_hdths,
            perp_id,
            exchange_address,
        );
    }
    let secrets = OnchainSecrets::claim("Perpl", venue_config.private_key_env())?;

    let params =
        PerplMarketParams::fetch(&secrets.rpc_url, chain_id, &exchange_address, perp_id, instrument)
            .map_err(venue_error)?;
    check_tick_size(&params, tick_size)?;
    let order_rules = crate::order_rules::perpl_order_rules(&params);
    warn_of_minimum_amounts(
        PerplMinimumAmounts::fetch(&secrets.rpc_url, &params, &exchange_address)
            .map_err(venue_error)?,
    );
    let rpc_config = PerplRpcConfig {
        rpc_url: secrets.rpc_url,
        private_key_hex: secrets.private_key_hex,
        exchange_address,
        chain_id,
        fees: secrets.fees,
        pending_timeout: onchain::pending_timeout(venue.pending_timeout_secs),
    };
    let execution =
        PerplExecutionVenue::from_rpc(rpc_config, params, leverage_hdths).map_err(venue_error)?;
    let live =
        spawn_perpl_live_venue(execution, PerplLiveSettings::default()).map_err(venue_error)?;
    Ok((
        guard(
            live,
            venue.max_order_quantity,
            venue.max_order_quote_notional,
        ),
        order_rules,
    ))
}

/// Start a venue whose orders Perpl forwards (`order_entry` `forwarded`):
/// no wallet key, just `RPC_URL` to read the chain and the API key from the
/// environment. Claims the account's wallet, so no other strategy trades it.
fn build_forwarded(
    venue: &PerplVenueConfig,
    instrument: monte_core::InstrumentId,
    tick_size: f64,
    leverage_hdths: u128,
    perp_id: u64,
    exchange_address: String,
) -> Result<(WorkerLiveExecutionVenue, OrderSizeRules), RuntimeBuildError> {
    let account_address = venue
        .account_address
        .clone()
        .ok_or(RuntimeBuildError::MissingField("venue.account_address"))?;
    let secret_error = |error: String| RuntimeBuildError::Venue(format!("Perpl: {error}"));
    let rpc_url = fees::rpc_url_from_env().map_err(|e| secret_error(e.to_string()))?;
    let fee_caps = FeeCaps::from_env().map_err(|e| secret_error(e.to_string()))?;
    let api = perpl_api_config(venue).map_err(secret_error)?;
    crate::wallet_lock::claim(&account_address)?;
    let params = PerplMarketParams::fetch(
        &rpc_url,
        api.chain_id,
        &exchange_address,
        perp_id,
        instrument,
    )
    .map_err(venue_error)?;
    check_tick_size(&params, tick_size)?;
    let order_rules = crate::order_rules::perpl_order_rules(&params);
    warn_of_minimum_amounts(
        PerplMinimumAmounts::fetch(&rpc_url, &params, &exchange_address).map_err(venue_error)?,
    );
    let ttl_blocks = forward::order_ttl_blocks(&api.api_url, perp_id).map_err(venue_error)?;
    let execution = PerplExecutionVenue::from_forwarding(
        api,
        rpc_url,
        fee_caps,
        exchange_address,
        &account_address,
        params,
        leverage_hdths,
        ttl_blocks,
    )
    .map_err(venue_error)?;
    eprintln!("Perpl: orders forwarded through Perpl's API for {account_address}");
    let live =
        spawn_perpl_live_venue(execution, PerplLiveSettings::default()).map_err(venue_error)?;
    Ok((
        guard(
            live,
            venue.max_order_quantity,
            venue.max_order_quote_notional,
        ),
        order_rules,
    ))
}

/// Where and as whom a forwarded venue reaches Perpl's API.
fn perpl_api_config(venue: &PerplVenueConfig) -> Result<PerplApiConfig, String> {
    let (api_url, ws_url, chain_id) = match venue.network.unwrap_or_default() {
        PerplNetworkConfig::Mainnet => (
            forward::MAINNET_API_URL,
            forward::MAINNET_WS_URL,
            forward::MAINNET_CHAIN_ID,
        ),
        PerplNetworkConfig::Testnet => (
            forward::TESTNET_API_URL,
            forward::TESTNET_WS_URL,
            forward::TESTNET_CHAIN_ID,
        ),
    };
    Ok(PerplApiConfig {
        api_url: api_url.to_owned(),
        ws_url: ws_url.to_owned(),
        chain_id,
        api_key: strategy_key::from_env_named(venue.api_key_env())?,
        api_secret_hex: strategy_key::from_env_named(venue.api_secret_env())?,
    })
}

/// The strategy sizes no order by Perpl's minimum amounts, which differ for
/// orders that open and close a position and were zero when this was
/// written. Say so if the exchange sets one, as its orders may then be
/// refused.
fn warn_of_minimum_amounts(minimums: PerplMinimumAmounts) {
    if minimums.post > 0.0 || minimums.settle > 0.0 {
        eprintln!(
            "Perpl sets a minimum order amount (post {}, settle {} collateral) the strategy does \
             not size orders by; orders under it will be refused",
            minimums.post, minimums.settle
        );
    }
}

/// The exchange takes leverage in hundredths.
fn leverage_hdths(leverage: f64) -> Result<u128, RuntimeBuildError> {
    let hdths = (leverage * 100.0).round();
    if !leverage.is_finite() || hdths < 1.0 || (hdths - leverage * 100.0).abs() > 1e-6 {
        return Err(RuntimeBuildError::InvalidField {
            field: "venue.leverage",
            message: format!("{leverage} is not a positive whole number of hundredths"),
        });
    }
    Ok(hdths as u128)
}

/// Every price the strategy can quote is a multiple of `tick_size`, so the
/// tick itself must land on the market's price grid.
fn check_tick_size(params: &PerplMarketParams, tick_size: f64) -> Result<(), RuntimeBuildError> {
    params
        .raw_price(tick_size)
        .map(|_| ())
        .map_err(|error| RuntimeBuildError::InvalidField {
            field: "venue.tick_size",
            message: format!(
                "{tick_size} is not on this market's price grid of {} decimals ({error})",
                params.price_decimals
            ),
        })
}

fn venue_error(error: monte_execution::ExecutionError) -> RuntimeBuildError {
    RuntimeBuildError::Venue(format!("Perpl: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use monte_core::InstrumentId;

    fn mon() -> PerplMarketParams {
        // Mainnet MON as getPerpetualInfo reports it.
        PerplMarketParams {
            instrument: InstrumentId::from("PERPL.MONAUSDP"),
            perp_id: 10,
            price_decimals: 6,
            lot_decimals: 0,
            collateral_decimals: 6,
        }
    }

    #[test]
    fn tick_size_must_land_on_the_price_grid() {
        assert!(check_tick_size(&mon(), 0.000001).is_ok());
        assert!(check_tick_size(&mon(), 0.00001).is_ok());
        let error = check_tick_size(&mon(), 0.0000001).unwrap_err();
        assert!(error.to_string().contains("venue.tick_size"), "{error}");
    }

    #[test]
    fn leverage_is_sent_in_hundredths() {
        assert_eq!(leverage_hdths(5.0).unwrap(), 500);
        assert_eq!(leverage_hdths(2.5).unwrap(), 250);
        assert!(leverage_hdths(2.505).is_err());
        assert!(leverage_hdths(0.0).is_err());
    }

    #[test]
    fn network_selects_monad_chain_and_requires_testnet_exchange() {
        let venue = |body: serde_json::Value| -> PerplVenueConfig {
            serde_json::from_value(body).unwrap()
        };
        assert_eq!(perpl_chain_id(&venue(serde_json::json!({}))), 143);
        assert_eq!(
            perpl_chain_id(&venue(serde_json::json!({"network": "mainnet"}))),
            143
        );
        assert_eq!(
            perpl_chain_id(&venue(serde_json::json!({"network": "testnet"}))),
            10143
        );
        assert_eq!(
            perpl_exchange_address(&venue(serde_json::json!({}))).unwrap(),
            DEFAULT_EXCHANGE
        );
        assert!(perpl_exchange_address(&venue(serde_json::json!({"network": "testnet"}))).is_err());
        assert_eq!(
            perpl_exchange_address(&venue(serde_json::json!({
                "network": "testnet",
                "exchange_address": "0x2222222222222222222222222222222222222222"
            })))
            .unwrap(),
            "0x2222222222222222222222222222222222222222"
        );
    }
}
