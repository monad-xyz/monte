//! Aftermath Perpetuals order events, decoded from their BCS contents.
//!
//! The layouts are the `events` module's structs as published on Sui mainnet.
//! Move event types keep the package that first defined them, so
//! [`EVENTS_MODULE`] names that original package whichever upgrade a
//! transaction called.
//!
//! Every decoder consumes its whole payload and fails on leftover bytes, so a
//! layout change in a package upgrade stops the recorder instead of
//! misreading fields.

use std::fmt;

pub use monte_venues::aftermath_perps::definition::{RAW_DECIMALS, raw_to_f64};
pub use monte_venues::aftermath_perps::order_entry::ids::{
    order_counter, order_price as order_price_raw, order_side,
};

/// The module whose events drive a market's book, with the package that
/// defines their types.
pub const EVENTS_MODULE: &str =
    "0x3ec740df8428aa9c93aaef7f8cc1542ac3194fd014826b51bfe245346d64efc7::events";

/// A market's clearing house object ID (`ch_id`), which names the market.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MarketId(pub [u8; 32]);

impl MarketId {
    /// Parses a `0x`-prefixed, 64-digit object ID.
    pub fn from_hex(text: &str) -> Option<Self> {
        let digits = text.strip_prefix("0x")?;
        let mut bytes = [0u8; 32];
        hex::decode_to_slice(digits, &mut bytes).ok()?;
        Some(Self(bytes))
    }
}

impl fmt::Display for MarketId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x{}", hex::encode(self.0))
    }
}

impl fmt::Debug for MarketId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MarketId({self})")
    }
}

/// A signed 18-decimal fixed-point number, carried on chain as a `u256` in
/// two's complement. Fees, PnL, and mark prices use it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct IFixed(pub [u8; 32]);

impl IFixed {
    pub fn is_negative(&self) -> bool {
        self.0[31] & 0x80 != 0
    }

    /// The value as a float. Exact to an `f64`'s 53 bits, which covers every
    /// price and per-fill amount; the raw bytes stay available for more.
    pub fn to_f64(&self) -> f64 {
        monte_venues::aftermath_perps::order_entry::events::ifixed_to_f64(&self.0)
    }
}

impl fmt::Debug for IFixed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IFixed({})", self.to_f64())
    }
}

/// An order's remaining size now rests on the book.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostedOrder {
    pub market: MarketId,
    pub account_id: u64,
    pub order_id: u128,
    pub client_order_id: Option<u64>,
    /// The size posted: what was left of the order after any immediate fills.
    pub order_size: u64,
    pub reduce_only: bool,
    pub expiration_timestamp_ms: Option<u64>,
    pub integrator_id: Option<u32>,
    pub integrator_fee_rate: u32,
    pub mark_price: IFixed,
    /// The book price after the event, raw; `None` when a side is empty.
    pub book_price: Option<u64>,
}

/// A resting order left the book without trading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanceledOrder {
    pub market: MarketId,
    pub account_id: u64,
    /// The size that was still resting.
    pub size: u64,
    pub order_id: u128,
    pub client_order_id: Option<u64>,
    /// The contract's reason code, kept as emitted.
    pub cancelation_reason: u8,
    pub book_price: Option<u64>,
}

/// One resting order a taker matched against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilledMakerOrder {
    pub market: MarketId,
    pub maker_account_id: u64,
    pub taker_account_id: u64,
    pub order_id: u128,
    pub client_order_id: Option<u64>,
    pub filled_size: u64,
    /// What still rests after the fill; zero when the order left the book.
    pub remaining_size: u64,
    /// Size the match removed without trading it.
    pub canceled_size: u64,
    pub cancelation_reason: Option<u8>,
    pub pnl: IFixed,
    /// Negative is a rebate.
    pub maker_fees: IFixed,
    pub mark_price: IFixed,
    pub integrator_id: Option<u32>,
    pub integrator_fee_paid_usd: IFixed,
}

/// Every resting order one taker action matched, in match order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilledMakerOrders {
    pub fills: Vec<FilledMakerOrder>,
    pub book_price: Option<u64>,
}

/// The taker's side of a match: totals over the makers it filled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilledTakerOrder {
    pub market: MarketId,
    pub taker_account_id: u64,
    pub taker_pnl: IFixed,
    pub taker_fees: IFixed,
    pub integrator_id: Option<u32>,
    pub integrator_fee_paid_usd: IFixed,
    /// Base the taker sold into bids.
    pub base_asset_delta_ask: IFixed,
    pub quote_asset_delta_ask: IFixed,
    /// Base the taker bought from asks.
    pub base_asset_delta_bid: IFixed,
    pub quote_asset_delta_bid: IFixed,
    pub mark_price: IFixed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PerpsEvent {
    PostedOrder(PostedOrder),
    CanceledOrder(CanceledOrder),
    FilledMakerOrders(FilledMakerOrders),
    FilledTakerOrder(FilledTakerOrder),
}

/// Error returned when an Aftermath Perps Move event fails BCS decoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventDecodeError(pub String);

impl fmt::Display for EventDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EventDecodeError {}

/// Decodes one Move event, given its full type and BCS contents.
///
/// `Ok(None)` is an event that does not change a book or print a trade:
/// another package's, or one of this module's account, funding, and
/// collateral events.
pub fn decode_event(
    event_type: &str,
    contents: &[u8],
) -> Result<Option<PerpsEvent>, EventDecodeError> {
    use monte_venues::aftermath_perps::order_entry::events as wire;
    let Some(name) = event_type
        .strip_prefix(EVENTS_MODULE)
        .and_then(|rest| rest.strip_prefix("::"))
    else {
        return Ok(None);
    };
    let event = match name {
        "PostedOrder" => {
            let e: wire::PostedOrder = wire::decode(contents).map_err(EventDecodeError)?;
            PerpsEvent::PostedOrder(PostedOrder {
                market: MarketId(e.ch_id),
                account_id: e.account_id,
                order_id: e.order_id,
                client_order_id: e.client_order_id,
                order_size: e.order_size,
                reduce_only: e.reduce_only,
                expiration_timestamp_ms: e.expiration_timestamp_ms,
                integrator_id: e.integrator_id,
                integrator_fee_rate: e.integrator_fee_rate,
                mark_price: IFixed(e.mark_price),
                book_price: e.book_price,
            })
        }
        "CanceledOrder" => {
            let e: wire::CanceledOrder = wire::decode(contents).map_err(EventDecodeError)?;
            PerpsEvent::CanceledOrder(CanceledOrder {
                market: MarketId(e.ch_id),
                account_id: e.account_id,
                size: e.size,
                order_id: e.order_id,
                client_order_id: e.client_order_id,
                cancelation_reason: e.cancelation_reason,
                book_price: e.book_price,
            })
        }
        "FilledMakerOrders" => {
            let e: wire::FilledMakerOrders = wire::decode(contents).map_err(EventDecodeError)?;
            PerpsEvent::FilledMakerOrders(FilledMakerOrders {
                fills: e
                    .fills
                    .into_iter()
                    .map(|f| FilledMakerOrder {
                        market: MarketId(f.ch_id),
                        maker_account_id: f.maker_account_id,
                        taker_account_id: f.taker_account_id,
                        order_id: f.order_id,
                        client_order_id: f.client_order_id,
                        filled_size: f.filled_size,
                        remaining_size: f.remaining_size,
                        canceled_size: f.canceled_size,
                        cancelation_reason: f.cancelation_reason,
                        pnl: IFixed(f.pnl),
                        maker_fees: IFixed(f.maker_fees),
                        mark_price: IFixed(f.mark_price),
                        integrator_id: f.integrator_id,
                        integrator_fee_paid_usd: IFixed(f.integrator_fee_paid_usd),
                    })
                    .collect(),
                book_price: e.book_price,
            })
        }
        "FilledTakerOrder" => {
            let e: wire::FilledTakerOrder = wire::decode(contents).map_err(EventDecodeError)?;
            PerpsEvent::FilledTakerOrder(FilledTakerOrder {
                market: MarketId(e.ch_id),
                taker_account_id: e.taker_account_id,
                taker_pnl: IFixed(e.taker_pnl),
                taker_fees: IFixed(e.taker_fees),
                integrator_id: e.integrator_id,
                integrator_fee_paid_usd: IFixed(e.integrator_fee_paid_usd),
                base_asset_delta_ask: IFixed(e.base_asset_delta_ask),
                quote_asset_delta_ask: IFixed(e.quote_asset_delta_ask),
                base_asset_delta_bid: IFixed(e.base_asset_delta_bid),
                quote_asset_delta_bid: IFixed(e.quote_asset_delta_bid),
                mark_price: IFixed(e.mark_price),
            })
        }
        _ => return Ok(None),
    };
    Ok(Some(event))
}
