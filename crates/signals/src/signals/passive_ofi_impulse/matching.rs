//! Same-packet trade matching for PassiveOFIImpulse. Both arrival orders
//! publish immediately and revise only the affected transitions on a match.
use super::{OfiComponent, OfiDelta, Side, apply_power};
use rustc_hash::FxHashMap;
use std::collections::VecDeque;

// Feed levels are compared by exact price. Valid prices are finite and positive.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct Level {
    bid: bool,
    price: u64,
}

impl Level {
    pub(super) fn new(resting: Side, price: f64) -> Self {
        Self {
            bid: resting == Side::Buy,
            price: price.to_bits(),
        }
    }

    pub(super) fn execution(taker: Side, price: f64) -> Self {
        Self {
            bid: taker == Side::Sell,
            price: price.to_bits(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Removal {
    pub level: Level,
    pub before: f64,
    pub qty: f64,
    pub signed: f64,
    pub wipe: bool,
}

impl Removal {
    pub(super) fn selected(self, component: OfiComponent) -> f64 {
        match component {
            OfiComponent::Net | OfiComponent::Cancel => self.signed,
            OfiComponent::QueueCancel if !self.wipe => self.signed,
            OfiComponent::RepriceCancel if self.wipe => self.signed,
            _ => 0.,
        }
    }
}

#[derive(Clone, Debug)]
struct Transition {
    // Includes additions for net. Keep the original denominator even if
    // subsequent callbacks change the depth or the rank of this price.
    raw: f64,
    denom: f64,
    fixed: f64,
    outstanding: usize,
}

impl Transition {
    fn value(&self, power: f64) -> f64 {
        if self.denom <= 0. {
            return 0.;
        }
        apply_power(self.raw / self.denom, power)
    }
}

#[derive(Clone, Debug)]
struct Pending {
    before: f64,
    transition: usize,
    qty: f64,
    signed: f64,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Packet {
    transitions: Vec<Transition>,
    books: FxHashMap<Level, VecDeque<Pending>>,
    trades: FxHashMap<Level, VecDeque<Pending>>,
}

// Subtracting two displayed quantities can lose precision at the scale of
// the original level. Avoid amplifying those few ulps with power=0 or 0.5.
pub(super) fn consume_quantity(a: &mut f64, b: &mut f64, before: f64) {
    if (*a - *b).abs() <= 4. * f64::EPSILON * before {
        *a = 0.;
        *b = 0.;
    } else {
        let matched = a.min(*b);
        *a -= matched;
        *b -= matched;
    }
}

impl Packet {
    pub(super) fn clear(&mut self) {
        self.transitions.clear();
        self.books.clear();
        self.trades.clear();
    }

    // Match in base quantity. Recompute each original transition's signed
    // power on the residual, since f(x - y) can differ from f(x) - f(y).
    fn consume(
        queue: &mut VecDeque<Pending>,
        transitions: &mut [Transition],
        qty: &mut f64,
        before_qty: f64,
        power: f64,
    ) -> f64 {
        let mut correction = 0.;
        while *qty > 0. {
            let Some(part) = queue.front_mut() else { break };
            let event = &mut transitions[part.transition];
            let before = event.value(power);
            let original = part.qty;
            consume_quantity(&mut part.qty, qty, part.before.max(before_qty));
            let amount = part.signed * ((original - part.qty) / original);
            event.raw -= amount;
            part.signed -= amount;
            if part.qty == 0. {
                if amount != 0. {
                    event.outstanding -= 1;
                    if event.outstanding == 0 {
                        // Even a rounding residue counts as an event at power=0.
                        event.raw = event.fixed;
                    }
                }
                queue.pop_front();
            }
            correction += event.value(power) - before;
        }
        correction
    }

    pub(super) fn book(
        &mut self,
        removals: &[Removal],
        component: OfiComponent,
        delta: OfiDelta,
        denom: f64,
        power: f64,
        paired: Option<Level>,
    ) -> f64 {
        let fixed = if component == OfiComponent::Net {
            delta.add()
        } else {
            0.
        };
        let mut event = Transition {
            raw: delta.raw(component),
            fixed,
            denom,
            outstanding: 0,
        };
        let mut correction = 0.;
        for &removal in removals {
            let mut qty = removal.qty;
            let linked = Some(removal.level) == paired;
            if !linked && let Some(queue) = self.trades.get_mut(&removal.level) {
                correction += Self::consume(
                    queue,
                    &mut self.transitions,
                    &mut qty,
                    removal.before,
                    power,
                );
            }
            let signed = removal.selected(component) * (qty / removal.qty);
            event.raw -= removal.selected(component) - signed;
            if qty == 0. {
                continue;
            }
            event.outstanding += usize::from(signed != 0.);
            let part = Pending {
                before: removal.before,
                transition: self.transitions.len(),
                qty,
                signed,
            };
            // A TradeOrder's next callback is its own print. Give that
            // reduction priority over unrelated earlier same-price cancels.
            let queue = self.books.entry(removal.level).or_default();
            if linked {
                queue.push_front(part);
            } else {
                queue.push_back(part);
            }
        }
        if event.outstanding == 0 {
            event.raw = fixed;
        }
        let value = event.value(power);
        self.transitions.push(event);
        correction + value
    }

    pub(super) fn match_book(&mut self, level: Level, qty: &mut f64, power: f64) -> f64 {
        let Some(queue) = self.books.get_mut(&level) else {
            return 0.;
        };
        Self::consume(queue, &mut self.transitions, qty, 0., power)
    }

    pub(super) fn provisional(
        &mut self,
        level: Level,
        qty: f64,
        signed: f64,
        denom: f64,
        power: f64,
    ) -> f64 {
        let event = Transition {
            raw: signed,
            fixed: 0.,
            denom,
            outstanding: usize::from(signed != 0.),
        };
        let value = event.value(power);
        self.trades.entry(level).or_default().push_back(Pending {
            before: qty,
            transition: self.transitions.len(),
            qty,
            signed,
        });
        self.transitions.push(event);
        value
    }
}
