//! Book changes and trades as the engine's `MarketDataUpdate`s.
//!
//! [`PerpsBook`] applies one event and says what it did as an [`Applied`], in
//! raw units. The functions here turn that into the update a recorder
//! publishes and replay rebuilds, one function per event that moves the book:
//!
//! | Event | Function | Update |
//! | --- | --- | --- |
//! | `PostedOrder` | [`posted_order`] | an order add |
//! | `CanceledOrder` | [`canceled_order`] | an order cancel |
//! | one `FilledMakerOrder` | [`maker_fill`] | a fill carrying its book change and its trade, or a removal when nothing traded |
//!
//! An event the book could not apply yields no book change: a cancel of an
//! order the book never saw is nothing, and a fill of one is a public trade
//! alone, as the other order-keyed venues publish it, but one that keeps its
//! place on chain and its fill index.
//!
//! A `FilledMakerOrders` Move event lists every resting order one taker
//! action matched, so its fills share one checkpoint, transaction, and event
//! index. [`maker_fill`] takes each fill's position in that list and puts it
//! on the update, which is what tells two of them apart.

use monte_core::{InstrumentId, Side, Timestamp};
use monte_engine::{
    AftermathPerpsMakerOrderRemovedUpdate, AftermathPerpsSourceEventType,
    AftermathPerpsTradeOrderUpdate, AftermathPerpsUnheldOrderFillUpdate, BookSnapshot,
    MarketDataUpdate,
};
use monte_feed::{BlockchainAttrs, BookOrder, FeedBookLevel};

use super::book::{Applied, EventContext, OrderChange, PerpsBook, RestingOrder, Trade};
use super::events::{order_counter, raw_to_f64};

/// Raw price times raw size, each with 9 decimals, per quote unit.
const NOTIONAL_SCALE: f64 = 1e18;

/// The update for a `PostedOrder` the book applied: the order now rests.
///
/// `None` for a post of no size, which rests nothing.
pub fn posted_order(
    instrument: &InstrumentId,
    ctx: &EventContext,
    applied: &Applied,
) -> Option<MarketDataUpdate> {
    let change = applied.change.as_ref().filter(|c| c.order_after > 0)?;
    Some(MarketDataUpdate::aftermath_perps_order_update(
        instrument.clone(),
        AftermathPerpsSourceEventType::OrderPosted,
        change.to_feed(ctx),
    ))
}

/// The update for a `CanceledOrder` the book applied: the order left without
/// trading.
///
/// `None` for a cancel of an order the book does not hold, which changes
/// nothing.
pub fn canceled_order(
    instrument: &InstrumentId,
    ctx: &EventContext,
    applied: &Applied,
) -> Option<MarketDataUpdate> {
    let change = applied.change.as_ref()?;
    Some(MarketDataUpdate::aftermath_perps_order_update(
        instrument.clone(),
        AftermathPerpsSourceEventType::OrderCanceled,
        change.to_feed(ctx),
    ))
}

/// The update for one `FilledMakerOrder` the book applied. `fill_index` is
/// the fill's position within its `FilledMakerOrders` event, from zero.
///
/// - A fill of an order the book holds carries the order's book change and
///   the trade print together.
/// - A fill that traded nothing but took the order off the book (the match
///   found it expired, or posted by the taker's own account) is a removal and
///   prints no trade: a trade of no size is not a trade.
/// - A fill of an order the book does not hold is a public trade that
///   changes no book. It carries the event's `BlockchainAttrs` and
///   `fill_index`, so two such trades of one event stay distinct and
///   ordered even at the same price and size.
/// - A fill that neither traded nor changed the book is nothing.
pub fn maker_fill(
    instrument: &InstrumentId,
    ctx: &EventContext,
    fill_index: u32,
    applied: &Applied,
) -> Option<MarketDataUpdate> {
    let trade = applied.trade.as_ref().filter(|trade| trade.size_raw > 0);
    match (&applied.change, trade) {
        (Some(change), Some(trade)) => Some(MarketDataUpdate::aftermath_perps_maker_order_filled(
            instrument.clone(),
            trade_order(ctx, fill_index, change, trade),
        )),
        (Some(change), None) => Some(MarketDataUpdate::aftermath_perps_maker_order_removed(
            instrument.clone(),
            removal(ctx, fill_index, change),
        )),
        (None, Some(trade)) => Some(MarketDataUpdate::aftermath_perps_unheld_order_filled(
            instrument.clone(),
            unheld_order_fill(ctx, fill_index, trade),
        )),
        (None, None) => None,
    }
}

fn trade_order(
    ctx: &EventContext,
    fill_index: u32,
    change: &OrderChange,
    trade: &Trade,
) -> AftermathPerpsTradeOrderUpdate {
    let notional_raw = u128::from(trade.price_raw) * u128::from(trade.size_raw);
    AftermathPerpsTradeOrderUpdate {
        order_book_update: change.to_feed(ctx),
        trade_update: trade.to_feed(ctx),
        fill_index,
        order_id: change.order_id,
        maker_account_id: trade.maker_account_id,
        taker_account_id: trade.taker_account_id,
        maker_side: change.side,
        taker_side: trade.taker_side,
        price_raw: trade.price_raw,
        price: raw_to_f64(trade.price_raw),
        filled_size_raw: trade.size_raw,
        filled_size: raw_to_f64(trade.size_raw),
        remaining_size_raw: change.order_after,
        remaining_size: raw_to_f64(change.order_after),
        notional: notional_raw as f64 / NOTIONAL_SCALE,
        maker_fee_quote: trade.maker_fees.to_f64(),
    }
}

fn unheld_order_fill(
    ctx: &EventContext,
    fill_index: u32,
    trade: &Trade,
) -> AftermathPerpsUnheldOrderFillUpdate {
    let notional_raw = u128::from(trade.price_raw) * u128::from(trade.size_raw);
    AftermathPerpsUnheldOrderFillUpdate {
        trade_update: trade.to_feed(ctx),
        blockchain_attrs: BlockchainAttrs::new(
            ctx.checkpoint,
            ctx.transaction_index,
            ctx.event_index,
        )
        .with_transaction_hash(ctx.transaction_digest.clone()),
        fill_index,
        order_id: trade.order_id,
        maker_account_id: trade.maker_account_id,
        taker_account_id: trade.taker_account_id,
        taker_side: trade.taker_side,
        price_raw: trade.price_raw,
        price: raw_to_f64(trade.price_raw),
        filled_size_raw: trade.size_raw,
        filled_size: raw_to_f64(trade.size_raw),
        notional: notional_raw as f64 / NOTIONAL_SCALE,
        maker_fee_quote: trade.maker_fees.to_f64(),
    }
}

fn removal(
    ctx: &EventContext,
    fill_index: u32,
    change: &OrderChange,
) -> AftermathPerpsMakerOrderRemovedUpdate {
    // The level lost exactly what the order did, and an order's size is a
    // `u64`.
    let removed_size_raw =
        u64::try_from(change.level_before.saturating_sub(change.level_after)).unwrap_or(u64::MAX);
    AftermathPerpsMakerOrderRemovedUpdate {
        order_book_update: change.to_feed(ctx),
        fill_index,
        order_id: change.order_id,
        maker_account_id: change.account_id,
        maker_side: change.side,
        price_raw: change.price_raw,
        price: raw_to_f64(change.price_raw),
        removed_size_raw,
        removed_size: raw_to_f64(removed_size_raw),
        remaining_size_raw: change.order_after,
        remaining_size: raw_to_f64(change.order_after),
    }
}

/// The book as it stands at `timestamp_ns`: every level best first, and each
/// level's orders in the venue's own priority, earliest first. An order's
/// queue sequence is its order ID's counter, as [`OrderChange::to_feed`]
/// gives it, so an order sorts the same from a snapshot as from its post.
pub fn book_snapshot(
    instrument: &InstrumentId,
    timestamp_ns: Timestamp,
    book: &PerpsBook,
) -> BookSnapshot {
    let mut bids = Vec::new();
    let mut asks = Vec::new();
    let mut level: Option<(Side, u64, Vec<BookOrder>)> = None;
    let mut close = |level: Option<(Side, u64, Vec<BookOrder>)>| {
        if let Some((side, price_raw, orders)) = level {
            let levels = match side {
                Side::Buy => &mut bids,
                Side::Sell => &mut asks,
            };
            levels.push(FeedBookLevel::new(raw_to_f64(price_raw), orders));
        }
    };
    // Orders come by side, then best price first, then earliest first, so a
    // level's orders are consecutive and already in queue order. An order of
    // no size rests nothing, and no update ever told a feed of it.
    for order in book.orders().into_iter().filter(|o| o.size_raw > 0) {
        let same_level = level.as_ref().is_some_and(|(side, price_raw, _)| {
            (*side, *price_raw) == (order.side, order.price_raw)
        });
        if !same_level {
            close(level.replace((order.side, order.price_raw, Vec::new())));
        }
        if let Some((_, _, orders)) = &mut level {
            orders.push(book_order(order));
        }
    }
    close(level);
    BookSnapshot::new(timestamp_ns, instrument.clone(), bids, asks)
}

fn book_order(order: &RestingOrder) -> BookOrder {
    BookOrder {
        order_id: Some(order.order_id.to_string().into()),
        quantity: raw_to_f64(order.size_raw),
        queue_sequence: Some(order_counter(order.order_id)),
    }
}

/// [`book_snapshot`] as the recorder's book snapshot update.
pub fn order_book_snapshot(
    instrument: &InstrumentId,
    timestamp_ns: Timestamp,
    book: &PerpsBook,
) -> MarketDataUpdate {
    MarketDataUpdate::aftermath_perps_order_book_snapshot(book_snapshot(
        instrument,
        timestamp_ns,
        book,
    ))
}

#[cfg(test)]
#[path = "normalize_tests.rs"]
mod tests;
