//! Which of the account's order slots this process may place into.
//!
//! A KURU2 account rests at most [`MAX_SLOTS`] orders per market, each in a
//! reusable slot. Orders here are placed and cancelled by slot, so the venue
//! picks the slot, and must never reuse one while either could still be true:
//!
//! - an order we placed there may still rest (a replace would cancel it);
//! - a transaction naming the slot has not settled (a delayed cancel would
//!   cancel the slot's next occupant).
//!
//! A slot is freed when its order is seen leaving the book: in one of our
//! receipts (cancel, post-only skip, fill on arrival), or in market data (a
//! passive fill or a cancel from elsewhere), and only once no transaction that
//! names it is still in flight.

pub const MAX_SLOTS: u8 = 62;

/// Snapshot of one slot's local state, for in-run reconciliation against chain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotState {
    /// The order resting here as far as we know.
    pub order_id: Option<u64>,
    /// Sent transactions that name this slot and have not settled.
    pub in_flight: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Slot {
    /// The order resting here as far as we know.
    order_id: Option<u64>,
    /// Sent transactions that name this slot and have not settled.
    in_flight: u32,
}

impl Slot {
    fn is_free(&self) -> bool {
        self.order_id.is_none() && self.in_flight == 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotBook {
    slots: [Slot; MAX_SLOTS as usize],
}

impl Default for SlotBook {
    fn default() -> Self {
        Self {
            slots: [Slot::default(); MAX_SLOTS as usize],
        }
    }
}

impl SlotBook {
    /// A book whose slots already hold `occupants`, as `(slot, order_id)`, for
    /// orders resting from before this process started.
    pub fn with_occupants(occupants: &[(u8, u64)]) -> Self {
        let mut book = Self::default();
        for (slot, order_id) in occupants {
            if let Some(entry) = book.slots.get_mut(usize::from(*slot)) {
                entry.order_id = Some(*order_id);
            }
        }
        book
    }

    /// Claim the lowest free slot for a placement.
    pub fn reserve_for_place(&mut self) -> Option<u8> {
        let index = self.slots.iter().position(Slot::is_free)?;
        self.slots[index].in_flight += 1;
        Some(index as u8)
    }

    /// Claim the slot holding `order_id` for a cancel. `None` when no slot
    /// holds it, which means the order has already left the book.
    pub fn reserve_for_cancel(&mut self, order_id: u64) -> Option<u8> {
        let index = self
            .slots
            .iter()
            .position(|slot| slot.order_id == Some(order_id))?;
        self.slots[index].in_flight += 1;
        Some(index as u8)
    }

    /// Count one more unsettled leg naming `slot`, already reserved: an
    /// in-place replace names it as both a cancel and a placement.
    pub fn reserve_again(&mut self, slot: u8) {
        if let Some(entry) = self.slots.get_mut(usize::from(slot)) {
            entry.in_flight += 1;
        }
    }

    /// A transaction naming `slot` has settled, landed or not.
    pub fn settle(&mut self, slot: u8) {
        if let Some(entry) = self.slots.get_mut(usize::from(slot)) {
            entry.in_flight = entry.in_flight.saturating_sub(1);
        }
    }

    /// `order_id` now rests in `slot`.
    pub fn rested(&mut self, slot: u8, order_id: u64) {
        if let Some(entry) = self.slots.get_mut(usize::from(slot)) {
            entry.order_id = Some(order_id);
        }
    }

    /// `order_id` left the book, wherever it rested.
    pub fn gone(&mut self, order_id: u64) {
        for slot in &mut self.slots {
            if slot.order_id == Some(order_id) {
                slot.order_id = None;
            }
        }
    }

    pub fn free_count(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_free()).count()
    }

    pub fn order_in(&self, slot: u8) -> Option<u64> {
        self.slots
            .get(usize::from(slot))
            .and_then(|entry| entry.order_id)
    }

    /// The slot currently holding `order_id`, if any.
    pub fn slot_of(&self, order_id: u64) -> Option<u8> {
        self.slots
            .iter()
            .position(|slot| slot.order_id == Some(order_id))
            .map(|index| index as u8)
    }

    pub fn snapshot(&self) -> [SlotState; MAX_SLOTS as usize] {
        std::array::from_fn(|index| {
            let slot = self.slots[index];
            SlotState {
                order_id: slot.order_id,
                in_flight: slot.in_flight,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_is_reused_only_after_its_order_is_gone_and_its_sends_settle() {
        let mut book = SlotBook::default();
        let slot = book.reserve_for_place().unwrap();
        assert_eq!(slot, 0);
        // The placement is in flight: the next order takes another slot.
        assert_eq!(book.reserve_for_place(), Some(1));
        book.settle(1);

        book.rested(slot, 7);
        book.settle(slot);
        assert_eq!(book.reserve_for_cancel(7), Some(0));
        // The order fills while its cancel is in flight: still not free.
        book.gone(7);
        assert_eq!(book.reserve_for_place(), Some(1));
        book.settle(1);
        book.settle(slot);
        assert_eq!(book.reserve_for_place(), Some(0));
    }

    #[test]
    fn a_cancel_of_an_order_no_slot_holds_finds_nothing() {
        let mut book = SlotBook::with_occupants(&[(5, 70)]);
        assert_eq!(book.reserve_for_cancel(71), None);
        assert_eq!(book.reserve_for_cancel(70), Some(5));
        assert_eq!(book.free_count(), usize::from(MAX_SLOTS) - 1);
    }

    #[test]
    fn a_full_book_has_no_slot_to_place_into() {
        let mut book = SlotBook::default();
        for _ in 0..MAX_SLOTS {
            assert!(book.reserve_for_place().is_some());
        }
        assert_eq!(book.reserve_for_place(), None);
    }

    #[test]
    fn slot_of_and_snapshot_report_occupants_and_in_flight_counts() {
        let mut book = SlotBook::with_occupants(&[(3, 42)]);
        assert_eq!(book.slot_of(42), Some(3));
        assert_eq!(book.slot_of(99), None);
        let reserved = book.reserve_for_place().unwrap();
        assert_eq!(reserved, 0);

        let snap = book.snapshot();
        assert_eq!(
            snap[0],
            SlotState {
                order_id: None,
                in_flight: 1,
            }
        );
        assert_eq!(
            snap[3],
            SlotState {
                order_id: Some(42),
                in_flight: 0,
            }
        );
    }

    #[test]
    fn reserve_again_keeps_slot_reserved_until_both_replace_legs_settle() {
        let mut book = SlotBook::default();
        let slot = book.reserve_for_place().unwrap();
        assert_eq!(slot, 0);
        book.rested(slot, 10);
        book.settle(slot);

        // In-place replace reserves the slot once for cancel and once for place.
        assert_eq!(book.reserve_for_cancel(10), Some(0));
        book.reserve_again(0);
        assert_eq!(book.snapshot()[0].in_flight, 2);
        assert_eq!(book.free_count(), usize::from(MAX_SLOTS) - 1);

        // First leg settles and order leaves book: second leg is still in flight.
        book.gone(10);
        book.settle(0);
        assert_eq!(book.snapshot()[0].in_flight, 1);
        assert_eq!(book.free_count(), usize::from(MAX_SLOTS) - 1);
        assert_eq!(book.reserve_for_place(), Some(1));
        book.settle(1);

        // Only after the second leg settles does slot 0 become free again.
        book.settle(0);
        assert_eq!(book.snapshot()[0].in_flight, 0);
        assert_eq!(book.free_count(), usize::from(MAX_SLOTS));
        assert_eq!(book.reserve_for_place(), Some(0));
    }
}
