//! Shared Binance order-book normalizer for live publishing and historical replay.
//!
//! Binance delivers full depth on `@depth@100ms` (or `@depth20@100ms`) and
//! real-time top-of-book updates on `@bookTicker`. Both streams share the same
//! monotonic order-book `updateId` (`u`) sequence on Spot and USD-M Futures
//! (Spot `@bookTicker` carries no venue timestamp at all).
//!
//! [`BinanceBookState`] maintains the raw multi-level book strictly from
//! `Snapshot` and `L2Update` events, overlays fresher `Bbo` updates (`bbo.u >
//! max(depth_u, last_bbo_u)`) as compact level deltas, preserves a fresher BBO
//! when an older depth frame arrives, and reconciles every BBO-touched price
//! back to the raw book once depth catches up (`depth.u >= last_bbo_u`).

use crate::level_events::{Level, LevelChange};
use crate::live_publish::{LiveBookLevel, LiveMarketDataUpdate, LiveSide};
use crate::local_book::LocalBook;
use monte_core::{InstrumentId, Side, Timestamp};
use monte_engine::{BookSnapshot, MarketDataUpdate};
use monte_feed::{BookUpdate, FeedBookLevel, MultiLevelBookUpdate};

#[derive(Clone, Copy, Debug, PartialEq)]
struct SavedBbo {
    update_id: i64,
    bid_price: f64,
    bid_size: f64,
    ask_price: f64,
    ask_size: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct OverlaidPrice {
    side: Side,
    price: f64,
    consumer_size: f64,
}

/// One Binance market's book state shared between live publishing and replay.
#[derive(Default)]
pub(crate) struct BinanceBookState {
    /// Raw book maintained strictly from canonical `Snapshot` and `L2Update` events.
    raw_book: LocalBook,
    /// Whether `raw_book` has been seeded by a non-empty `Snapshot`.
    seeded: bool,
    /// Latest `source_sequence` (`u`) applied from canonical `Snapshot` or `L2Update`.
    last_depth_update_id: Option<i64>,
    /// Latest `source_sequence` (`u`) applied from a contiguous USD-M `@depth@0ms`
    /// fast-path diff ahead of `last_depth_update_id`, if any.
    last_fast_depth_update_id: Option<i64>,
    /// Freshest `Bbo` overlay ahead of depth, if any.
    last_bbo: Option<SavedBbo>,
    /// Prices where the consumer's overlaid view may differ from `raw_book`
    /// (due to either `@bookTicker` BBO or `@depth@0ms` fast depth).
    /// Cleared and reconciled whenever canonical depth catches up.
    overlaid: Vec<OverlaidPrice>,
}

impl BinanceBookState {
    /// The raw canonical `@depth` book image, untouched by `@bookTicker` or
    /// `@depth@0ms` overlays, for periodic minute snapshots.
    pub(crate) fn raw_book_image(&self) -> (Vec<Level>, Vec<Level>) {
        self.raw_book.image()
    }

    /// Whether any fast overlay (`@bookTicker` or `@depth@0ms`) is currently
    /// ahead of the canonical depth book.
    pub(crate) fn has_active_overlay(&self) -> bool {
        self.last_bbo.is_some() || self.last_fast_depth_update_id.is_some()
    }

    /// Whether a `@bookTicker` overlay is currently ahead of depth.
    #[cfg(test)]
    pub(crate) fn has_active_bbo(&self) -> bool {
        self.last_bbo.is_some()
    }

    /// Latest order-book `updateId` (`u`) reflected in the consumer book across
    /// canonical depth, fast depth, and BBO.
    pub(crate) fn latest_update_id(&self) -> Option<i64> {
        [
            self.last_depth_update_id,
            self.last_fast_depth_update_id,
            self.last_bbo.map(|b| b.update_id),
        ]
        .into_iter()
        .flatten()
        .max()
    }

    /// Apply a `Snapshot` event (REST seed, minute image, partial-depth image,
    /// or empty gap marker) and return the normalized `(bids, asks)` to emit.
    pub(crate) fn apply_snapshot(
        &mut self,
        source_sequence: Option<i64>,
        bids: &[Level],
        asks: &[Level],
    ) -> (Vec<Level>, Vec<Level>) {
        if bids.is_empty() && asks.is_empty() {
            self.raw_book.clear();
            self.seeded = false;
            self.last_depth_update_id = None;
            self.last_fast_depth_update_id = None;
            self.last_bbo = None;
            self.overlaid.clear();
            return (Vec::new(), Vec::new());
        }

        self.raw_book.reset(bids, asks);
        self.seeded = true;
        self.last_depth_update_id = source_sequence;
        self.last_fast_depth_update_id = None;

        if let (Some(snap_u), Some(saved)) = (source_sequence, self.last_bbo)
            && snap_u < saved.update_id
        {
            return self.overlaid_snapshot(saved);
        }

        self.last_bbo = None;
        self.overlaid.clear();
        (bids.to_vec(), asks.to_vec())
    }

    /// Apply a canonical `L2Update` diff (`@depth@100ms` or SBE `@depth`) to
    /// `raw_book` and return the normalized level changes to emit to consumers.
    pub(crate) fn apply_l2_update(
        &mut self,
        source_sequence: Option<i64>,
        changes: &[LevelChange],
    ) -> Vec<LevelChange> {
        self.raw_book.apply(changes);
        if let Some(u) = source_sequence {
            self.last_depth_update_id = Some(self.last_depth_update_id.map_or(u, |last| last.max(u)));
        }

        // Fast path: no active BBO or fast-depth overlay.
        if self.last_bbo.is_none()
            && self.last_fast_depth_update_id.is_none()
            && self.overlaid.is_empty()
        {
            return changes.to_vec();
        }

        // If fast depth (`@depth@0ms`) is strictly ahead of this canonical
        // diff, consumers already have all changes through `fast_u`.
        if let (Some(u), Some(fast_u)) = (source_sequence, self.last_fast_depth_update_id)
            && u < fast_u
        {
            return Vec::new();
        }

        // Canonical depth has caught up to (or passed) any fast-depth state.
        let caught_up_exact_fast = source_sequence.is_some()
            && source_sequence == self.last_fast_depth_update_id;
        self.last_fast_depth_update_id = None;

        // If a BBO overlay is still strictly ahead of this canonical diff,
        // emit only deeper levels and keep BBO intact.
        if let Some(saved) = self.last_bbo
            && source_sequence.is_some_and(|u| u < saved.update_id)
        {
            let mut out = Vec::with_capacity(changes.len());
            if !caught_up_exact_fast {
                for change in changes {
                    let shadowed = match change.side {
                        Side::Buy => change.price >= saved.bid_price,
                        Side::Sell => change.price <= saved.ask_price,
                    };
                    if shadowed {
                        let consumer_sz = if change.side == Side::Buy
                            && change.price.to_bits() == saved.bid_price.to_bits()
                        {
                            saved.bid_size
                        } else if change.side == Side::Sell
                            && change.price.to_bits() == saved.ask_price.to_bits()
                        {
                            saved.ask_size
                        } else {
                            0.0
                        };
                        self.set_overlaid(change.side, change.price, consumer_sz);
                    } else {
                        out.push(change.clone());
                        self.remove_overlaid(change.side, change.price);
                    }
                }
            }
            return out;
        }

        // Canonical depth has caught up to (or passed) both fast depth and BBO:
        // reconcile every overlaid price back to `raw_book` so no phantom level
        // or reverted size can linger.
        self.last_bbo = None;
        let overlaid = std::mem::take(&mut self.overlaid);
        let mut out = if caught_up_exact_fast {
            Vec::new()
        } else {
            changes.to_vec()
        };
        for entry in overlaid {
            if !out
                .iter()
                .any(|c| c.side == entry.side && c.price.to_bits() == entry.price.to_bits())
            {
                let true_sz = self.raw_book.size_at(entry.side, entry.price);
                if true_sz != entry.consumer_size {
                    out.push(LevelChange {
                        side: entry.side,
                        price: entry.price,
                        size: true_sz,
                    });
                }
            }
        }
        out
    }

    /// Apply a contiguous USD-M `@depth@0ms` fast-path diff without mutating
    /// `raw_book`. Reconciled automatically when canonical `@depth@100ms`
    /// catches up, so any `@depth@0ms` gap or stall falls back seamlessly.
    pub(crate) fn apply_fast_l2_update(
        &mut self,
        source_sequence: i64,
        changes: &[LevelChange],
    ) -> Vec<LevelChange> {
        if !self.seeded {
            return Vec::new();
        }
        let latest_depth = match (self.last_depth_update_id, self.last_fast_depth_update_id) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        if latest_depth.is_some_and(|last| source_sequence <= last) {
            return Vec::new();
        }
        self.last_fast_depth_update_id = Some(source_sequence);

        if let Some(saved) = self.last_bbo
            && source_sequence < saved.update_id
        {
            let mut out = Vec::new();
            for change in changes {
                let shadowed = match change.side {
                    Side::Buy => change.price >= saved.bid_price,
                    Side::Sell => change.price <= saved.ask_price,
                };
                if !shadowed && self.consumer_size(change.side, change.price) != change.size {
                    out.push(change.clone());
                    self.set_overlaid(change.side, change.price, change.size);
                }
            }
            return out;
        }

        self.last_bbo = None;
        let mut out = Vec::with_capacity(changes.len());
        for change in changes {
            if self.consumer_size(change.side, change.price) != change.size {
                out.push(change.clone());
                self.set_overlaid(change.side, change.price, change.size);
            }
        }
        out
    }

    /// Apply a `Bbo` (`@bookTicker` / SBE `@bestBidAsk`) update and return the
    /// minimal level deltas to emit. Returns an empty `Vec` when unseeded,
    /// invalid/crossed, stale (`u <= latest`), or a no-op repeating the top.
    pub(crate) fn apply_bbo(
        &mut self,
        source_sequence: Option<i64>,
        bid_price: f64,
        bid_size: f64,
        ask_price: f64,
        ask_size: f64,
    ) -> Vec<LevelChange> {
        if !is_valid_bbo(bid_price, bid_size, ask_price, ask_size) || !self.seeded {
            return Vec::new();
        }
        if let (Some(u), Some(latest)) = (source_sequence, self.latest_update_id())
            && u <= latest
        {
            return Vec::new();
        }

        let mut deltas = Vec::new();
        self.apply_bbo_side(Side::Buy, bid_price, bid_size, &mut deltas);
        self.apply_bbo_side(Side::Sell, ask_price, ask_size, &mut deltas);
        if let Some(u) = source_sequence {
            self.last_bbo = Some(SavedBbo {
                update_id: u,
                bid_price,
                bid_size,
                ask_price,
                ask_size,
            });
        }
        deltas
    }

    /// Live-stream fast-depth (`@depth@0ms`) normalization.
    pub(crate) fn apply_fast_l2_update_live(
        &mut self,
        source_sequence: i64,
        changes: &[LevelChange],
    ) -> Vec<LiveMarketDataUpdate> {
        let changes = self.apply_fast_l2_update(source_sequence, changes);
        live_deltas(&changes)
    }

    /// Live-stream `Snapshot` normalization.
    pub(crate) fn apply_snapshot_live(
        &mut self,
        source_sequence: Option<i64>,
        bids: &[Level],
        asks: &[Level],
    ) -> Vec<LiveMarketDataUpdate> {
        let (bids, asks) = self.apply_snapshot(source_sequence, bids, asks);
        vec![LiveMarketDataUpdate::BookSnapshot {
            bids: live_levels(&bids),
            asks: live_levels(&asks),
        }]
    }

    /// Live-stream `L2Update` normalization.
    pub(crate) fn apply_l2_update_live(
        &mut self,
        source_sequence: Option<i64>,
        changes: &[LevelChange],
    ) -> Vec<LiveMarketDataUpdate> {
        let changes = self.apply_l2_update(source_sequence, changes);
        live_deltas(&changes)
    }

    /// Live-stream `Bbo` normalization.
    pub(crate) fn apply_bbo_live(
        &mut self,
        source_sequence: Option<i64>,
        bid_price: f64,
        bid_size: f64,
        ask_price: f64,
        ask_size: f64,
    ) -> Vec<LiveMarketDataUpdate> {
        let deltas = self.apply_bbo(source_sequence, bid_price, bid_size, ask_price, ask_size);
        live_deltas(&deltas)
    }

    /// Replay `Snapshot` normalization.
    pub(crate) fn apply_snapshot_replay(
        &mut self,
        timestamp: Timestamp,
        instrument: InstrumentId,
        source_sequence: Option<i64>,
        bids: &[Level],
        asks: &[Level],
    ) -> Vec<MarketDataUpdate> {
        let (bids, asks) = self.apply_snapshot(source_sequence, bids, asks);
        vec![MarketDataUpdate::book_snapshot(BookSnapshot::new(
            timestamp,
            instrument,
            feed_levels(bids),
            feed_levels(asks),
        ))]
    }

    /// Replay `L2Update` normalization.
    pub(crate) fn apply_l2_update_replay(
        &mut self,
        timestamp: Timestamp,
        instrument: InstrumentId,
        source_sequence: Option<i64>,
        changes: &[LevelChange],
    ) -> Vec<MarketDataUpdate> {
        let changes = self.apply_l2_update(source_sequence, changes);
        replay_deltas(timestamp, instrument, changes)
    }

    /// Replay `Bbo` normalization.
    pub(crate) fn apply_bbo_replay(
        &mut self,
        timestamp: Timestamp,
        instrument: InstrumentId,
        source_sequence: Option<i64>,
        bid_price: f64,
        bid_size: f64,
        ask_price: f64,
        ask_size: f64,
    ) -> Vec<MarketDataUpdate> {
        let deltas = self.apply_bbo(source_sequence, bid_price, bid_size, ask_price, ask_size);
        replay_deltas(timestamp, instrument, deltas)
    }

    fn overlaid_snapshot(&mut self, saved: SavedBbo) -> (Vec<Level>, Vec<Level>) {
        let (raw_bids, raw_asks) = self.raw_book.image();
        self.overlaid.clear();

        let mut bids = Vec::with_capacity(raw_bids.len() + 1);
        bids.push(Level {
            price: saved.bid_price,
            size: saved.bid_size,
        });
        for level in raw_bids {
            if level.price > saved.bid_price {
                self.set_overlaid(Side::Buy, level.price, 0.0);
            } else if level.price < saved.bid_price {
                bids.push(level);
            }
        }
        if self.raw_book.size_at(Side::Buy, saved.bid_price) != saved.bid_size {
            self.set_overlaid(Side::Buy, saved.bid_price, saved.bid_size);
        }

        let mut asks = Vec::with_capacity(raw_asks.len() + 1);
        asks.push(Level {
            price: saved.ask_price,
            size: saved.ask_size,
        });
        for level in raw_asks {
            if level.price < saved.ask_price {
                self.set_overlaid(Side::Sell, level.price, 0.0);
            } else if level.price > saved.ask_price {
                asks.push(level);
            }
        }
        if self.raw_book.size_at(Side::Sell, saved.ask_price) != saved.ask_size {
            self.set_overlaid(Side::Sell, saved.ask_price, saved.ask_size);
        }

        (bids, asks)
    }

    fn apply_bbo_side(
        &mut self,
        side: Side,
        price: f64,
        size: f64,
        deltas: &mut Vec<LevelChange>,
    ) {
        let mut better = self.raw_book.levels_better_than(side, price);
        for entry in &self.overlaid {
            if entry.side == side
                && entry.consumer_size > 0.0
                && is_strictly_better(side, entry.price, price)
                && !better.iter().any(|p| p.to_bits() == entry.price.to_bits())
            {
                better.push(entry.price);
            }
        }
        for p in better {
            if self.consumer_size(side, p) > 0.0 {
                deltas.push(LevelChange {
                    side,
                    price: p,
                    size: 0.0,
                });
                self.set_overlaid(side, p, 0.0);
            }
        }
        if self.consumer_size(side, price) != size {
            deltas.push(LevelChange { side, price, size });
            self.set_overlaid(side, price, size);
        }
    }

    fn consumer_size(&self, side: Side, price: f64) -> f64 {
        if let Some(entry) = self
            .overlaid
            .iter()
            .find(|e| e.side == side && e.price.to_bits() == price.to_bits())
        {
            return entry.consumer_size;
        }
        self.raw_book.size_at(side, price)
    }

    fn set_overlaid(&mut self, side: Side, price: f64, consumer_size: f64) {
        if let Some(entry) = self
            .overlaid
            .iter_mut()
            .find(|e| e.side == side && e.price.to_bits() == price.to_bits())
        {
            entry.consumer_size = consumer_size;
        } else {
            self.overlaid.push(OverlaidPrice {
                side,
                price,
                consumer_size,
            });
        }
    }

    fn remove_overlaid(&mut self, side: Side, price: f64) {
        if let Some(idx) = self
            .overlaid
            .iter()
            .position(|e| e.side == side && e.price.to_bits() == price.to_bits())
        {
            self.overlaid.swap_remove(idx);
        }
    }
}

pub(crate) fn is_valid_bbo(bid_price: f64, bid_size: f64, ask_price: f64, ask_size: f64) -> bool {
    bid_price.is_finite()
        && bid_price > 0.0
        && bid_size.is_finite()
        && bid_size > 0.0
        && ask_price.is_finite()
        && ask_price > 0.0
        && ask_size.is_finite()
        && ask_size > 0.0
        && bid_price <= ask_price
}

fn is_strictly_better(side: Side, candidate: f64, reference: f64) -> bool {
    match side {
        Side::Buy => candidate > reference,
        Side::Sell => candidate < reference,
    }
}

fn live_levels(levels: &[Level]) -> Vec<LiveBookLevel> {
    levels
        .iter()
        .map(|level| LiveBookLevel::new(level.price, level.size))
        .collect()
}

fn live_deltas(changes: &[LevelChange]) -> Vec<LiveMarketDataUpdate> {
    changes
        .iter()
        .map(|change| LiveMarketDataUpdate::BookDelta {
            side: LiveSide::from(change.side),
            price: change.price,
            qty_before: None,
            qty_after: change.size,
            level: None,
        })
        .collect()
}

fn feed_levels(levels: Vec<Level>) -> Vec<FeedBookLevel> {
    levels
        .into_iter()
        .map(|level| FeedBookLevel::aggregate(level.price, level.size))
        .collect()
}

fn replay_deltas(
    timestamp: Timestamp,
    instrument: InstrumentId,
    changes: Vec<LevelChange>,
) -> Vec<MarketDataUpdate> {
    if changes.is_empty() {
        return Vec::new();
    }
    let updates = changes
        .into_iter()
        .map(|change| BookUpdate::new(timestamp, change.side, change.price, 0.0, change.size))
        .collect();
    vec![MarketDataUpdate::multi_level_book_update(
        instrument,
        MultiLevelBookUpdate::new(timestamp, updates),
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lvl(price: f64, size: f64) -> Level {
        Level { price, size }
    }

    fn chg(side: Side, price: f64, size: f64) -> LevelChange {
        LevelChange { side, price, size }
    }

    fn apply_to_consumer(book: &mut LocalBook, changes: &[LevelChange]) {
        book.apply(changes);
    }

    #[test]
    fn bbo_ignored_before_seed_and_when_stale_or_invalid() {
        let mut state = BinanceBookState::default();
        assert!(state.apply_bbo(Some(10), 100.0, 2.0, 101.0, 3.0).is_empty());

        state.apply_snapshot(
            Some(100),
            &[lvl(100.0, 5.0), lvl(99.0, 4.0)],
            &[lvl(101.0, 6.0), lvl(102.0, 7.0)],
        );
        // Equal or older u is dropped.
        assert!(state.apply_bbo(Some(100), 100.5, 1.0, 101.0, 6.0).is_empty());
        assert!(state.apply_bbo(Some(99), 100.5, 1.0, 101.0, 6.0).is_empty());
        // Crossed / non-positive / NaN are dropped.
        assert!(state.apply_bbo(Some(101), 102.0, 1.0, 101.0, 1.0).is_empty());
        assert!(state.apply_bbo(Some(101), 0.0, 1.0, 101.0, 1.0).is_empty());
        assert!(state.apply_bbo(Some(101), 100.0, 0.0, 101.0, 1.0).is_empty());
        assert!(
            state
                .apply_bbo(Some(101), f64::NAN, 1.0, 101.0, 1.0)
                .is_empty()
        );
        // No-op tick repeating exact top emits nothing, but still advances last_bbo.
        assert!(state.apply_bbo(Some(105), 100.0, 5.0, 101.0, 6.0).is_empty());
        assert!(state.apply_bbo(Some(104), 100.5, 1.0, 101.0, 6.0).is_empty());
    }

    #[test]
    fn bbo_drops_strictly_better_levels_and_updates_top() {
        let mut state = BinanceBookState::default();
        let mut consumer = LocalBook::default();
        let (bids, asks) = state.apply_snapshot(
            Some(100),
            &[lvl(100.0, 5.0), lvl(99.5, 3.0), lvl(99.0, 4.0)],
            &[lvl(101.0, 6.0), lvl(101.5, 2.0), lvl(102.0, 7.0)],
        );
        consumer.reset(&bids, &asks);

        let deltas = state.apply_bbo(Some(105), 99.0, 8.0, 102.0, 9.0);
        apply_to_consumer(&mut consumer, &deltas);
        assert_eq!(
            consumer.image(),
            (vec![lvl(99.0, 8.0)], vec![lvl(102.0, 9.0)])
        );
        // Raw book is untouched by BBO.
        assert_eq!(
            state.raw_book_image(),
            (
                vec![lvl(100.0, 5.0), lvl(99.5, 3.0), lvl(99.0, 4.0)],
                vec![lvl(101.0, 6.0), lvl(101.5, 2.0), lvl(102.0, 7.0)],
            )
        );
    }

    #[test]
    fn older_depth_diff_updates_l2_without_reverting_fresher_bbo() {
        let mut state = BinanceBookState::default();
        let mut consumer = LocalBook::default();
        let (bids, asks) = state.apply_snapshot(
            Some(100),
            &[lvl(100.0, 5.0), lvl(98.0, 2.0)],
            &[lvl(101.0, 6.0), lvl(103.0, 3.0)],
        );
        consumer.reset(&bids, &asks);

        // Fresh BBO at u=110 moves bid down to 99.0 and ask up to 102.0.
        let deltas = state.apply_bbo(Some(110), 99.0, 4.0, 102.0, 5.0);
        apply_to_consumer(&mut consumer, &deltas);
        assert_eq!(consumer.best_bid(), Some(99.0));
        assert_eq!(consumer.best_ask(), Some(102.0));

        // Older depth diff at u=105 touches stale top (100.5, 99.0, 101.5) and deeper (98.0, 103.0).
        let diff_out = state.apply_l2_update(
            Some(105),
            &[
                chg(Side::Buy, 100.5, 1.0),
                chg(Side::Buy, 99.0, 99.0),
                chg(Side::Buy, 98.0, 7.0),
                chg(Side::Sell, 101.5, 1.0),
                chg(Side::Sell, 103.0, 8.0),
            ],
        );
        apply_to_consumer(&mut consumer, &diff_out);

        // Deeper levels updated, fresher BBO preserved.
        assert_eq!(
            consumer.image(),
            (
                vec![lvl(99.0, 4.0), lvl(98.0, 7.0)],
                vec![lvl(102.0, 5.0), lvl(103.0, 8.0)],
            )
        );
    }

    #[test]
    fn caught_up_depth_diff_reconciles_phantom_bbo_levels_and_reverted_sizes() {
        let mut state = BinanceBookState::default();
        let mut consumer = LocalBook::default();
        let (bids, asks) = state.apply_snapshot(
            Some(100),
            &[lvl(100.0, 5.0), lvl(99.0, 4.0)],
            &[lvl(101.0, 6.0), lvl(102.0, 7.0)],
        );
        consumer.reset(&bids, &asks);

        // BBO briefly posts a new bid at 100.5 and resizes ask 101.0 -> 9.0,
        // then moves to 100.2, then 100.3 (leaving 100.2 in consumer).
        let d1 = state.apply_bbo(Some(102), 100.5, 2.0, 101.0, 9.0);
        apply_to_consumer(&mut consumer, &d1);
        let d2 = state.apply_bbo(Some(104), 100.2, 1.0, 101.0, 9.0);
        apply_to_consumer(&mut consumer, &d2);
        let d3 = state.apply_bbo(Some(106), 100.3, 3.0, 101.0, 9.0);
        apply_to_consumer(&mut consumer, &d3);

        // Now depth diff at u=110 arrives and omits net-unchanged 100.5/100.2/100.3/101.0
        // (they all reverted before the 100ms window closed), only changing 99.0 -> 10.0.
        let diff_out = state.apply_l2_update(Some(110), &[chg(Side::Buy, 99.0, 10.0)]);
        apply_to_consumer(&mut consumer, &diff_out);

        assert!(!state.has_active_bbo());
        assert_eq!(
            consumer.image(),
            state.raw_book_image(),
            "consumer must be bit-for-bit identical to raw_book once depth catches up"
        );
    }

    #[test]
    fn older_snapshot_preserves_fresher_bbo_and_empty_snapshot_clears_overlay() {
        let mut state = BinanceBookState::default();
        state.apply_snapshot(Some(100), &[lvl(100.0, 5.0)], &[lvl(101.0, 6.0)]);
        let _ = state.apply_bbo(Some(110), 100.5, 2.0, 101.5, 3.0);

        // Minute image from raw_book at u=100 (< 110) must preserve the u=110 BBO.
        let (bids, asks) = state.apply_snapshot(
            Some(100),
            &[lvl(100.0, 5.0), lvl(99.0, 4.0)],
            &[lvl(101.0, 6.0), lvl(102.0, 7.0)],
        );
        assert_eq!(
            bids,
            vec![lvl(100.5, 2.0), lvl(100.0, 5.0), lvl(99.0, 4.0)]
        );
        assert_eq!(asks, vec![lvl(101.5, 3.0), lvl(102.0, 7.0)]);
        assert!(state.has_active_bbo());

        // Empty snapshot (depth gap) clears everything and rejects BBO until re-seeded.
        let (bids, asks) = state.apply_snapshot(None, &[], &[]);
        assert!(bids.is_empty() && asks.is_empty());
        assert!(!state.has_active_bbo());
        assert!(state.apply_bbo(Some(120), 100.5, 2.0, 101.5, 3.0).is_empty());
    }

    #[test]
    fn fast_depth_arbitrates_ahead_of_canonical_and_reconciles_on_catchup() {
        let mut state = BinanceBookState::default();
        let mut consumer = LocalBook::default();
        let (bids, asks) = state.apply_snapshot(
            Some(100),
            &[lvl(100.0, 5.0), lvl(99.0, 4.0)],
            &[lvl(101.0, 6.0), lvl(102.0, 7.0)],
        );
        consumer.reset(&bids, &asks);

        // Fast @depth@0ms advances to u=103 with a new level 100.5 and deeper 99.0 -> 8.0.
        let fast1 = state.apply_fast_l2_update(
            103,
            &[chg(Side::Buy, 100.5, 2.0), chg(Side::Buy, 99.0, 8.0)],
        );
        apply_to_consumer(&mut consumer, &fast1);
        assert_eq!(consumer.best_bid(), Some(100.5));
        assert_eq!(consumer.size_at(Side::Buy, 99.0), 8.0);
        // Raw book stays at u=100 until canonical @depth@100ms arrives.
        assert_eq!(state.raw_book_image().0[0], lvl(100.0, 5.0));

        // Stale @bookTicker at u=102 is dropped; fresh @bookTicker at u=105 overlays top.
        assert!(state.apply_bbo(Some(102), 100.6, 1.0, 101.0, 6.0).is_empty());
        let bbo = state.apply_bbo(Some(105), 100.6, 1.0, 101.0, 6.0);
        apply_to_consumer(&mut consumer, &bbo);
        assert_eq!(consumer.best_bid(), Some(100.6));

        // Fast @depth@0ms at u=104 (< BBO u=105) updates deeper 99.0 -> 9.0 without reverting BBO.
        let fast2 = state.apply_fast_l2_update(
            104,
            &[chg(Side::Buy, 100.6, 99.0), chg(Side::Buy, 99.0, 9.0)],
        );
        apply_to_consumer(&mut consumer, &fast2);
        assert_eq!(consumer.size_at(Side::Buy, 100.6), 1.0);
        assert_eq!(consumer.size_at(Side::Buy, 99.0), 9.0);

        // Now @depth@0ms stalls; canonical @depth@100ms arrives at u=110 with 99.0 -> 9.0
        // (omitting transient 100.5 and 100.6 which cancelled before u=110).
        let canonical = state.apply_l2_update(Some(110), &[chg(Side::Buy, 99.0, 9.0)]);
        apply_to_consumer(&mut consumer, &canonical);
        assert!(!state.has_active_overlay());
        assert_eq!(
            consumer.image(),
            state.raw_book_image(),
            "canonical catch-up must remove phantom levels and match raw_book exactly"
        );
    }

    #[test]
    fn canonical_diff_matching_fast_depth_emits_no_redundant_updates() {
        let mut state = BinanceBookState::default();
        let mut consumer = LocalBook::default();
        let (bids, asks) = state.apply_snapshot(
            Some(100),
            &[lvl(100.0, 5.0)],
            &[lvl(101.0, 6.0)],
        );
        consumer.reset(&bids, &asks);

        let fast = state.apply_fast_l2_update(108, &[chg(Side::Buy, 100.0, 9.0)]);
        apply_to_consumer(&mut consumer, &fast);

        // Canonical @depth@100ms arrives with exact same u=108 and same change.
        let canonical = state.apply_l2_update(Some(108), &[chg(Side::Buy, 100.0, 9.0)]);
        assert!(canonical.is_empty(), "expected no redundant deltas, got {canonical:?}");
        assert!(!state.has_active_overlay());
        assert_eq!(consumer.image(), state.raw_book_image());
    }
}
