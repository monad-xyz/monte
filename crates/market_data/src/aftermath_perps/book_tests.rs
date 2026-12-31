use monte_core::Side;

use super::book::*;
use super::events::*;

const MARKET: MarketId = MarketId([7; 32]);

fn ifixed(value: i128) -> IFixed {
    let mut bytes = [if value < 0 { 0xff } else { 0 }; 32];
    bytes[..16].copy_from_slice(&value.to_le_bytes());
    IFixed(bytes)
}

fn ask_id(price_raw: u64, counter: u64) -> u128 {
    u128::from(price_raw) << 64 | u128::from(counter)
}

fn bid_id(price_raw: u64, counter: u64) -> u128 {
    u128::from(!price_raw) << 64 | u128::from(counter)
}

fn posted(order_id: u128, size: u64) -> PostedOrder {
    PostedOrder {
        market: MARKET,
        account_id: 11,
        order_id,
        client_order_id: None,
        order_size: size,
        reduce_only: false,
        expiration_timestamp_ms: None,
        integrator_id: None,
        integrator_fee_rate: 0,
        mark_price: ifixed(0),
        book_price: None,
    }
}

fn canceled(order_id: u128, size: u64) -> CanceledOrder {
    CanceledOrder {
        market: MARKET,
        account_id: 11,
        size,
        order_id,
        client_order_id: None,
        cancelation_reason: 0,
        book_price: None,
    }
}

fn fill(order_id: u128, filled: u64, remaining: u64, canceled: u64) -> FilledMakerOrder {
    FilledMakerOrder {
        market: MARKET,
        maker_account_id: 11,
        taker_account_id: 22,
        order_id,
        client_order_id: None,
        filled_size: filled,
        remaining_size: remaining,
        canceled_size: canceled,
        cancelation_reason: None,
        pnl: ifixed(0),
        maker_fees: ifixed(-5),
        mark_price: ifixed(0),
        integrator_id: None,
        integrator_fee_paid_usd: ifixed(0),
    }
}

fn ctx() -> EventContext {
    EventContext {
        timestamp_ns: 1_796_789_000_000_000_000,
        checkpoint: 353_942_596,
        transaction_index: 4,
        event_index: 17,
        transaction_digest: "A9LhHMpfAG8bS5zksGcKWf2TYGqvpy6ACErrXgviwMY8".to_owned(),
    }
}

#[test]
fn ifixed_reads_signed_18_decimal_values() {
    assert_eq!(ifixed(2_500_000_000_000_000_000).to_f64(), 2.5);
    assert_eq!(ifixed(-2_500_000_000_000_000_000).to_f64(), -2.5);
    assert_eq!(ifixed(0).to_f64(), 0.0);
    assert!(ifixed(-1).is_negative());
    // Above 2^128: the high limbs count.
    let mut bytes = [0u8; 32];
    bytes[16] = 1;
    assert_eq!(IFixed(bytes).to_f64(), 2f64.powi(128) / 1e18);
}

#[test]
fn an_order_id_carries_side_price_and_priority() {
    let ask = ask_id(101_000_000_000, 9);
    assert_eq!(order_side(ask), Side::Sell);
    assert_eq!(order_price_raw(ask), 101_000_000_000);
    assert_eq!(order_counter(ask), 9);

    let bid = bid_id(99_000_000_000, 10);
    assert_eq!(order_side(bid), Side::Buy);
    assert_eq!(order_price_raw(bid), 99_000_000_000);
    assert_eq!(order_counter(bid), 10);

    // A smaller ID has priority on either side: a lower ask, a higher bid,
    // and at one price the earlier order.
    assert!(ask_id(100, 5) < ask_id(101, 1));
    assert!(bid_id(100, 5) < bid_id(99, 1));
    assert!(bid_id(100, 1) < bid_id(100, 2));
}

#[test]
fn posting_rests_an_order_and_adds_to_its_level() {
    let mut book = PerpsBook::new();
    book.apply_posted(&posted(ask_id(101_000_000_000, 1), 300));
    let applied = book.apply_posted(&posted(ask_id(101_000_000_000, 2), 200));

    assert_eq!(applied.anomaly, None);
    assert_eq!(applied.trade, None);
    let change = applied.change.unwrap();
    assert_eq!(change.side, Side::Sell);
    assert_eq!(change.price_raw, 101_000_000_000);
    assert_eq!((change.level_before, change.level_after), (300, 500));
    assert_eq!(change.order_after, 200);
    assert_eq!(book.order_count(), 2);
    assert_eq!(book.best(Side::Sell), Some((101_000_000_000, 500)));
    assert_eq!(book.best(Side::Buy), None);
}

#[test]
fn levels_list_best_first_on_each_side() {
    let mut book = PerpsBook::new();
    for (id, size) in [
        (ask_id(102, 1), 1),
        (ask_id(101, 2), 2),
        (bid_id(99, 3), 3),
        (bid_id(100, 4), 4),
        (bid_id(100, 5), 5),
    ] {
        book.apply_posted(&posted(id, size));
    }
    let asks: Vec<_> = book.levels(Side::Sell).collect();
    let bids: Vec<_> = book.levels(Side::Buy).collect();
    assert_eq!(asks, [(101, 2), (102, 1)]);
    assert_eq!(bids, [(100, 9), (99, 3)]);

    // Priority order: asks from the lowest, then bids from the highest, and
    // the earlier of two orders at one price first.
    let ids: Vec<_> = book.orders().iter().map(|order| order.order_id).collect();
    assert_eq!(
        ids,
        [
            ask_id(101, 2),
            ask_id(102, 1),
            bid_id(100, 4),
            bid_id(100, 5),
            bid_id(99, 3)
        ]
    );
}

#[test]
fn canceling_removes_the_order_and_empties_its_level() {
    let mut book = PerpsBook::new();
    let id = bid_id(99_000_000_000, 1);
    book.apply_posted(&posted(id, 400));

    let applied = book.apply_canceled(&canceled(id, 400));
    assert_eq!(applied.anomaly, None);
    let change = applied.change.unwrap();
    assert_eq!((change.level_before, change.level_after), (400, 0));
    assert_eq!(change.order_after, 0);
    assert_eq!(book.order_count(), 0);
    assert_eq!(book.best(Side::Buy), None);
}

#[test]
fn a_partial_fill_leaves_the_remainder_and_prints_the_trade() {
    let mut book = PerpsBook::new();
    let id = ask_id(101_000_000_000, 1);
    book.apply_posted(&posted(id, 500));

    let applied = book.apply_fill(&fill(id, 200, 300, 0));
    assert_eq!(applied.anomaly, None);
    let change = applied.change.unwrap();
    assert_eq!((change.level_before, change.level_after), (500, 300));
    assert_eq!(change.order_after, 300);
    assert_eq!(book.order(id).unwrap().size_raw, 300);

    // The taker lifted an ask, so the trade is a buy at the maker's price.
    let trade = applied.trade.unwrap();
    assert_eq!(trade.taker_side, Side::Buy);
    assert_eq!(trade.price_raw, 101_000_000_000);
    assert_eq!(trade.size_raw, 200);
    assert_eq!((trade.maker_account_id, trade.taker_account_id), (11, 22));
    assert!(trade.maker_fees.is_negative());
}

#[test]
fn a_fill_that_also_cancels_accounts_for_the_whole_order() {
    let mut book = PerpsBook::new();
    let id = bid_id(99_000_000_000, 1);
    book.apply_posted(&posted(id, 500));

    // 200 trade, 300 are removed by the match without trading.
    let applied = book.apply_fill(&fill(id, 200, 0, 300));
    assert_eq!(applied.anomaly, None);
    assert_eq!(applied.change.unwrap().order_after, 0);
    assert_eq!(applied.trade.unwrap().taker_side, Side::Sell);
    assert_eq!(book.order_count(), 0);
}

#[test]
fn an_event_for_an_unheld_order_moves_nothing_but_a_fill_still_prints() {
    let mut book = PerpsBook::new();
    let id = ask_id(101_000_000_000, 1);

    let applied = book.apply_canceled(&canceled(id, 400));
    assert_eq!(applied.change, None);
    assert_eq!(applied.trade, None);
    assert_eq!(
        applied.anomaly,
        Some(Anomaly::UnknownOrder { order_id: id })
    );

    let applied = book.apply_fill(&fill(id, 200, 200, 0));
    assert_eq!(applied.change, None);
    assert_eq!(applied.trade.unwrap().size_raw, 200);
    assert_eq!(
        applied.anomaly,
        Some(Anomaly::UnknownOrder { order_id: id })
    );
    assert_eq!(book.order_count(), 0);
}

#[test]
fn a_size_the_event_does_not_account_for_is_reported_and_the_event_wins() {
    let mut book = PerpsBook::new();
    let id = ask_id(101_000_000_000, 1);
    book.apply_posted(&posted(id, 500));

    let applied = book.apply_fill(&fill(id, 100, 300, 0));
    assert_eq!(
        applied.anomaly,
        Some(Anomaly::SizeMismatch {
            order_id: id,
            resting: 500,
            accounted: 400
        })
    );
    assert_eq!(book.order(id).unwrap().size_raw, 300);
    assert_eq!(book.level(Side::Sell, 101_000_000_000), 300);

    let applied = book.apply_canceled(&canceled(id, 250));
    assert_eq!(
        applied.anomaly,
        Some(Anomaly::SizeMismatch {
            order_id: id,
            resting: 300,
            accounted: 250
        })
    );
    assert_eq!(book.order_count(), 0);
    assert_eq!(book.best(Side::Sell), None);
}

#[test]
fn posting_a_resting_id_again_replaces_it() {
    let mut book = PerpsBook::new();
    let id = ask_id(101_000_000_000, 1);
    book.apply_posted(&posted(id, 500));

    let applied = book.apply_posted(&posted(id, 200));
    assert_eq!(applied.anomaly, Some(Anomaly::PostedTwice { order_id: id }));
    assert_eq!(book.order_count(), 1);
    assert_eq!(book.level(Side::Sell, 101_000_000_000), 200);
}

#[test]
fn a_seeded_order_behaves_as_a_posted_one() {
    let mut book = PerpsBook::new();
    let id = bid_id(99_000_000_000, 3);
    book.seed(id, 11, 400);
    assert_eq!(book.best(Side::Buy), Some((99_000_000_000, 400)));
    assert_eq!(book.apply_canceled(&canceled(id, 400)).anomaly, None);
}

#[test]
fn changes_and_trades_convert_to_feed_updates() {
    let mut book = PerpsBook::new();
    let id = ask_id(101_500_000_000, 42);
    book.apply_posted(&posted(ask_id(101_500_000_000, 41), 1_000_000_000));
    let change = book
        .apply_posted(&posted(id, 2_500_000_000))
        .change
        .unwrap();

    let update = change.to_feed(&ctx());
    assert_eq!(update.book_update.timestamp, ctx().timestamp_ns);
    assert_eq!(update.book_update.side, Side::Sell);
    assert_eq!(update.book_update.price, 101.5);
    assert_eq!(update.book_update.qty_before, 1.0);
    assert_eq!(update.book_update.qty_after, 3.5);
    assert_eq!(update.order_qty_after, 2.5);
    assert_eq!(update.order_id.to_string(), id.to_string());
    assert_eq!(update.queue_sequence, Some(42));
    let attrs = update.book_update.blockchain_attrs.unwrap();
    assert_eq!(attrs.block_number, 353_942_596);
    assert_eq!(attrs.transaction_index, Some(4));
    assert_eq!(attrs.log_index, 17);
    assert_eq!(
        attrs.transaction_hash.as_deref(),
        Some("A9LhHMpfAG8bS5zksGcKWf2TYGqvpy6ACErrXgviwMY8")
    );

    let trade = book
        .apply_fill(&fill(id, 500_000_000, 2_000_000_000, 0))
        .trade
        .unwrap()
        .to_feed(&ctx());
    assert_eq!(trade.side, Side::Buy);
    assert_eq!(trade.price, 101.5);
    assert_eq!(trade.size, 0.5);
}

#[test]
fn a_match_that_only_removes_an_order_prints_no_trade() {
    let mut book = PerpsBook::new();
    let id = ask_id(101_000_000_000, 1);
    book.apply_posted(&posted(id, 500));

    // Nothing trades; the match removes the whole order.
    let applied = book.apply_fill(&fill(id, 0, 0, 500));
    assert_eq!(applied.trade, None);
    assert_eq!(applied.anomaly, None);
    let change = applied.change.unwrap();
    assert_eq!((change.level_before, change.level_after), (500, 0));
    assert_eq!(change.order_after, 0);
    assert_eq!(book.order_count(), 0);

    // The same event for an order the book does not hold prints nothing
    // either.
    let applied = book.apply_fill(&fill(id, 0, 0, 500));
    assert_eq!(applied.trade, None);
    assert_eq!(applied.change, None);
    assert_eq!(
        applied.anomaly,
        Some(Anomaly::UnknownOrder { order_id: id })
    );
}

#[test]
fn seeding_an_order_twice_counts_its_size_once() {
    let mut book = PerpsBook::new();
    let first = bid_id(99_000_000_000, 3);
    let second = bid_id(99_000_000_000, 4);
    // A snapshot read that repeats a page seeds the same orders again.
    for _ in 0..2 {
        book.seed(first, 11, 400);
        book.seed(second, 12, 100);
    }
    assert_eq!(book.order_count(), 2);
    assert_eq!(book.best(Side::Buy), Some((99_000_000_000, 500)));

    // A later read of the same order with another size replaces it.
    book.seed(first, 11, 250);
    assert_eq!(book.level(Side::Buy, 99_000_000_000), 350);
    assert_eq!(book.order(first).unwrap().size_raw, 250);

    // A zero size rests nothing, and clears what was there.
    book.seed(second, 12, 0);
    assert_eq!(book.order_count(), 1);
    assert_eq!(book.level(Side::Buy, 99_000_000_000), 250);
}

#[test]
fn posting_a_zero_size_order_rests_nothing() {
    let mut book = PerpsBook::new();
    let applied = book.apply_posted(&posted(ask_id(101_000_000_000, 1), 0));
    assert_eq!(applied, Applied::default());
    assert_eq!(book.order_count(), 0);
    assert_eq!(book.best(Side::Sell), None);
}

/// Decodes a captured `FilledMakerOrders` event's BCS contents.
fn captured_maker_fills(hex_text: &str) -> FilledMakerOrders {
    let event_type = format!("{EVENTS_MODULE}::FilledMakerOrders");
    let contents = hex::decode(hex_text).expect("test vectors are hex");
    match decode_event(&event_type, &contents) {
        Ok(Some(PerpsEvent::FilledMakerOrders(fills))) => fills,
        other => panic!("not a FilledMakerOrders event: {other:?}"),
    }
}

/// A taker action that meets only its own account's resting order: the
/// venue removes that order with a `FilledMakerOrders` entry that trades
/// nothing (cancelation reason 6) and emits no `CanceledOrder`. Captured
/// from mainnet transaction `5pWDk2XG36vmziNid67Vzidu5ZMRAzApKU6TME7SshYJ`
/// (checkpoint 353962507), whose only book event this is. Expected values
/// were read from the service's JSON rendering of the same event.
#[test]
fn a_match_against_the_takers_own_order_removes_it_without_a_trade() {
    let fills = captured_maker_fills(
        "011b1ce878827314011ed1081431de037eb620b5eb18532f08a77c8226fe33b91aa208000000000000a2080000000000006a9f780000000000c09520c50a0000000000000000000000000000000000000000d09c3620000000000106000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000004c09685e6ef57a8102000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001407430c50a000000",
    );
    assert_eq!(fills.fills.len(), 1);
    assert_eq!(fills.book_price, Some(46_257_960_000));
    let removal = &fills.fills[0];
    let order_id = 853_289_564_878_056_832_337_190_625_130;
    assert_eq!(removal.order_id, order_id);
    assert_eq!(removal.maker_account_id, removal.taker_account_id);
    assert_eq!(
        (
            removal.filled_size,
            removal.remaining_size,
            removal.canceled_size
        ),
        (0, 0, 540_450_000)
    );
    assert_eq!(removal.cancelation_reason, Some(6));
    assert_eq!(order_side(order_id), Side::Sell);
    assert_eq!(order_price_raw(order_id), 46_256_920_000);

    // The removed order was the best ask; a worse ask (built, not captured)
    // rests behind it.
    let mut book = PerpsBook::new();
    book.seed(order_id, removal.maker_account_id, 540_450_000);
    let behind = ask_id(46_300_000_000, 1);
    book.seed(behind, 11, 100);
    assert_eq!(book.best(Side::Sell), Some((46_256_920_000, 540_450_000)));

    let applied = book.apply_fill(removal);
    assert_eq!(applied.trade, None);
    assert_eq!(applied.anomaly, None);
    let change = applied.change.expect("the removal is a book change");
    assert_eq!(change.order_id, order_id);
    assert_eq!(change.order_after, 0);
    assert_eq!((change.level_before, change.level_after), (540_450_000, 0));
    assert_eq!(book.order(order_id), None);
    assert_eq!(book.best(Side::Sell), Some((46_300_000_000, 100)));
}

/// A match meets an expired resting order before a live one at the same
/// price: the expired order leaves with an entry that trades nothing
/// (cancelation reason 5) and the live one fills. Captured from mainnet
/// transaction `DRs9cvrh9d8f4uWXq9MK3EygEvPJp98dXcnHvG4oSViS` (checkpoint
/// 353964150); expected values from the service's JSON rendering.
#[test]
fn an_expired_order_met_by_a_match_leaves_without_a_trade() {
    let fills = captured_maker_fills(
        "02057643bb31a32339169e16671b43178df4a727d1bb18f1cd269ab33126d0eeafa2080000000000003101000000000000dbe3e70100000000e0e2d16a000000000000000000000000000000000000000000800cd0d90f0000000105000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000009200b34bc005da18000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000057643bb31a32339169e16671b43178df4a727d1bb18f1cd269ab33126d0eeaf35010000000000003101000000000000e7e3e70100000000e0e2d16a000000000050d6117f02000000000000000000000000000000000000000039a4003da0fe9effffffffffffffffffffffffffffffffffffffffffffffffffd0c381233496fcffffffffffffffffffffffffffffffffffffffffffffffffff9200b34bc005da180000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000130a6d26a00000000",
    );
    assert_eq!(fills.book_price, Some(1_792_190_000));
    let [expired, traded] = fills.fills.as_slice() else {
        panic!("two maker entries");
    };
    let expired_id = 33_059_147_924_257_835_833_130_214_363;
    let traded_id = 33_059_147_924_257_835_833_130_214_375;
    assert_eq!(
        (
            expired.order_id,
            expired.filled_size,
            expired.remaining_size,
            expired.canceled_size,
            expired.cancelation_reason
        ),
        (expired_id, 0, 0, 68_078_800_000, Some(5))
    );
    assert_ne!(expired.maker_account_id, expired.taker_account_id);
    assert_eq!(
        (
            traded.order_id,
            traded.filled_size,
            traded.remaining_size,
            traded.canceled_size,
            traded.cancelation_reason
        ),
        (traded_id, 10_721_810_000, 0, 0, None)
    );
    let price = 1_792_140_000;
    assert_eq!(order_price_raw(expired_id), price);
    assert_eq!(order_price_raw(traded_id), price);

    let mut book = PerpsBook::new();
    book.seed(expired_id, expired.maker_account_id, 68_078_800_000);
    book.seed(traded_id, traded.maker_account_id, 10_721_810_000);
    assert_eq!(book.level(Side::Sell, price), 78_800_610_000);

    let applied = book.apply_fill(expired);
    assert_eq!(applied.trade, None);
    assert_eq!(applied.anomaly, None);
    let change = applied.change.expect("the removal is a book change");
    assert_eq!(
        (change.level_before, change.level_after, change.order_after),
        (78_800_610_000, 10_721_810_000, 0)
    );

    let applied = book.apply_fill(traded);
    assert_eq!(applied.anomaly, None);
    let trade = applied.trade.expect("a fill that trades prints");
    assert_eq!(
        (trade.order_id, trade.taker_side, trade.size_raw),
        (traded_id, Side::Buy, 10_721_810_000)
    );
    assert_eq!(book.order_count(), 0);
    assert_eq!(book.best(Side::Sell), None);
}
