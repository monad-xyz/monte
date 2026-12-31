//! One Aftermath Perpetuals market's book, kept order-by-order from events.
//!
//! Orders are keyed by order ID, which is unique within a market and encodes
//! the order's side, price, and time priority (`events::order_side`). Three
//! events move the book: `PostedOrder` rests an order, `CanceledOrder` removes
//! one, and each `FilledMakerOrder` leaves an order at its stated remaining
//! size, printing a trade for whatever size traded. `FilledTakerOrder` repeats the fills as taker totals and moves
//! nothing.
//!
//! An event that names an order the book does not hold means the book started
//! after that order was posted, or an earlier event was missed. The mutation
//! is skipped (a fill still prints its trade), as the other order-keyed
//! venues do, and the event is reported as an [`Anomaly`] for the caller to
//! count or stop on.

use std::collections::{BTreeMap, HashMap};

use monte_core::Side;
use monte_feed::{BlockchainAttrs, BookUpdate, OrderBookUpdate, TradeUpdate};

use super::events::{
    CanceledOrder, FilledMakerOrder, IFixed, PostedOrder, order_counter, order_price_raw,
    order_side, raw_to_f64,
};

/// Where an event sits on chain, and the time its checkpoint carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventContext {
    /// The checkpoint's timestamp, the only clock a Sui event has.
    pub timestamp_ns: u64,
    pub checkpoint: u64,
    /// The transaction's position within the checkpoint.
    pub transaction_index: u64,
    /// The event's position within the checkpoint, across all transactions,
    /// as `BlockchainAttrs::log_index` counts a log within its block.
    pub event_index: u64,
    pub transaction_digest: String,
}

impl EventContext {
    fn attrs(&self) -> BlockchainAttrs {
        BlockchainAttrs::new(self.checkpoint, self.transaction_index, self.event_index)
            .with_transaction_hash(self.transaction_digest.clone())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestingOrder {
    pub order_id: u128,
    pub account_id: u64,
    pub side: Side,
    pub price_raw: u64,
    pub size_raw: u64,
}

/// What one event did to one order and to its price level, in raw units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderChange {
    pub order_id: u128,
    pub account_id: u64,
    pub side: Side,
    pub price_raw: u64,
    pub level_before: u128,
    pub level_after: u128,
    /// The order's size after the event; zero when it left the book.
    pub order_after: u64,
}

impl OrderChange {
    /// The change as the feed applies it. The queue sequence is the order
    /// ID's counter, which is the book's own time priority within a price.
    pub fn to_feed(&self, ctx: &EventContext) -> OrderBookUpdate {
        let mut update = OrderBookUpdate::new(
            BookUpdate::new(
                ctx.timestamp_ns,
                self.side,
                raw_to_f64(self.price_raw),
                level_to_f64(self.level_before),
                level_to_f64(self.level_after),
            ),
            self.order_id.to_string(),
            raw_to_f64(self.order_after),
        )
        .with_blockchain_attrs(ctx.attrs());
        update.queue_sequence = Some(order_counter(self.order_id));
        update
    }
}

/// One maker fill as a public trade print.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trade {
    pub order_id: u128,
    pub maker_account_id: u64,
    pub taker_account_id: u64,
    pub taker_side: Side,
    pub price_raw: u64,
    pub size_raw: u64,
    /// The maker's fee for this fill; negative is a rebate.
    pub maker_fees: IFixed,
}

impl Trade {
    pub fn to_feed(&self, ctx: &EventContext) -> TradeUpdate {
        TradeUpdate::new(
            ctx.timestamp_ns,
            self.taker_side,
            raw_to_f64(self.price_raw),
            raw_to_f64(self.size_raw),
        )
    }
}

/// An event the book could not reconcile with what it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Anomaly {
    /// A `PostedOrder` for an ID already resting; the new order replaced it.
    PostedTwice { order_id: u128 },
    /// A cancel or fill of an order the book does not hold.
    UnknownOrder { order_id: u128 },
    /// The event accounts for a different size than was resting. The event's
    /// own remaining size was applied.
    SizeMismatch {
        order_id: u128,
        resting: u64,
        accounted: u64,
    },
}

/// The result of applying one event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub change: Option<OrderChange>,
    pub trade: Option<Trade>,
    pub anomaly: Option<Anomaly>,
}

fn opposite(side: Side) -> Side {
    match side {
        Side::Buy => Side::Sell,
        Side::Sell => Side::Buy,
    }
}

fn level_to_f64(raw: u128) -> f64 {
    raw as f64 / 1e9
}

#[derive(Clone, Debug, Default)]
pub struct PerpsBook {
    orders: HashMap<u128, RestingOrder>,
    /// Raw resting size per raw price.
    bids: BTreeMap<u64, u128>,
    asks: BTreeMap<u64, u128>,
}

impl PerpsBook {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn order_count(&self) -> usize {
        self.orders.len()
    }

    pub fn order(&self, order_id: u128) -> Option<&RestingOrder> {
        self.orders.get(&order_id)
    }

    /// Resting orders in priority order: by side, then best price first, then
    /// earliest first. An order ID sorts that way by construction.
    pub fn orders(&self) -> Vec<&RestingOrder> {
        let mut orders: Vec<_> = self.orders.values().collect();
        orders.sort_unstable_by_key(|order| order.order_id);
        orders
    }

    fn side_levels(&self, side: Side) -> &BTreeMap<u64, u128> {
        match side {
            Side::Buy => &self.bids,
            Side::Sell => &self.asks,
        }
    }

    pub fn level(&self, side: Side, price_raw: u64) -> u128 {
        self.side_levels(side).get(&price_raw).copied().unwrap_or(0)
    }

    /// Raw `(price, size)` levels on one side, best first.
    pub fn levels(&self, side: Side) -> Box<dyn Iterator<Item = (u64, u128)> + '_> {
        let levels = self.side_levels(side).iter().map(|(p, s)| (*p, *s));
        match side {
            Side::Buy => Box::new(levels.rev()),
            Side::Sell => Box::new(levels),
        }
    }

    pub fn best(&self, side: Side) -> Option<(u64, u128)> {
        self.levels(side).next()
    }

    fn adjust_level(&mut self, side: Side, price_raw: u64, removed: u64, added: u64) {
        let levels = match side {
            Side::Buy => &mut self.bids,
            Side::Sell => &mut self.asks,
        };
        let level = levels.entry(price_raw).or_default();
        *level = level.saturating_sub(u128::from(removed)) + u128::from(added);
        if *level == 0 {
            levels.remove(&price_raw);
        }
    }

    /// Rests an order without an event, as a snapshot seeds the book.
    ///
    /// Seeding an ID the book already holds replaces that order, so a
    /// snapshot read that repeats a page of orders cannot count a level's
    /// size twice. A zero size rests nothing.
    pub fn seed(&mut self, order_id: u128, account_id: u64, size_raw: u64) {
        if let Some(previous) = self.orders.get(&order_id).cloned() {
            self.resize(previous, 0);
        }
        if size_raw > 0 {
            self.insert(order_id, account_id, size_raw);
        }
    }

    fn insert(&mut self, order_id: u128, account_id: u64, size_raw: u64) {
        let order = RestingOrder {
            order_id,
            account_id,
            side: order_side(order_id),
            price_raw: order_price_raw(order_id),
            size_raw,
        };
        self.adjust_level(order.side, order.price_raw, 0, size_raw);
        self.orders.insert(order_id, order);
    }

    /// Replaces a held order's size, returning the change. `size_after` of
    /// zero removes the order.
    fn resize(&mut self, order: RestingOrder, size_after: u64) -> OrderChange {
        let level_before = self.level(order.side, order.price_raw);
        self.adjust_level(order.side, order.price_raw, order.size_raw, size_after);
        if size_after == 0 {
            self.orders.remove(&order.order_id);
        } else if let Some(held) = self.orders.get_mut(&order.order_id) {
            held.size_raw = size_after;
        }
        OrderChange {
            order_id: order.order_id,
            account_id: order.account_id,
            side: order.side,
            price_raw: order.price_raw,
            level_before,
            level_after: self.level(order.side, order.price_raw),
            order_after: size_after,
        }
    }

    pub fn apply_posted(&mut self, event: &PostedOrder) -> Applied {
        // Nothing rests, so there is no order to hold or level to change.
        if event.order_size == 0 {
            return Applied::default();
        }
        let anomaly = self.orders.get(&event.order_id).cloned().map(|previous| {
            self.resize(previous, 0);
            Anomaly::PostedTwice {
                order_id: event.order_id,
            }
        });
        let side = order_side(event.order_id);
        let price_raw = order_price_raw(event.order_id);
        let level_before = self.level(side, price_raw);
        self.insert(event.order_id, event.account_id, event.order_size);
        Applied {
            change: Some(OrderChange {
                order_id: event.order_id,
                account_id: event.account_id,
                side,
                price_raw,
                level_before,
                level_after: self.level(side, price_raw),
                order_after: event.order_size,
            }),
            trade: None,
            anomaly,
        }
    }

    pub fn apply_canceled(&mut self, event: &CanceledOrder) -> Applied {
        let Some(order) = self.orders.get(&event.order_id).cloned() else {
            return Applied {
                anomaly: Some(Anomaly::UnknownOrder {
                    order_id: event.order_id,
                }),
                ..Applied::default()
            };
        };
        let anomaly = (order.size_raw != event.size).then_some(Anomaly::SizeMismatch {
            order_id: event.order_id,
            resting: order.size_raw,
            accounted: event.size,
        });
        Applied {
            change: Some(self.resize(order, 0)),
            trade: None,
            anomaly,
        }
    }

    /// Applies one fill of a resting order. A trade prints whether or not
    /// the book holds the order, but only for size that traded: a match also
    /// reports the orders it removed without trading (`filled_size` zero,
    /// `canceled_size` positive), and those change the book alone.
    pub fn apply_fill(&mut self, event: &FilledMakerOrder) -> Applied {
        let maker_side = order_side(event.order_id);
        let trade = (event.filled_size > 0).then(|| Trade {
            order_id: event.order_id,
            maker_account_id: event.maker_account_id,
            taker_account_id: event.taker_account_id,
            taker_side: opposite(maker_side),
            price_raw: order_price_raw(event.order_id),
            size_raw: event.filled_size,
            maker_fees: event.maker_fees,
        });
        let Some(order) = self.orders.get(&event.order_id).cloned() else {
            return Applied {
                change: None,
                trade,
                anomaly: Some(Anomaly::UnknownOrder {
                    order_id: event.order_id,
                }),
            };
        };
        let accounted = event
            .filled_size
            .saturating_add(event.remaining_size)
            .saturating_add(event.canceled_size);
        let anomaly = (order.size_raw != accounted).then_some(Anomaly::SizeMismatch {
            order_id: event.order_id,
            resting: order.size_raw,
            accounted,
        });
        Applied {
            change: Some(self.resize(order, event.remaining_size)),
            trade,
            anomaly,
        }
    }
}
