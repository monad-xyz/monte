//! Match trades to book changes in either arrival order. Kraken Futures
//! supplies a shared venue timestamp, so several reductions at one price
//! can be outstanding at once. Other feeds use a receive-time window.
//!
//! The book counts each trade once. Each simulated order also needs to
//! know how much of that trade reached its own place in the queue.

use super::{LevelFeed, LevelKey, QTY_EPSILON, Timestamp};
use std::{collections::BTreeMap, ops::Bound};

/// Trades received before their book changes, at one price.
#[derive(Clone, Debug, Default)]
pub(super) struct Traded {
    pub at: Timestamp,
    pub quantity: f64,
    by_venue_time: BTreeMap<Timestamp, f64>,
}

impl Traded {
    pub fn add(&mut self, timestamp: Timestamp, batch: Option<Timestamp>, quantity: f64) {
        self.at = timestamp;
        self.quantity += quantity;
        if let Some(at) = batch {
            *self.by_venue_time.entry(at).or_default() += quantity;
        }
    }

    /// Return whether any deduction survives the new absolute level. An older
    /// deletion cannot retire a print from a later lifetime of the price.
    pub fn reconcile(&mut self, at: Timestamp, before: f64, after: f64) -> bool {
        if let Some(size) = self.by_venue_time.get_mut(&at) {
            *size -= (before - after).max(0.0);
        }
        self.by_venue_time.retain(|time, size| {
            (*time > at || (*time == at && after > QTY_EPSILON)) && *size > QTY_EPSILON
        });
        self.quantity = self.by_venue_time.values().sum();
        !self.by_venue_time.is_empty()
    }
}

/// Book reductions received before their trades. The first order sequence
/// after a Kraken reduction bounds which orders the delayed trade can fill.
#[derive(Clone, Debug, Default)]
pub(super) struct ShownDrops {
    levels: BTreeMap<(LevelKey, Option<Timestamp>), ShownDrop>,
    earliest: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug)]
struct ShownDrop {
    at: Timestamp,
    quantity: f64,
    next_order_sequence: u64,
}

impl ShownDrops {
    pub fn record(
        &mut self,
        feed: LevelFeed,
        timestamp: Timestamp,
        next_order_sequence: u64,
        key: LevelKey,
        batch: Option<Timestamp>,
        decrease: f64,
    ) {
        if decrease <= QTY_EPSILON {
            return;
        }
        let new = ShownDrop {
            at: timestamp,
            quantity: 0.0,
            next_order_sequence,
        };
        let drop = self.levels.entry((key, batch)).or_insert(new);
        let merge = if batch.is_some() {
            feed.book_lead_ns
        } else {
            feed.drop_merge_ns
        };
        if timestamp.saturating_sub(drop.at) > merge {
            *drop = new;
        }
        drop.at = timestamp;
        drop.quantity += decrease;
        self.earliest = Some(self.earliest.map_or(timestamp, |at| at.min(timestamp)));
    }

    pub fn take(
        &mut self,
        feed: LevelFeed,
        timestamp: Timestamp,
        key: LevelKey,
        batch: Option<Timestamp>,
        quantity: f64,
    ) -> (f64, Option<u64>) {
        let key = (key, batch);
        let Some(drop) = self.levels.get_mut(&key) else {
            return (0.0, None);
        };
        if timestamp.saturating_sub(drop.at) > feed.book_lead_ns {
            self.levels.remove(&key);
            return (0.0, None);
        }
        let shown = quantity.min(drop.quantity);
        let cutoff =
            (feed.is_kraken_futures && shown > QTY_EPSILON).then_some(drop.next_order_sequence);
        drop.quantity -= shown;
        if drop.quantity <= QTY_EPSILON {
            self.levels.remove(&key);
        }
        (shown, cutoff)
    }

    pub fn expire(&mut self, timestamp: Timestamp, lead: Timestamp) {
        if self
            .earliest
            .is_some_and(|at| timestamp.saturating_sub(at) > lead)
        {
            self.levels
                .retain(|_, drop| timestamp.saturating_sub(drop.at) <= lead);
            self.earliest = self.levels.values().map(|drop| drop.at).min();
        }
    }

    pub fn debug_check_bounds(&self) {
        debug_assert!(
            self.levels
                .values()
                .all(|drop| self.earliest.is_some_and(|at| at <= drop.at))
        );
    }
}

/// The same reductions from one order's perspective. Initially treated as
/// cancellations, they become trades when a matching print arrives.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct QueueDrops {
    recent: Reduction,
    by_venue_time: BTreeMap<Timestamp, Reduction>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Reduction {
    at: Timestamp,
    canceled: f64,
    ahead: f64,
    remaining_ahead: Option<f64>,
}

impl QueueDrops {
    pub(super) fn record(
        &mut self,
        feed: LevelFeed,
        timestamp: Timestamp,
        batch: Option<Timestamp>,
        canceled: f64,
        ahead: f64,
        next_ahead: f64,
    ) {
        let drop = if let Some(at) = batch {
            self.by_venue_time
                .retain(|_, d| timestamp.saturating_sub(d.at) <= feed.book_lead_ns);
            self.by_venue_time.entry(at).or_default()
        } else {
            if timestamp.saturating_sub(self.recent.at) > feed.drop_merge_ns {
                self.recent = Reduction::default();
            }
            &mut self.recent
        };
        if feed.is_kraken_futures && drop.canceled <= QTY_EPSILON {
            drop.remaining_ahead = Some(ahead);
        }
        drop.at = timestamp;
        drop.canceled += canceled;
        drop.ahead += ahead - next_ahead;
    }

    /// A through-trade clears the queue at its venue time. Later reductions
    /// still explain prints, but none of the quantity was ahead of us.
    pub(super) fn clear_through(&mut self, at: Timestamp) {
        self.by_venue_time.retain(|time, drop| {
            drop.remaining_ahead = Some(0.0);
            drop.ahead = 0.0;
            *time > at
        });
    }

    pub(super) fn on_trade(
        &mut self,
        ahead: &mut f64,
        quantity: f64,
        timestamp: Timestamp,
        book_lead_ns: Timestamp,
        batch: Option<Timestamp>,
    ) -> f64 {
        if quantity == 0.0 {
            return 0.0;
        }
        let drop = if let Some(at) = batch {
            let Some(drop) = self.by_venue_time.get_mut(&at) else {
                return 0.0;
            };
            drop
        } else {
            &mut self.recent
        };
        if drop.canceled <= QTY_EPSILON || timestamp.saturating_sub(drop.at) > book_lead_ns {
            return 0.0;
        }
        let traded = quantity.min(drop.canceled);
        let restored = drop.ahead * traded / drop.canceled;
        drop.canceled -= traded;
        drop.ahead -= restored;
        let Some(depth) = &mut drop.remaining_ahead else {
            let before = *ahead + restored;
            *ahead = (before - traded).max(0.0);
            return (traded - before).max(0.0);
        };
        // Replace the provisional cancellation with consumption from the
        // front. Carry the difference through later reductions in venue order.
        let reached = (traded - *depth).max(0.0);
        let mut correction = (traded.min(*depth) - restored).max(0.0);
        *depth = (*depth - traded).max(0.0);
        if let Some(at) = batch {
            for (_, later) in self
                .by_venue_time
                .range_mut((Bound::Excluded(at), Bound::Unbounded))
            {
                let Some(depth) = &mut later.remaining_ahead else {
                    continue;
                };
                let before = *depth - later.ahead;
                *depth = (*depth - correction).max(0.0);
                later.ahead = later.ahead.min(*depth);
                correction = (before - (*depth - later.ahead)).max(0.0);
            }
        }
        *ahead = (*ahead - correction).max(0.0);
        reached
    }
}
