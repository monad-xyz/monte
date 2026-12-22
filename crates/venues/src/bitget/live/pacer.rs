//! Rolling one-second windows that pace requests the way Bitget counts its rate
//! limits: a cap on `batch-cancel` frames, past which cancels go one by one, and
//! an optional cap on every order named that keeps 30% of each second (rounded
//! up, but never the last one) for cancels and position-reducing placements.

use std::collections::VecDeque;
use std::time::Duration;
use tokio::time::Instant;

const WINDOW: Duration = Duration::from_secs(1);

/// What was sent in the last second; at most `rate`.
struct Window {
    rate: usize,
    sent: VecDeque<Instant>,
}

impl Window {
    fn new(rate: u32) -> Self {
        let (rate, sent) = (rate.max(1) as usize, VecDeque::new());
        Self { rate, sent }
    }

    fn free(&mut self, now: Instant) -> usize {
        while self.sent.front().is_some_and(|at| *at + WINDOW <= now) {
            self.sent.pop_front();
        }
        self.rate.saturating_sub(self.sent.len())
    }

    fn take(&mut self, count: usize, now: Instant) {
        self.sent.extend(std::iter::repeat_n(now, count));
    }
}

pub(super) struct Pacer {
    batch: Window,
    overall: Option<Window>,
    /// The part of `overall` kept from opening placements.
    reserve: usize,
}

impl Pacer {
    pub(super) fn new(batch_per_sec: u32, overall_per_sec: Option<u32>) -> Self {
        let overall = overall_per_sec.map(Window::new);
        let rate = overall.as_ref().map_or(1, |window| window.rate);
        Self {
            batch: Window::new(batch_per_sec),
            overall,
            reserve: (rate * 3).div_ceil(10).min(rate - 1),
        }
    }

    /// Orders any request may still name now.
    pub(super) fn available(&mut self, now: Instant) -> usize {
        let overall = self.overall.as_mut();
        overall.map_or(usize::MAX, |window| window.free(now))
    }

    /// Whether an opening placement leaves the reserve whole.
    pub(super) fn opening_allowed(&mut self, now: Instant) -> bool {
        self.available(now) > self.reserve
    }

    /// Take a `batch-cancel` frame, if one is left.
    pub(super) fn take_batch(&mut self, now: Instant) -> bool {
        let free = self.batch.free(now).min(1);
        self.batch.take(free, now);
        free > 0
    }

    pub(super) fn spend(&mut self, orders: usize, now: Instant) {
        if let Some(window) = &mut self.overall {
            window.take(orders, now);
        }
    }

    /// How long until the next queued request may go, when the cap holds it
    /// back: `urgent` ones may use the reserve.
    pub(super) fn wait(&mut self, urgent: bool, now: Instant) -> Option<Duration> {
        let need = if urgent { 1 } else { self.reserve + 1 };
        let window = self.overall.as_mut()?;
        // The one whose leaving frees the last slot needed.
        let leaving = need.checked_sub(window.free(now) + 1)?;
        let leaving = *window.sent.get(leaving)?;
        Some((leaving + WINDOW).saturating_duration_since(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sending whenever allowed fills, and never exceeds, the rate in any one
    /// second, idle start included.
    #[test]
    fn no_second_carries_more_than_the_rate() {
        for rate in [2, 5, 600] {
            let start = Instant::now();
            let mut pacer = Pacer::new(rate as u32, Some(rate as u32));
            let (mut overall, mut batches) = (Vec::new(), Vec::new());
            for now in (0..3_000).map(|ms| start + Duration::from_millis(ms)) {
                while pacer.available(now) > 0 {
                    pacer.spend(1, now);
                    overall.push(now);
                }
                while pacer.take_batch(now) {
                    batches.push(now);
                }
            }
            for sent in [overall, batches] {
                assert!(sent.len() >= 3 * rate, "rate {rate}: {}", sent.len());
                assert!(sent.windows(rate + 1).all(|w| w[rate] >= w[0] + WINDOW));
            }
        }
    }

    #[test]
    fn openings_leave_the_reserve_wait_for_a_slot_and_never_starve() {
        let ms = Duration::from_millis;
        let start = Instant::now();
        let now = start + ms(400);
        // 30% of 10 is 3 kept back.
        let mut pacer = Pacer::new(5, Some(10));
        for n in 0..7 {
            assert!(pacer.opening_allowed(start + ms(n * 10)));
            pacer.spend(1, start + ms(n * 10));
        }
        assert!(!pacer.opening_allowed(now) && pacer.wait(true, now).is_none());
        pacer.spend(3, now);
        assert_eq!(pacer.wait(true, now), Some(ms(600)));
        // An opening needs four: the fourth oldest leaves at 1030 ms.
        assert_eq!(pacer.wait(false, now), Some(ms(630)));
        assert_eq!(pacer.wait(false, start + ms(1_030)), None);
        assert_eq!(Pacer::new(5, None).wait(false, start), None);
        assert!(Pacer::new(5, Some(2)).opening_allowed(start));
    }
}
