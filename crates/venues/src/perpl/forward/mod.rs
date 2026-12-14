//! Perpl order entry through order forwarding: requests go to Perpl's trading
//! API, signed with an Ed25519 API key, and the exchange's administrator
//! submits each one on chain and pays its gas. The strategy's account must
//! allow it once (`allowOrderForwarding(true)` from the owner wallet).
//!
//! Only sending goes through the API. What a request did is read from the
//! chain, as for orders the account sends itself (see
//! [`super::venue::PerplExecutionVenue`]): a forwarded request's log carries
//! our request ID as its `orderDescId`. The API's order updates supply only
//! what the chain cannot:
//!
//! - refusals before the chain (`st` 7, Failed), for example a stale request
//!   ID or a post-only order the API sees would cross;
//! - the API's own ID for each order (`oid`), which cancels and changes must
//!   name, and which is not the exchange's order number;
//! - the account's forwarding permission and last forwarded request ID.
//!
//! Measured on mainnet from Tokyo (2026-11-28): a forwarded order shows in a
//! proposed block about 0.9 s after it is sent, and the API reports it about
//! one block later.

mod signing;
mod socket;
pub(crate) mod startup;
#[cfg(test)]
mod tests;

pub use socket::PerplApiConfig;
pub(crate) use socket::WsForwarder;

use super::{PerplCall, Result};
use crate::evm::transport::SendWaker;
use monte_core::Side;
use monte_execution::{ExecutionError, RejectReason};
use serde_json::{Value, json};

/// Perpl's production API.
pub const MAINNET_API_URL: &str = "https://app.perpl.xyz/api";
pub const MAINNET_WS_URL: &str = "wss://app.perpl.xyz";
pub const MAINNET_CHAIN_ID: u64 = crate::evm::chains::MONAD_CHAIN_ID;
pub const TESTNET_API_URL: &str = "https://testnet.perpl.xyz/api";
pub const TESTNET_WS_URL: &str = "wss://testnet.perpl.xyz";
pub const TESTNET_CHAIN_ID: u64 = crate::evm::chains::MONAD_TESTNET_CHAIN_ID;

/// The blocks past the head a request to market `perp_id` may execute in
/// (`order_ttl_blocks`), from the API's public context. 20 on every market
/// when this was written.
pub fn order_ttl_blocks(api_url: &str, perp_id: u64) -> Result<u64> {
    let url = format!("{}/v1/pub/context", api_url.trim_end_matches('/'));
    let context: Value = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .and_then(|client| client.get(&url).header("User-Agent", "monte").send())
        .and_then(reqwest::blocking::Response::error_for_status)
        .and_then(reqwest::blocking::Response::json)
        .map_err(|error| super::error(format!("Perpl context: {}", error.without_url())))?;
    context["markets"]
        .as_array()
        .and_then(|markets| {
            markets
                .iter()
                .find(|market| market["id"].as_u64() == Some(perp_id))
        })
        .and_then(|market| market["order_ttl_blocks"].as_u64())
        .filter(|&blocks| blocks > 0)
        .ok_or_else(|| {
            super::error(format!(
                "Perpl's API lists no order lifetime for market {perp_id}"
            ))
        })
}

/// An order's status in the API's order updates (`st`).
pub(crate) mod status {
    pub const FAILED: u8 = 7;
}

/// The API's order types (`t`): the exchange's `OrderDescEnum` plus one.
mod order_type {
    pub const OPEN_LONG: u8 = 1;
    pub const OPEN_SHORT: u8 = 2;
    pub const CANCEL: u8 = 5;
    pub const CHANGE: u8 = 7;
}

/// The API's order flags (`fl`).
mod flags {
    pub const GTC: u8 = 0;
    pub const POST_ONLY: u8 = 1;
    pub const IOC: u8 = 4;
}

/// `sr` 32: the request ID is not above the account's last forwarded one,
/// usually because another client used the account. Resent once under a new
/// ID.
pub(crate) const ORDER_DESC_ID_TOO_LOW: u16 = 32;

/// A refusal the venue makes up for a request the socket could not send.
pub(crate) const NOT_SENT_LOCALLY: u16 = u16::MAX;
/// A refusal for a per-order `429` from the API.
pub(crate) const RATE_LIMITED: u16 = u16::MAX - 1;
/// A request the API refused outright in its command status (`mt` 3, code
/// 400) for a last execution block outside the window its head allows.
pub(crate) const COMMAND_REFUSED_LAST_BLOCK: u16 = u16::MAX - 2;
/// A request the API refused outright in its command status for any other
/// reason; the status names it in its `error`, which the socket logs.
pub(crate) const COMMAND_REFUSED: u16 = u16::MAX - 3;

/// One request as the API takes it (`OrderRequest`, `mt` 22).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ForwardedOrder {
    /// The request ID: per account, strictly increasing, at most once.
    pub rq: u64,
    pub market: u64,
    pub account: u64,
    pub kind: u8,
    /// The API's ID of the order a cancel or change names.
    pub oid: Option<u64>,
    pub price: Option<u128>,
    pub size: u128,
    pub flags: u8,
    pub leverage_hdths: u128,
    /// The last block the request may execute in.
    pub last_block: u64,
}

impl ForwardedOrder {
    /// The request for `call`; `oid` is the API's ID of the order a cancel or
    /// change names.
    pub(crate) fn new(
        call: &PerplCall,
        rq: u64,
        market: u64,
        account: u64,
        oid: Option<u64>,
        leverage_hdths: u128,
        last_block: u64,
    ) -> Self {
        let open = |side: Side| match side {
            Side::Buy => order_type::OPEN_LONG,
            Side::Sell => order_type::OPEN_SHORT,
        };
        let (kind, price, size, flags) = match *call {
            PerplCall::Place { side, price, lot } => {
                (open(side), Some(price), lot, flags::POST_ONLY)
            }
            PerplCall::Ioc { side, price, lot } => (open(side), Some(price), lot, flags::IOC),
            // A cancel carries size 0: the API refuses one with the order's
            // size as SizeOutOfRange (measured on mainnet).
            PerplCall::Cancel { .. } => (order_type::CANCEL, None, 0, flags::GTC),
            PerplCall::Change { price, lot, .. } => {
                (order_type::CHANGE, Some(price), lot, flags::POST_ONLY)
            }
        };
        Self {
            rq,
            market,
            account,
            kind,
            oid,
            price,
            size,
            flags,
            leverage_hdths,
            last_block,
        }
    }

    pub(crate) fn frame(&self) -> Value {
        let mut frame = json!({
            "mt": 22,
            "rq": self.rq,
            "mkt": self.market,
            "acc": self.account,
            "t": self.kind,
            "s": self.size as u64,
            "fl": self.flags,
            "lv": self.leverage_hdths as u64,
            "lb": self.last_block,
        });
        if let Some(oid) = self.oid {
            frame["oid"] = json!(oid);
        }
        if let Some(price) = self.price {
            frame["p"] = json!(price as u64);
        }
        frame
    }
}

/// What the API reported, in the order it arrived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ForwardReport {
    /// One entry of an order update (`mt` 24) or open-orders snapshot
    /// (`mt` 23): the request `rq` last applied to the API's order `oid`
    /// (0 when the request created none), and its status and reason.
    Order {
        rq: u64,
        oid: u64,
        status: u8,
        reason: u16,
    },
    /// The account's forwarding permission and last forwarded request ID.
    Account {
        forwarding: bool,
        last_forwarded: u64,
    },
}

/// Sends requests to the API and collects its reports, off the caller's
/// thread.
pub(crate) trait OrderForwarder: Send {
    /// Queue `order` to be sent. An error means it was not sent.
    fn send(&mut self, order: ForwardedOrder) -> Result<()>;
    /// What the API reported since the last call.
    fn take_reports(&mut self) -> Vec<ForwardReport>;
    /// The newest block the API's heartbeats named.
    fn head_block(&self) -> u64;
    /// A condition that must stop the venue: the API cannot be reached.
    fn fault(&self) -> Option<ExecutionError>;
    /// Call `waker` whenever a report arrives.
    fn on_report(&mut self, waker: SendWaker);
}

/// How the venue takes a refusal before the chain.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Refusal {
    pub reason: RejectReason,
    /// Every later request would fail the same way: stop the venue.
    pub fatal: bool,
}

/// `OrderStatusReason` names, by value, from Perpl's API reference.
const REASON_NAMES: [&str; 56] = [
    "Unspecified",
    "AmountExceedsAvailableBalance",
    "AccountFrozen",
    "CancelExistingInvalidCloseOrders",
    "CantChangeCloseOrder",
    "ChangeExpiredOrderNeedsNewExpiry",
    "ClearingExpiredOrder",
    "ClearingFrozenAccountOrder",
    "ClearingInvalidCloseOrder",
    "ClearingSelfMatchingOrder",
    "CloseOrderExceedsPosition",
    "CloseOrderPositionMismatch",
    "ContractNotOperational",
    "CrossesBook",
    "ExceedsLastExecutionBlock",
    "ForwardingReverted",
    "ImmediateOrCancelExecuted",
    "ImmediateOrderUnderMinimum",
    "InsuficientFundsForRecycleFee",
    "InvalidAccountFrozenOrder",
    "InvalidExpiryBlock",
    "InvalidOrderId",
    "MakerOrderFilled",
    "MakerOrderSettlementFailed",
    "MaximumAccountOrders",
    "MaxMatchesReached",
    "NoOp",
    "OrderBookFull",
    "OrderCancelled",
    "OrderCancelledByAdmin",
    "OrderCancelledByLiquidator",
    "OrderChanged",
    "OrderDescIdTooLow",
    "OrderDoesNotExist",
    "OrderForwardingNotAllowed",
    "OrderPlaced",
    "OrderPostFailed",
    "OrderSettlementImpliesInsolvent",
    "OrderSizeExceedsAvailableSize",
    "PostOrderUnderMinimum",
    "PriceOutOfRange",
    "RecycleBalanceInsufficientSevere",
    "SizeOutOfRange",
    "TakerOrderFilled",
    "TakerOrderSettlementFailed",
    "UnableToCancelOrder",
    "UnmatchedLotRemainsInFillOrKill",
    "UnspecifiedCollateral",
    "UnspecifiedPrice",
    "UnspecifiedSize",
    "WrongAccountForOrder",
    "WrongChainForOrder",
    "WrongMarketForOrder",
    "PerpetualInsolvent",
    "Triggered",
    "InvalidAmount",
];

pub(crate) fn reason_name(reason: u16) -> &'static str {
    match reason {
        NOT_SENT_LOCALLY => "NotSent",
        RATE_LIMITED => "RateLimited",
        COMMAND_REFUSED_LAST_BLOCK => "LastExecutionBlockOutOfWindow",
        COMMAND_REFUSED => "CommandRefused",
        _ => REASON_NAMES
            .get(usize::from(reason))
            .copied()
            .unwrap_or("Unknown"),
    }
}

/// How a request the API failed before the chain is rejected. Checks the
/// API makes on the request alone are classified as local checks, so a
/// strategy repeating them stops quickly.
pub(crate) fn refusal(reason: u16) -> Refusal {
    let text = format!(
        "Perpl forwarding refused ({reason} {})",
        reason_name(reason)
    );
    let refuse = |reason| Refusal {
        reason,
        fatal: false,
    };
    let fatal = |reason| Refusal {
        reason,
        fatal: true,
    };
    match reason {
        13 => refuse(RejectReason::PostOnlyWouldCross(text)),
        17 | 39 => refuse(RejectReason::BelowMinimumValue(text)),
        40 | 48 => refuse(RejectReason::InvalidPrice(text)),
        38 | 42 | 49 => refuse(RejectReason::InvalidSize(text)),
        // A fill can free an order's ID and the exchange hand it to another
        // account's order in the same block, so a cancel or change still
        // naming it is refused as that account's: the order is gone.
        21 | 33 | 45 | 50 => refuse(RejectReason::OrderNotLive(text)),
        15 => refuse(RejectReason::Reverted(text)),
        14 | ORDER_DESC_ID_TOO_LOW | NOT_SENT_LOCALLY | COMMAND_REFUSED_LAST_BLOCK => {
            refuse(RejectReason::NotSent(text))
        }
        COMMAND_REFUSED => refuse(RejectReason::InvalidOrder(text)),
        RATE_LIMITED => refuse(RejectReason::RateLimited(text)),
        // Every later request fails the same way.
        2 | 12 | 34 | 51 => fatal(RejectReason::VenueError(text)),
        _ => refuse(RejectReason::VenueError(text)),
    }
}
