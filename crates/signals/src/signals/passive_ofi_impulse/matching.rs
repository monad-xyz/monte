//! Same-packet trade matching for PassiveOFIImpulse. Both arrival orders
//! publish immediately and revise only the affected transitions on a match.
use super::{OfiComponent, OfiDelta, Side, apply_power};
use rustc_hash::FxHashMap;
use std::collections::hash_map::Entry;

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
    level: Level,
    linked: bool,
    next: usize,
    before: f64,
    transition: usize,
    qty: f64,
    signed: f64,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Packet {
    transitions: Vec<Transition>,
    books: PendingLevels,
    trades: PendingLevels,
}

// Append in callback order. Most packets have only one kind of update, so
// build price queues only when an opposite update actually needs a match.
// Indices into one reusable buffer avoid allocating a deque per price.
#[derive(Clone, Debug, Default)]
struct PendingLevels {
    parts: Vec<Pending>,
    indexed: usize,
    queues: FxHashMap<Level, Queue>,
}

#[derive(Clone, Debug)]
struct Queue {
    head: usize,
    tail: usize,
}

const END: usize = usize::MAX;

impl PendingLevels {
    fn clear(&mut self) {
        self.parts.clear();
        self.indexed = 0;
        self.queues.clear();
    }

    fn index_new(&mut self) {
        for i in self.indexed..self.parts.len() {
            match self.queues.entry(self.parts[i].level) {
                Entry::Vacant(slot) => {
                    slot.insert(Queue { head: i, tail: i });
                }
                Entry::Occupied(mut slot) => {
                    let q = slot.get_mut();
                    if self.parts[i].linked {
                        self.parts[i].next = q.head;
                        q.head = i;
                    } else {
                        self.parts[q.tail].next = i;
                        q.tail = i;
                    }
                }
            }
        }
        self.indexed = self.parts.len();
    }

    fn consume(
        &mut self,
        level: Level,
        transitions: &mut [Transition],
        qty: &mut f64,
        before: f64,
        power: f64,
    ) -> f64 {
        if self.parts.is_empty() || *qty == 0. {
            return 0.;
        }
        let mut correction = 0.;
        // A TradeOrder delivers its print immediately after its reduction.
        // Handle that pair directly, keeping any dust at the front of its queue.
        if self.indexed < self.parts.len()
            && let Some(last) = self.parts.last_mut()
            && last.linked
            && last.level == level
        {
            correction = last.consume(transitions, qty, before, power);
            if last.qty == 0. {
                self.parts.pop();
            }
            if *qty == 0. {
                return correction;
            }
        }
        self.index_new();
        if let Some(q) = self.queues.get_mut(&level) {
            while *qty > 0. {
                let part = &mut self.parts[q.head];
                correction += part.consume(transitions, qty, before, power);
                if part.qty > 0. {
                    break;
                }
                if part.next == END {
                    self.queues.remove(&level);
                    break;
                }
                q.head = part.next;
            }
        }
        correction
    }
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

impl Pending {
    // Recompute the original transition's signed power on the residual.
    fn consume(
        &mut self,
        transitions: &mut [Transition],
        qty: &mut f64,
        before_qty: f64,
        power: f64,
    ) -> f64 {
        let event = &mut transitions[self.transition];
        let before = event.value(power);
        let original = self.qty;
        consume_quantity(&mut self.qty, qty, self.before.max(before_qty));
        let amount = self.signed * ((original - self.qty) / original);
        event.raw -= amount;
        self.signed -= amount;
        if self.qty == 0. && amount != 0. {
            event.outstanding -= 1;
            if event.outstanding == 0 {
                // Even a rounding residue counts as an event at power=0.
                event.raw = event.fixed;
            }
        }

        event.value(power) - before
    }
}

impl Packet {
    pub(super) fn clear(&mut self) {
        self.transitions.clear();
        self.books.clear();
        self.trades.clear();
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
            let mut signed = removal.selected(component);
            if !linked && !self.trades.parts.is_empty() {
                correction += self.trades.consume(
                    removal.level,
                    &mut self.transitions,
                    &mut qty,
                    removal.before,
                    power,
                );
                let residual = signed * (qty / removal.qty);
                event.raw -= signed - residual;
                signed = residual;
            }
            if qty == 0. {
                continue;
            }
            event.outstanding += usize::from(signed != 0.);
            self.books.parts.push(Pending {
                level: removal.level,
                linked,
                next: END,
                before: removal.before,
                transition: self.transitions.len(),
                qty,
                signed,
            });
        }
        if event.outstanding == 0 {
            event.raw = fixed;
        }
        let value = event.value(power);
        self.transitions.push(event);
        correction + value
    }

    pub(super) fn match_book(&mut self, level: Level, qty: &mut f64, power: f64) -> f64 {
        self.books
            .consume(level, &mut self.transitions, qty, 0., power)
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
        self.trades.parts.push(Pending {
            level,
            linked: false,
            next: END,
            before: qty,
            transition: self.transitions.len(),
            qty,
            signed,
        });
        self.transitions.push(event);
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::VecDeque;

    proptest! {
        // Compare lazy indexing and direct paired fills against eager per-price
        // queues, including partial matches, new entries after a drain and resets.
        #[test]
        fn matching_preserves_queue_order(
            operations in prop::collection::vec((0u8..12, 0u8..4, 1u8..8), 1..128)
        ) {
            let mut pending = PendingLevels::default();
            let mut events = Vec::new();
            let mut expected = FxHashMap::<Level, VecDeque<(usize, f64)>>::default();
            for (op, price, size) in operations {
                let level = Level::new(Side::Sell, f64::from(price) + 1.);
                let mut qty = f64::from(size);
                if op == 0 {
                    pending.clear();
                    events.clear();
                    expected.clear();
                } else if op <= 6 {
                    let linked = op >= 5;
                    let index = events.len();
                    let queue = expected.entry(level).or_default();
                    if linked {
                        queue.push_front((index, qty));
                    } else {
                        queue.push_back((index, qty));
                    }
                    // A distinct weight makes the order of consumption observable.
                    let signed = qty * (index + 1) as f64;
                    events.push(Transition { raw: signed, fixed: 0., denom: 1., outstanding: 1 });
                    pending.parts.push(Pending {
                        level, linked, next: END, before: qty, transition: index, qty, signed,
                    });
                } else {
                    let mut remaining = qty;
                    let mut correction = 0.;
                    let queue = expected.entry(level).or_default();
                    while remaining > 0. {
                        let Some((index, available)) = queue.front_mut() else { break; };
                        let matched = remaining.min(*available);
                        correction -= matched * (*index + 1) as f64;
                        remaining -= matched;
                        *available -= matched;
                        if *available == 0. { queue.pop_front(); }
                    }
                    let actual = pending.consume(level, &mut events, &mut qty, 0., 1.);
                    prop_assert_eq!(qty, remaining);
                    prop_assert!((actual - correction).abs() < 1e-9);
                }
            }
        }
    }
}
