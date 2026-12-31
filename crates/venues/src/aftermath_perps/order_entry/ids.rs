//! Order identifiers: the venue's order ID, and its client order ID.
//!
//! The venue order ID is the book's `u128`, which the contract assigns when
//! an order rests and reports in `PostedOrder`. Cancels name it; nothing on
//! chain cancels by client order ID (the HTTP API's `clientOrderIdsToCancel`
//! is resolved to order IDs off chain). So an order can be cancelled only
//! once its ack has given the venue order ID.
//!
//! The venue's client order ID is an optional `u64` the sender chooses. The
//! adapter sets one on every order and uses it to match each `PostedOrder`
//! back to the request that placed it. It is not our internal order ID,
//! which venues never see.

use monte_core::{InternalOrderId, Side, VenueOrderId};
use std::collections::HashMap;

/// The book's ID for an order on `side` at raw `price`, given the book-wide
/// `counter` it was assigned. A smaller ID has higher priority on either
/// side: an ask's is `price << 64 | counter`, a bid's
/// `(price ^ u64::MAX) << 64 | counter`.
pub fn order_id(side: Side, price: u64, counter: u64) -> u128 {
    let high = match side {
        Side::Sell => price,
        Side::Buy => !price,
    };
    u128::from(high) << 64 | u128::from(counter)
}

/// The side an order rests on: the top bit of its ID, for any price below
/// 2^63, which is every price the contract takes.
pub fn order_side(order_id: u128) -> Side {
    if order_id >> 127 == 0 {
        Side::Sell
    } else {
        Side::Buy
    }
}

/// The raw limit price in an order ID.
pub fn order_price(order_id: u128) -> u64 {
    let high = (order_id >> 64) as u64;
    match order_side(order_id) {
        Side::Sell => high,
        Side::Buy => !high,
    }
}

/// The book-wide counter in an order ID: time priority within a price.
pub fn order_counter(order_id: u128) -> u64 {
    order_id as u64
}

/// The venue order ID as monte carries it: the `u128` in decimal, as the
/// venue's API and explorers show it.
pub fn venue_order_id(order_id: u128) -> VenueOrderId {
    VenueOrderId::new(order_id.to_string())
}

pub fn parse_venue_order_id(venue_order_id: &VenueOrderId) -> Option<u128> {
    venue_order_id.as_str().parse().ok()
}

/// The venue client order IDs of the orders this adapter has sent.
#[derive(Debug)]
pub struct ClientOrderIds {
    first: u64,
    next: u64,
    by_client_id: HashMap<u64, InternalOrderId>,
}

impl ClientOrderIds {
    /// IDs counting up from `first`. Seed it so that a restart does not
    /// repeat the IDs of orders an earlier run may still have resting, for
    /// example from the start time.
    pub fn starting_at(first: u64) -> Self {
        Self {
            first,
            next: first,
            by_client_id: HashMap::new(),
        }
    }

    /// Whether this adapter assigned `client_id`, whether or not the order
    /// has since ended and been forgotten.
    pub fn issued(&self, client_id: u64) -> bool {
        (self.first..self.next).contains(&client_id)
    }

    /// A client order ID for a new order.
    pub fn assign(&mut self, internal_order_id: &InternalOrderId) -> u64 {
        let client_id = self.next;
        self.next = self.next.wrapping_add(1);
        self.by_client_id
            .insert(client_id, internal_order_id.clone());
        client_id
    }

    /// Whose order a client order ID names, if it is one of ours.
    pub fn internal(&self, client_id: u64) -> Option<&InternalOrderId> {
        self.by_client_id.get(&client_id)
    }

    /// Drop an order that has ended.
    pub fn forget(&mut self, client_id: u64) {
        self.by_client_id.remove(&client_id);
    }

    pub fn len(&self) -> usize {
        self.by_client_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_client_id.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Order IDs the mainnet contract assigned, with the prices of the orders
    // that got them, from `PostedOrder` events and the transaction that
    // placed the ask (2026-12-09).
    const ASK_ID: u128 = 25_006_775_201_202_142_361_684_389_843;
    const ASK_PRICE: u64 = 1_355_620_000;
    const BID_ID: u128 = 340_282_366_896_131_282_014_603_258_344_864_329_682;

    #[test]
    fn an_ask_id_is_its_price_then_the_counter() {
        assert_eq!(order_side(ASK_ID), Side::Sell);
        assert_eq!(order_price(ASK_ID), ASK_PRICE);
        let counter = ASK_ID as u64;
        assert_eq!(order_id(Side::Sell, ASK_PRICE, counter), ASK_ID);
    }

    #[test]
    fn a_bid_id_holds_its_price_inverted() {
        assert_eq!(order_side(BID_ID), Side::Buy);
        let price = order_price(BID_ID);
        let counter = BID_ID as u64;
        assert_eq!(order_id(Side::Buy, price, counter), BID_ID);
        // On this market's 0.00001 tick, as every resting price is.
        assert_eq!(price % 10_000, 0);
        // The bid was priced below the ask. (It was not resting beside the
        // ask: the transaction that placed the ask canceled it.)
        assert!(price < ASK_PRICE);
    }

    #[test]
    fn a_better_price_or_an_earlier_order_has_the_smaller_id() {
        // Asks: lower price first, then lower counter.
        assert!(order_id(Side::Sell, 100, 9) < order_id(Side::Sell, 101, 1));
        assert!(order_id(Side::Sell, 100, 1) < order_id(Side::Sell, 100, 2));
        // Bids: higher price first, then lower counter.
        assert!(order_id(Side::Buy, 101, 9) < order_id(Side::Buy, 100, 1));
        assert!(order_id(Side::Buy, 100, 1) < order_id(Side::Buy, 100, 2));
        // Every ask sorts before every bid.
        assert!(
            order_id(Side::Sell, (1 << 63) - 1, u64::MAX) < order_id(Side::Buy, (1 << 63) - 1, 0)
        );
    }

    #[test]
    fn a_venue_order_id_is_the_decimal_u128() {
        let id = venue_order_id(ASK_ID);
        assert_eq!(id.as_str(), "25006775201202142361684389843");
        assert_eq!(parse_venue_order_id(&id), Some(ASK_ID));
        assert_eq!(parse_venue_order_id(&VenueOrderId::new("0xabc")), None);
        assert_eq!(parse_venue_order_id(&VenueOrderId::new("-1")), None);
    }

    #[test]
    fn each_order_gets_its_own_client_order_id() {
        let mut ids = ClientOrderIds::starting_at(1_000);
        let first = InternalOrderId::from("Strategy:s|Quoter:q|buy|1");
        let second = InternalOrderId::from("Strategy:s|Quoter:q|sell|1");
        assert_eq!(ids.assign(&first), 1_000);
        assert_eq!(ids.assign(&second), 1_001);
        assert_eq!(ids.internal(1_000), Some(&first));
        assert_eq!(ids.internal(1_001), Some(&second));
        // Someone else's order, or one from an earlier run.
        assert_eq!(ids.internal(999), None);
        ids.forget(1_000);
        assert_eq!(ids.internal(1_000), None);
        assert_eq!(ids.len(), 1);
    }

    #[test]
    fn client_order_ids_wrap_rather_than_overflow() {
        let mut ids = ClientOrderIds::starting_at(u64::MAX);
        let order = InternalOrderId::from("o");
        assert_eq!(ids.assign(&order), u64::MAX);
        assert_eq!(ids.assign(&order), 0);
    }
}
