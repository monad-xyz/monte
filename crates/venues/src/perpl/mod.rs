//! Perpl order entry for one perpetual, through the exchange contract.
//!
//! Orders are post-only limits and IOCs that open or add to a position on
//! their side (and so reduce or flip the other side's); a replace changes the
//! resting order in place. Each request is one `execOrders` transaction that
//! logs its failure instead of reverting.
mod abi;
pub mod definition;
mod events;
pub mod forward;
mod live;
mod rpc;
mod venue;

pub use abi::{PerplCall, PerplMarketParams};
pub use live::{PerplLiveSettings, PerplLiveVenue, spawn_perpl_live_venue};
pub use rpc::{PerplMinimumAmounts, PerplRpcConfig, PerplRpcTransport};
pub use venue::PerplExecutionVenue;

use crate::evm::fees::FeeCaps;
use crate::evm::transport::{ChainReceipt, ChainTransport};
use crate::resting_at_startup::{cancel_resting, cancel_resting_at_startup};
use monte_execution::{ExecutionError, RejectReason};
use forward::startup::RestingForwardedOrders;
use forward::{PerplApiConfig, WsForwarder};
use std::collections::HashSet;

/// How long a forwarded venue's sweep after a fatal error waits for its
/// requests in flight to pass their last block: a request lives
/// `order_ttl_blocks` (20) blocks, about 8 s.
const FATAL_SWEEP_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The mainnet exchange, an upgradeable proxy.
pub const DEFAULT_EXCHANGE: &str = "0x34B6552d57a35a1D042CcAe1951BD1C370112a6F";
type Result<T> = std::result::Result<T, ExecutionError>;
fn error(message: impl Into<String>) -> ExecutionError {
    ExecutionError::new(message)
}

/// A request refused before it was sent, for breaking a rule of the venue's.
fn invalid_order(message: impl Into<String>) -> ExecutionError {
    ExecutionError::rejecting(RejectReason::InvalidOrder(message.into()))
}

/// A cancel or replace of an order that is no longer resting.
fn not_live(message: impl Into<String>) -> ExecutionError {
    ExecutionError::rejecting(RejectReason::OrderNotLive(message.into()))
}

impl PerplExecutionVenue<PerplRpcTransport> {
    /// Build a venue for the RPC signer's exchange account, with orders at
    /// `leverage_hdths` (the leverage in hundredths), after cancelling the
    /// orders the account already rests on this perpetual.
    pub fn from_rpc(
        config: PerplRpcConfig,
        params: PerplMarketParams,
        leverage_hdths: u128,
    ) -> Result<Self> {
        let exchange = config.exchange_address.clone();
        let (mut transport, account_id) = rpc::connect(config, &params)?;
        cancel_resting_at_startup(
            &mut rpc::RestingPerplOrders {
                transport: &mut transport,
                perp_id: params.perp_id,
                account_id,
                leverage_hdths,
                sweep: false,
                strict_other_markets: true,
            },
            "Perpl",
        )?;
        rpc::check_unlocked(&transport, &exchange)?;
        let perp_id = params.perp_id;
        Ok(
            Self::new(transport, params, exchange, account_id, leverage_hdths)?.with_fatal_sweep(
                Box::new(move |venue| {
                    // Wait for in-flight sends and confirm or replace any
                    // unconfirmed nonces before reading resting orders, so an
                    // unconfirmed submit cannot mine after an empty sweep.
                    venue.transport_mut().sweep_after_fatal(|transport| {
                        cancel_resting(
                            &mut rpc::RestingPerplOrders {
                                transport,
                                perp_id,
                                account_id,
                                leverage_hdths,
                                sweep: true,
                                strict_other_markets: false,
                            },
                            "Perpl",
                            "fatal error",
                        )
                    })
                }),
            ),
        )
    }

    /// Build a venue whose orders Perpl forwards (see [`forward`]): signs in
    /// to the API, refuses an account that is not `account_address`'s or does
    /// not allow forwarding, cancels the orders it already rests on this
    /// perpetual through the API, and then watches the chain for what its
    /// requests do. Holds no wallet key and sends no transaction.
    pub fn from_forwarding(
        api: PerplApiConfig,
        rpc_url: String,
        fees: FeeCaps,
        exchange: String,
        account_address: &str,
        params: PerplMarketParams,
        leverage_hdths: u128,
        ttl_blocks: u64,
    ) -> Result<Self> {
        let (mut forwarder, snapshot) = WsForwarder::connect(&api).map_err(error)?;
        let owner = account_address.to_ascii_lowercase();
        if snapshot.address != owner {
            return Err(error(format!(
                "the Perpl API key is enrolled for {}, not venue.account_address {owner}",
                snapshot.address
            )));
        }
        if !snapshot.forwarding {
            return Err(error(format!(
                "Perpl account {} does not allow order forwarding; call \
                 allowOrderForwarding(true) on the exchange from {owner} once",
                snapshot.account_id
            )));
        }
        let mut next_rq = forward::startup::first_request_id(snapshot.last_forwarded);
        let first_rq = next_rq;
        cancel_resting_at_startup(
            &mut RestingForwardedOrders {
                api: &api,
                forwarder: &mut forwarder,
                account: snapshot.account_id,
                perp_id: params.perp_id,
                leverage_hdths,
                ttl_blocks,
                next_rq: &mut next_rq,
                strict_other_markets: true,
            },
            "Perpl",
        )?;
        // Read the chain only after the startup cancels: their logs are not
        // this venue's, and are ignored by request ID should a slow node show
        // them later.
        let (transport, account_id) =
            rpc::connect_watching(rpc_url, api.chain_id, fees, &exchange, &owner, &params)?;
        if account_id != snapshot.account_id {
            return Err(error(format!(
                "Perpl's API names account {} for {owner}, the exchange {account_id}",
                snapshot.account_id
            )));
        }
        rpc::check_unlocked(&transport, &exchange)?;
        let startup: HashSet<u64> = (first_rq..next_rq).collect();
        let forwarding = venue::Forwarding::new(
            Box::new(forwarder),
            ttl_blocks,
            snapshot.last_forwarded,
            startup,
        );
        let perp_id = params.perp_id;
        Ok(
            Self::new(transport, params, exchange, account_id, leverage_hdths)?
                .with_forwarding(forwarding, next_rq)
                .with_fatal_sweep(Box::new(move |venue| {
                    // The forwarder orders nothing between requests: wait
                    // until none still in flight can land after the cancels.
                    venue.wait_out_forwarded(FATAL_SWEEP_WAIT);
                    let (next_rq, forwarder) =
                        venue.next_rq_and_forwarder().expect("a forwarded venue");
                    cancel_resting(
                        &mut RestingForwardedOrders {
                            api: &api,
                            forwarder,
                            account: account_id,
                            perp_id,
                            leverage_hdths,
                            ttl_blocks,
                            next_rq,
                            strict_other_markets: false,
                        },
                        "Perpl",
                        "fatal error",
                    )
                })),
        )
    }
}

#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod simulate_tests;
#[cfg(test)]
mod tests;
