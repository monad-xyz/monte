//! Removing stale orders from an order-by-order recorder's own book.
//!
//! Every consumer's feed removes the orders a trade or a newly resting order
//! proves stale (`Feed::remove_stale_orders`). A recorder applies the same rule
//! to the book it snapshots and checkpoints, through `OrderKeyedBook`, so a
//! snapshot never brings back an order its consumers removed. Nothing is
//! published for a removal: consumers work it out from the same updates.
use monte_engine::MarketDataUpdate;
use monte_feed::{CrossingEvidence, OrderKeyedBook, remove_orders_crossed_by};

/// Remove every order `updates` prove stale, logging each removal. Call it
/// once the event that produced `updates` has been applied, so the event's own
/// order is in the book and evidence from it cannot remove it.
pub(crate) fn remove_stale_orders(
    book: &mut impl OrderKeyedBook,
    instrument: &str,
    updates: &[MarketDataUpdate],
) -> usize {
    let mut removed = 0;
    for evidence in updates
        .iter()
        .flat_map(MarketDataUpdate::crossing_evidence)
        .flatten()
    {
        let count = remove_orders_crossed_by(book, evidence);
        log_stale_order_removal(instrument, count, evidence);
        removed += count;
    }
    removed
}

/// Report a removal on the recorder's log, where an operator can see a
/// missed update that a consumer's strategy log would also show.
pub(crate) fn log_stale_order_removal(instrument: &str, count: usize, evidence: CrossingEvidence) {
    if count > 0 {
        eprintln!(
            "{instrument}: removed {count} stale order{} crossed by {evidence}",
            if count == 1 { "" } else { "s" }
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use monte_core::Side;
    use monte_feed::{BookUpdate, OrderBookUpdate, TradeUpdate};
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Book(BTreeMap<&'static str, (Side, f64)>);

    impl OrderKeyedBook for Book {
        type OrderKey = &'static str;

        fn resting_orders(&self) -> impl Iterator<Item = (&&'static str, Side, f64)> {
            self.0
                .iter()
                .map(|(key, (side, price))| (key, *side, *price))
        }

        fn remove_stale_order(&mut self, key: &&'static str) {
            self.0.remove(key);
        }
    }

    fn book() -> Book {
        Book(BTreeMap::from([
            ("stale bid", (Side::Buy, 0.0215)),
            ("bid", (Side::Buy, 0.0212)),
            ("stale ask", (Side::Sell, 0.0211)),
            ("ask", (Side::Sell, 0.0214)),
        ]))
    }

    /// A trade proves both sides; the orders at its own price stay.
    #[test]
    fn a_trade_removes_the_orders_crossing_it_on_both_sides() {
        let mut book = book();
        let trade = MarketDataUpdate::trade_update(
            "KURU2.MONUSDC",
            TradeUpdate::new(1, Side::Sell, 0.0213, 1.0),
        );

        assert_eq!(remove_stale_orders(&mut book, "KURU2.MONUSDC", &[trade]), 2);
        assert_eq!(book.0.keys().copied().collect::<Vec<_>>(), ["ask", "bid"]);
    }

    /// A newly resting order proves only the other side, and a cancel
    /// proves nothing.
    #[test]
    fn a_resting_order_removes_only_the_other_side_and_a_cancel_nothing() {
        let order = |qty: f64| {
            MarketDataUpdate::crystal_order_update(
                "CRYSTAL.MONUSDC",
                monte_engine::CrystalSourceEventType::OrderPlaced,
                OrderBookUpdate::new(BookUpdate::new(1, Side::Sell, 0.0213, 0.0, qty), "a9", qty),
            )
        };
        let mut book = book();

        assert_eq!(
            remove_stale_orders(&mut book, "CRYSTAL.MONUSDC", &[order(0.0)]),
            0
        );
        assert_eq!(
            remove_stale_orders(&mut book, "CRYSTAL.MONUSDC", &[order(5.0)]),
            1
        );
        assert_eq!(
            book.0.keys().copied().collect::<Vec<_>>(),
            ["ask", "bid", "stale ask"]
        );
    }
}
