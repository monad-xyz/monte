//! What our resting `PENDLELOB` orders and the other makers' put in the
//! implied-APY range Pendle pays makers for, sampled at given times.
//!
//! The simulator only measures. The caller turns the samples into rewards.
//! Pendle pays a market's `PT` and `YT` orders together, and they share a book.

use super::OrderBookExchangeSimulator;
use monte_core::{Side, Timestamp};
use monte_venues::pendle::definition::PendleTokenKind;
use std::ops::RangeInclusive;
use std::sync::Arc;

/// The implied APYs that qualify from `at` on.
#[derive(Clone, Debug, PartialEq)]
pub struct RewardRanges {
    pub at: Timestamp,
    /// For orders that sell `PT` or buy `YT`.
    pub long: RangeInclusive<f64>,
    /// For orders that buy `PT` or sell `YT`.
    pub short: RangeInclusive<f64>,
}

/// The orders in range on one side.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QualifyingOrders {
    /// The size of ours valued as `PT`, which sets our share of the rewards.
    pub notional: f64,
    /// What ours commit: the cost of a buy, the value of the tokens of a sell.
    pub capital: f64,
    /// The size of the other makers' orders left in the book, less what trades
    /// and our own IOCs took from them, valued as `PT`.
    pub others: f64,
}

/// The orders in range on both sides at one [`RewardRanges::at`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RewardSample {
    pub long: QualifyingOrders,
    pub short: QualifyingOrders,
}

#[derive(Debug)]
pub(crate) struct RewardMeter {
    ranges: Arc<[RewardRanges]>,
    samples: Vec<RewardSample>,
}

impl OrderBookExchangeSimulator {
    /// Sample our orders at each of `ranges`, oldest first.
    pub(crate) fn meter_rewards(&mut self, ranges: Arc<[RewardRanges]>) {
        self.reward_meter = Some(RewardMeter {
            samples: Vec::with_capacity(ranges.len()),
            ranges,
        });
    }

    /// One sample per range reached so far, in the same order.
    pub(crate) fn reward_samples(&self) -> &[RewardSample] {
        self.reward_meter
            .as_ref()
            .map_or(&[], |meter| meter.samples.as_slice())
    }

    pub(super) fn next_reward_sample(&self, until: Timestamp) -> Option<Timestamp> {
        let meter = self.reward_meter.as_ref()?;
        let next = meter.ranges.get(meter.samples.len())?.at;
        (next <= until).then_some(next)
    }

    /// Sample the orders resting now, which is the time of the next range.
    pub(super) fn sample_rewards(&mut self) {
        let Some(meter) = &self.reward_meter else {
            return;
        };
        let sample = self.reward_sample(&meter.ranges[meter.samples.len()]);
        if let Some(meter) = &mut self.reward_meter {
            meter.samples.push(sample);
        }
    }

    fn reward_sample(&self, ranges: &RewardRanges) -> RewardSample {
        let mut sample = RewardSample::default();
        let Some(book) = self.yield_book else {
            return sample;
        };
        // Without a book, there is no telling whom we share the rewards with.
        if !self.level_book.has_levels() {
            return sample;
        }
        let pt_price = |implied_yield| book.price_of(PendleTokenKind::Pt, implied_yield, ranges.at);
        for (side, range, total) in [
            (Side::Buy, &ranges.long, &mut sample.long.others),
            (Side::Sell, &ranges.short, &mut sample.short.others),
        ] {
            for (key, _) in self.level_book.curve_levels(side) {
                let left = self.level_book.visible_quantity(key).unwrap_or_default()
                    - self.level_book.aggressed_at(key);
                if book.level_in_range(side, key.price(), range) {
                    *total += left.max(0.0) * pt_price(key.price());
                }
            }
        }
        for order in self.live_orders.values() {
            let Some(terms) = order.yield_order else {
                continue;
            };
            let (range, side) = match order.book_side {
                Side::Buy => (&ranges.long, &mut sample.long),
                Side::Sell => (&ranges.short, &mut sample.short),
            };
            if range.contains(&terms.implied_yield) {
                side.notional += order.remaining_size * pt_price(terms.implied_yield);
                side.capital += order.remaining_size * self.resting_price_at(order, ranges.at);
            }
        }
        sample
    }
}
