//! Order entry. Stopped by default: nothing here broadcasts a transaction
//! unless a deployment explicitly enables it.
//!
//! Orders are Sui transactions built natively: the venue's Move calls,
//! assembled without the venue's HTTP API, so an order costs no network
//! round trip before it is signed. See `docs/venues/order-entry/aftermath-perps.md`
//! for why, and for what was proven by transaction simulation on mainnet.
//!
//! - [`contracts`]: the objects an order names, read and checked at startup.
//! - [`calls`]: the Move calls, as commands of one programmable transaction.
//! - [`units`]: prices and sizes on the market's tick and lot.
//! - [`ids`]: venue order IDs and the venue's client order IDs.
//! - [`events`]: the acks, decoded.
//! - [`aborts`]: the venue's refusals as reject reasons.
//! - [`adapter`]: monte's order requests in, order events out.
//!
//! This module only builds transactions and reads their outcomes. Signing,
//! gas, transaction simulation, and the gated submit are `crate::sui::exec`'s.

pub mod aborts;
pub mod adapter;
pub mod calls;
pub mod contracts;
pub mod events;
mod fills;
pub mod ids;
pub mod units;
pub mod worker;

#[cfg(test)]
mod live_proof;
