//! Per-packet book-truth oracle for the live-bot simulation.
//!
//! After every packet applied by `LiveRuntime`, every valid feed in the
//! strategy's `MarketDataEngine` must match the market's true public book at
//! that packet's source timestamp (including trade impact on leading-trade
//! venues), with strictly ordered, positive, finite, uncrossed levels.

use super::feed::BookFaults;
use super::market::{Book, MarketEvent, MarketEventKind};
use monte_core::{InstrumentId, Side};
use monte_engine::{MarketDataEngine, MarketDataPacket};
use monte_feed::{FeedBookLevel, SourceExchange};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const PRICE_TOLERANCE: f64 = 1e-12;
/// Matches `TRADE_IMPACT_QTY_EPSILON` in `monte_feed`.
const QTY_TOLERANCE: f64 = 1e-9;

/// Precomputed un-faulted book truth for every instrument and market event.
#[derive(Default)]
pub(super) struct BookTruthOracle {
    /// Per instrument: `(at_ns, is_trade)` -> expected book after that event.
    truth: BTreeMap<InstrumentId, BTreeMap<(u64, bool), Book>>,
    /// Key into `truth[inst]` for the last packet applied in the current process.
    last_expected: BTreeMap<InstrumentId, (u64, bool)>,
    /// Queued packet verified once `StrategyRunner` finishes applying it.
    pending: Option<(InstrumentId, u64, bool, bool)>,
    faults: BookFaults,
    /// Last applied book timestamp per instrument in the current process.
    last_book_ts: BTreeMap<InstrumentId, u64>,
    /// Stateful instruments whose book diverged due to a synthetic drop/garble,
    /// an injected crossed fault on an incremental stream, or a mid-stream
    /// restart without a snapshot; cleared on the next clean full snapshot.
    tainted_until_snapshot: BTreeSet<InstrumentId>,
    process: usize,
    violations: Vec<String>,
}

impl BookTruthOracle {
    pub(super) fn new(market: &[MarketEvent], faults: BookFaults) -> Self {
        let mut truth: BTreeMap<InstrumentId, BTreeMap<(u64, bool), Book>> = BTreeMap::new();
        for event in market {
            let instrument = InstrumentId::from(AsRef::<str>::as_ref(&event.instrument));
            let timeline = truth.entry(instrument.clone()).or_default();
            let (is_trade, book) = match &event.kind {
                MarketEventKind::Book(book) => (false, book.clone()),
                MarketEventKind::Trade {
                    side,
                    price,
                    quantity,
                } => {
                    let mut book = timeline.values().next_back().cloned().unwrap_or(Book {
                        bids: Vec::new(),
                        asks: Vec::new(),
                    });
                    if SourceExchange::from_instrument(&instrument).trades_lead_the_book() {
                        apply_trade_impact(&mut book, *side, *price, *quantity);
                    }
                    (true, book)
                }
            };
            timeline.insert((event.at_ns, is_trade), book);
        }
        Self {
            truth,
            faults,
            ..Self::default()
        }
    }

    pub(super) fn begin_process(&mut self, process: usize) {
        self.process = process;
        self.last_expected.clear();
        self.last_book_ts.clear();
        self.tainted_until_snapshot.clear();
        if process > 0 {
            for inst in &self.faults.stateful {
                if !SourceExchange::from_instrument(inst).feed_waits_for_a_snapshot() {
                    self.tainted_until_snapshot.insert(inst.clone());
                }
            }
        }
        self.pending = None;
    }

    pub(super) fn violations(&self) -> &[String] {
        &self.violations
    }

    /// Verify the previously queued packet, then queue `packet` for the next check.
    pub(super) fn before_packet(
        &mut self,
        market_data: &MarketDataEngine,
        packet: &MarketDataPacket,
    ) {
        self.flush_pending(market_data);
        let is_trade = packet
            .updates()
            .iter()
            .any(|u| u.as_trade_update().is_some());
        let is_snapshot = packet.updates().iter().any(|u| u.as_book_snapshot().is_some());
        self.pending = Some((
            packet.instrument().clone(),
            packet.timestamp(),
            is_trade,
            is_snapshot,
        ));
    }

    /// Verify the last queued packet once it has been applied to `market_data`.
    pub(super) fn flush_pending(&mut self, market_data: &MarketDataEngine) {
        let Some((instrument, packet_ts, is_trade, is_snapshot)) = self.pending.take() else {
            return;
        };
        let Some(matched) = self
            .truth
            .get(&instrument)
            .and_then(|timeline| timeline.range(..=(packet_ts, is_trade)).next_back())
            .map(|(&key, _)| key)
        else {
            self.violations.push(format!(
                "process {} {instrument}@{packet_ts} (trade={is_trade}): no market truth entry",
                self.process
            ));
            return;
        };
        let is_crossed_fault = self.faults.crossed.contains(&(instrument.clone(), packet_ts));
        if !is_trade {
            if let Some(prev_ts) = self.last_book_ts.insert(instrument.clone(), packet_ts)
                && let Some(lost) = self.faults.lost_stateful.get(&instrument)
                && lost.iter().any(|&ts| ts > prev_ts && ts < packet_ts)
            {
                self.tainted_until_snapshot.insert(instrument.clone());
            }
            if is_crossed_fault && self.faults.stateful.contains(&instrument) {
                self.tainted_until_snapshot.insert(instrument.clone());
            }
            if is_snapshot && !is_crossed_fault {
                self.tainted_until_snapshot.remove(&instrument);
            }
        }
        self.last_expected.insert(instrument.clone(), matched);

        for (inst, feed) in market_data.feeds.iter() {
            if !market_data.feed_is_valid(inst) {
                continue;
            }
            let (bids, asks) = (feed.buy_book().levels(), feed.sell_book().levels());
            if let (Some(bid), Some(ask)) = (bids.front(), asks.front())
                && bid.price > ask.price
            {
                self.violations.push(format!(
                    "process {} {inst} valid at {instrument}@{packet_ts}: crossed {} > {}",
                    self.process, bid.price, ask.price
                ));
                continue;
            }
            for (side, actual, descending) in [("bids", bids, true), ("asks", asks, false)] {
                if let Some(err) = check_side_structure(side, actual, descending) {
                    self.violations.push(format!(
                        "process {} {inst} valid at {instrument}@{packet_ts}: {err}",
                        self.process
                    ));
                }
            }
            let Some(&expected_key) = self.last_expected.get(inst) else {
                self.violations.push(format!(
                    "process {} {inst} valid at {instrument}@{packet_ts} before any packet applied",
                    self.process
                ));
                continue;
            };
            if self.tainted_until_snapshot.contains(inst)
                || self.faults.crossed.contains(&(inst.clone(), expected_key.0))
            {
                continue;
            }
            let expected = &self.truth[inst][&expected_key];
            for (side, actual, want) in [
                ("bids", bids, expected.bids.as_slice()),
                ("asks", asks, expected.asks.as_slice()),
            ] {
                if let Some(err) = check_side_values(side, actual, want) {
                    self.violations.push(format!(
                        "process {} {inst} (book@{}, trigger {instrument}@{packet_ts} trade={is_trade}): {err}",
                        self.process, expected_key.0
                    ));
                }
            }
        }
    }
}

fn apply_trade_impact(book: &mut Book, aggressor_side: Side, price: f64, size: f64) {
    if size <= 0.0 {
        return;
    }
    book.bids.retain(|(p, _)| *p <= price);
    book.asks.retain(|(p, _)| *p >= price);

    let levels = match aggressor_side {
        Side::Buy => &mut book.asks,
        Side::Sell => &mut book.bids,
    };
    if let Some(i) = levels
        .iter()
        .position(|(p, _)| (*p - price).abs() <= PRICE_TOLERANCE)
    {
        let remaining = levels[i].1 - size;
        if remaining <= QTY_TOLERANCE {
            levels.remove(i);
        } else {
            levels[i].1 = remaining;
        }
    }
}

fn check_side_structure(
    side: &str,
    actual: &VecDeque<FeedBookLevel>,
    descending: bool,
) -> Option<String> {
    let mut prev = None::<f64>;
    for (idx, level) in actual.iter().enumerate() {
        let (p, q) = (level.price, level.quantity());
        if !p.is_finite() || p <= 0.0 || !q.is_finite() || q <= 0.0 {
            return Some(format!("{side}[{idx}] non-positive/non-finite ({p}, {q})"));
        }
        if let Some(last) = prev
            && (if descending { last <= p } else { last >= p })
        {
            return Some(format!("{side} out of order: {last} vs {p}"));
        }
        prev = Some(p);
    }
    None
}

fn check_side_values(
    side: &str,
    actual: &VecDeque<FeedBookLevel>,
    expected: &[(f64, f64)],
) -> Option<String> {
    if actual.len() != expected.len() {
        let pairs: Vec<_> = actual.iter().map(|l| (l.price, l.quantity())).collect();
        return Some(format!(
            "{side} level count {} != expected {}: actual={pairs:?} expected={expected:?}",
            actual.len(),
            expected.len()
        ));
    }
    for (idx, (level, &(ep, eq))) in actual.iter().zip(expected).enumerate() {
        let (ap, aq) = (level.price, level.quantity());
        if (ap - ep).abs() > PRICE_TOLERANCE || (aq - eq).abs() > QTY_TOLERANCE {
            return Some(format!(
                "{side}[{idx}] mismatch: actual=({ap}, {aq}) expected=({ep}, {eq})"
            ));
        }
    }
    None
}
