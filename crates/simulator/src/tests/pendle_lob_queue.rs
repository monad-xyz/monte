//! Random PENDLELOB histories, checked against a queue at each implied yield: our
//! order behind the makers already there, or in front of them.

use super::pendle_lob::{DAY, EXPIRY, PT, SEC, YT, free, image, market, order, price};
use super::shuffled_trades::Rng;
use super::*;

/// Yields are whole numbers of these in 1, the steps Pendle shows them in.
const STEPS: f64 = 1e5;

fn quantity(random: &mut Rng) -> f64 {
    f64::from(100 + random.below(5_000)) + 0.123_456_789
}

struct History {
    /// What our order trades.
    token: &'static str,
    sim: OrderBookExchangeSimulator,
    /// The yield and quantity of each level, best first: makers who buy yield,
    /// then makers who sell it.
    sides: [Vec<(u64, f64)>; 2],
    now: Timestamp,
}

const SIDES: [Side; 2] = [Side::Buy, Side::Sell];

impl History {
    fn new(random: &mut Rng, token: &'static str, model: LevelQueueModel) -> Self {
        let now =
            EXPIRY - u64::from(25 + random.below(150)) * DAY + u64::from(random.below(1_000)) * SEC;
        let mid = i64::from(4_000 + random.below(10_000));
        let depth = 1 + random.below(4) as usize;
        let sides = [-1, 1].map(|sign| {
            [3, 6, 7, 10][..depth]
                .iter()
                .map(|offset| ((mid + sign * offset) as u64, quantity(random)))
                // Deep enough never to run out.
                .chain([((mid + sign * 50) as u64, 1e6)])
                .collect()
        });
        let mut history = Self {
            token,
            sim: market(free().with_level_queue_model(model)),
            sides,
            now,
        };
        history.show();
        history
    }

    fn show(&mut self) {
        let [bids, asks] = self.sides.each_ref().map(|levels| {
            levels
                .iter()
                .filter(|level| level.1 > 0.0)
                .map(|&(steps, quantity)| (steps as f64 / STEPS, quantity))
                .collect::<Vec<_>>()
        });
        self.sim.on_book_snapshot(&image(self.now, &bids, &asks));
    }

    fn rest(&mut self, side: usize, steps: u64, quantity: f64) {
        // Buying yield is buying YT or selling PT.
        let side = match self.token {
            YT => SIDES[side],
            _ => opposite_side(SIDES[side]),
        };
        let limit = price(self.token, steps as f64 / STEPS, self.now);
        let request = order(self.now, "ours", self.token, side, limit, quantity);
        self.sim.submit(request).unwrap();
        self.sim.advance_to(self.now);
        self.sim.poll_order_events();
    }

    fn print(&mut self, side: usize, steps: u64, quantity: f64) {
        // Amounts settle in whole token units, so the yield is a little off.
        let up = (quantity as u64).is_multiple_of(2);
        let rounding = if up { 1e-6 } else { -1e-6 } / quantity;
        let pt = price(PT, steps as f64 / STEPS, self.now) + rounding;
        let years = (EXPIRY - self.now) as f64 / (365.0 * DAY as f64);
        let trade = TradeUpdate::new(
            self.now,
            opposite_side(SIDES[side]),
            libm::pow(pt, -1.0 / years) - 1.0,
            quantity,
        );
        let mut update = MarketDataUpdate::trade_update(self.sim.instrument().clone(), trade);
        update.header.venue_timestamp_ns = Some(self.now);
        self.sim.on_market_data_update(&update);
    }

    fn filled(&mut self) -> f64 {
        self.sim
            .poll_order_events()
            .into_iter()
            .map(|event| match event {
                OrderEvent::Filled { quantity, .. } => quantity,
                other => panic!("{other:?}"),
            })
            .sum()
    }

    /// A taker sweeps `side`, and each level it takes prints on its own.
    /// Returns what it took, before the next image shows it.
    fn sweep(&mut self, side: usize, mut size: f64) -> Vec<(u64, f64)> {
        let mut taken = Vec::new();
        for level in &mut self.sides[side] {
            let quantity = level.1.min(size);
            if quantity > 0.0 {
                level.1 -= quantity;
                size -= quantity;
                taken.push((level.0, quantity));
            }
        }
        taken
    }
}

/// Plays one history and returns the first fill that is not the queue's, and
/// the number of fills.
fn play(seed: u64, model: LevelQueueModel) -> (Option<String>, u32) {
    let mut random = Rng(seed);
    let mut history = History::new(&mut random, [PT, YT][seed as usize % 2], model);
    let own = random.below(2) as usize;
    if random.below(3) == 0 {
        // The order joins between a trade and the image that shows it.
        for (rate, quantity) in history.sweep(own, quantity(&mut random) / 4.0) {
            history.print(own, rate, quantity);
        }
    }
    let depth = history.sides[own].len() - 1;
    let public = history.sides[own][random.below(depth as u32) as usize];
    // On the level, or just better than it.
    let better = if public.1 == 0.0 || random.below(3) == 0 {
        1
    } else {
        0
    };
    let rate = if own == 0 {
        public.0 + better
    } else {
        public.0 - better
    };
    let mut ahead = match model {
        LevelQueueModel::PendleFront => 0.0,
        _ => history.sides[own]
            .iter()
            .find(|level| level.0 == rate)
            .map_or(0.0, |level| level.1),
    };
    let mut left = quantity(&mut random);
    let mut fills = 0;
    history.now += SEC;
    history.rest(own, rate, left);
    for step in 0..8 {
        history.now += u64::from(1 + random.below(20)) * SEC;
        let side = random.below(2) as usize;
        match random.below(6) {
            0 | 1 => {
                history.now += 180 * SEC;
                history.show();
            }
            2 => {
                let levels = &mut history.sides[side];
                let added = quantity(&mut random);
                if side == own && random.below(3) == 0 {
                    // Another maker joins at our rate, behind us.
                    match levels.iter_mut().find(|level| level.0 == rate) {
                        Some(level) => level.1 += added,
                        None => levels.push((rate, added)),
                    }
                    levels.sort_by_key(|level| {
                        if own == 0 {
                            u64::MAX - level.0
                        } else {
                            level.0
                        }
                    });
                } else {
                    let level = random.below(levels.len() as u32) as usize;
                    levels[level].1 += added;
                }
                history.show();
            }
            _ => {
                let first = |level: &&(u64, f64)| level.1 > 0.0;
                let best = history.sides[own].iter().find(first).map(|level| level.0);
                let alone =
                    best.is_none_or(|best| if own == 0 { rate > best } else { rate < best });
                let size = 1.5 * quantity(&mut random);
                let trades = if side == own && alone && left > 0.0 && random.below(2) == 0 {
                    // The taker meets our order alone.
                    vec![(rate, size.min(left))]
                } else {
                    history.sweep(side, size)
                };
                for (at, taken) in trades {
                    history.print(side, at, taken);
                    let mut expected = 0.0;
                    if side == own && at == rate {
                        expected = (taken - ahead).max(0.0).min(left);
                        ahead = (ahead - taken).max(0.0);
                    } else if side == own && (at < rate) == (own == 0) {
                        expected = taken.min(left);
                    }
                    left -= expected;
                    fills += u32::from(expected > 0.0);
                    let filled = history.filled();
                    if (filled - expected).abs() > 1e-6 {
                        let wrong = format!("{seed}, step {step}: {filled}, not {expected}");
                        return (Some(wrong), fills);
                    }
                }
                history.now += SEC;
                history.show();
            }
        }
        let filled = history.filled();
        if filled != 0.0 {
            return (
                Some(format!("{seed}, step {step}: {filled} without a trade")),
                fills,
            );
        }
    }
    (None, fills)
}

#[test]
fn one_order_fills_from_its_place_in_the_queue_at_its_yield() {
    for model in [LevelQueueModel::default(), LevelQueueModel::PendleFront] {
        let (wrong, fills): (Vec<_>, Vec<u32>) = (1..=300).map(|seed| play(seed, model)).unzip();
        let wrong: Vec<_> = wrong.into_iter().flatten().collect();
        assert!(wrong.is_empty(), "{model:?}: {wrong:#?}");
        assert!(fills.iter().sum::<u32>() > 200, "{fills:?}");
    }
}
