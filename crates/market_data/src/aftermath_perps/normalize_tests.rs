use monte_core::{InstrumentId, Side};
use monte_engine::{
    AddOrderUpdate, AftermathPerpsSourceEventType, CancelOrderUpdate, MarketDataUpdate,
    MarketDataUpdatePayload, OrderUpdate, PublicTradeUpdate, SourceEventType, SourceExchange,
    TradeOrderUpdate,
};
use monte_feed::{BlockchainAttrs, BookOrder, Feed, FeedBookLevel};

use super::super::book::{Anomaly, Applied, EventContext, OrderChange, PerpsBook, Trade};
use super::super::events::{
    CanceledOrder, FilledMakerOrder, FilledMakerOrders, IFixed, MarketId, PostedOrder,
};
use super::*;

const MARKET: MarketId = MarketId([7; 32]);
const INSTRUMENT: &str = "AFPERPS.BTCUSDCP";
const MAKER: u64 = 11;
const TAKER: u64 = 22;
/// One base unit, or one quote unit of price, in raw 9-decimal units.
const ONE: u64 = 1_000_000_000;
/// A maker rebate of half a basis point of quote, as an 18-decimal value.
const REBATE_RAW: i128 = -50_000_000_000_000;

fn instrument() -> InstrumentId {
    InstrumentId::from(INSTRUMENT)
}

/// A raw 9-decimal price or size in units, computed apart from the code
/// under test.
fn units(raw: u64) -> f64 {
    raw as f64 / 1e9
}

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
        account_id: MAKER,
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
        account_id: MAKER,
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
        maker_account_id: MAKER,
        taker_account_id: TAKER,
        order_id,
        client_order_id: None,
        filled_size: filled,
        remaining_size: remaining,
        canceled_size: canceled,
        cancelation_reason: None,
        pnl: ifixed(0),
        maker_fees: ifixed(REBATE_RAW),
        mark_price: ifixed(0),
        integrator_id: None,
        integrator_fee_paid_usd: ifixed(0),
    }
}

fn ctx() -> EventContext {
    ctx_at(17)
}

fn ctx_at(event_index: u64) -> EventContext {
    EventContext {
        timestamp_ns: 1_796_789_000_000_000_000,
        checkpoint: 353_942_596,
        transaction_index: 4,
        event_index,
        transaction_digest: "A9LhHMpfAG8bS5zksGcKWf2TYGqvpy6ACErrXgviwMY8".to_owned(),
    }
}

fn attrs(event_index: u64) -> BlockchainAttrs {
    let ctx = ctx_at(event_index);
    BlockchainAttrs::new(ctx.checkpoint, ctx.transaction_index, ctx.event_index)
        .with_transaction_hash(ctx.transaction_digest)
}

fn event_type(update: &MarketDataUpdate) -> AftermathPerpsSourceEventType {
    match update.header.source_event_type {
        SourceEventType::AftermathPerps(event_type) => event_type,
        ref other => panic!("not an Aftermath Perps event: {other:?}"),
    }
}

#[test]
fn a_posted_order_is_an_add_at_its_place_in_the_queue() {
    let mut book = PerpsBook::new();
    let earlier = ask_id(100 * ONE, 5);
    book.seed(earlier, MAKER, ONE);
    let order_id = ask_id(100 * ONE, 9);
    let applied = book.apply_posted(&posted(order_id, 2 * ONE));

    let update = posted_order(&instrument(), &ctx(), &applied).unwrap();
    assert_eq!(update.header.instrument, instrument());
    assert_eq!(
        update.header.source_exchange,
        SourceExchange::AftermathPerps
    );
    assert_eq!(update.timestamp(), ctx().timestamp_ns);
    assert_eq!(
        event_type(&update),
        AftermathPerpsSourceEventType::OrderPosted
    );
    assert!(matches!(
        update.payload,
        MarketDataUpdatePayload::Order(OrderUpdate::Add(AddOrderUpdate::BookUpdate(_)))
    ));
    let order = update.as_order_book_update().unwrap();
    assert_eq!(order.order_id.to_string(), order_id.to_string());
    assert_eq!(order.order_qty_after, units(2 * ONE));
    // The counter in the ID is the order's time priority at its price.
    assert_eq!(order.queue_sequence, Some(9));
    assert_eq!(order.book_update.side, Side::Sell);
    assert_eq!(order.book_update.price, units(100 * ONE));
    assert_eq!(order.book_update.qty_before, units(ONE));
    assert_eq!(order.book_update.qty_after, units(3 * ONE));
    assert_eq!(order.book_update.timestamp, ctx().timestamp_ns);
    assert_eq!(order.book_update.blockchain_attrs, Some(attrs(17)));
    assert!(update.as_trade_update().is_none());
}

#[test]
fn a_bid_keeps_its_side_and_price() {
    let mut book = PerpsBook::new();
    let order_id = bid_id(99 * ONE, 3);
    let applied = book.apply_posted(&posted(order_id, ONE));
    let update = posted_order(&instrument(), &ctx(), &applied).unwrap();
    let order = update.as_order_book_update().unwrap();
    assert_eq!(order.book_update.side, Side::Buy);
    assert_eq!(order.book_update.price, units(99 * ONE));
    assert_eq!(order.order_id.to_string(), order_id.to_string());
}

/// A post of no size rests nothing, whether the book reports a change that
/// leaves the order with nothing or no change at all.
#[test]
fn a_post_of_no_size_is_nothing() {
    let mut book = PerpsBook::new();
    let applied = book.apply_posted(&posted(ask_id(100 * ONE, 1), 0));
    assert_eq!(posted_order(&instrument(), &ctx(), &applied), None);
    assert_eq!(
        posted_order(&instrument(), &ctx(), &Applied::default()),
        None
    );
}

#[test]
fn a_canceled_order_is_a_cancel() {
    let mut book = PerpsBook::new();
    let order_id = bid_id(99 * ONE, 3);
    book.seed(order_id, MAKER, 2 * ONE);
    book.seed(bid_id(99 * ONE, 4), MAKER, ONE);
    let applied = book.apply_canceled(&canceled(order_id, 2 * ONE));

    let update = canceled_order(&instrument(), &ctx(), &applied).unwrap();
    assert_eq!(
        event_type(&update),
        AftermathPerpsSourceEventType::OrderCanceled
    );
    assert!(matches!(
        update.payload,
        MarketDataUpdatePayload::Order(OrderUpdate::Cancel(CancelOrderUpdate::BookUpdate(_)))
    ));
    let order = update.as_order_book_update().unwrap();
    assert_eq!(order.order_id.to_string(), order_id.to_string());
    assert_eq!(order.order_qty_after, 0.0);
    assert_eq!(order.book_update.side, Side::Buy);
    assert_eq!(order.book_update.qty_before, units(3 * ONE));
    assert_eq!(order.book_update.qty_after, units(ONE));
    assert_eq!(order.book_update.blockchain_attrs, Some(attrs(17)));
}

#[test]
fn a_cancel_of_an_order_the_book_does_not_hold_is_nothing() {
    let mut book = PerpsBook::new();
    let applied = book.apply_canceled(&canceled(ask_id(100 * ONE, 1), ONE));
    assert!(matches!(
        applied.anomaly,
        Some(Anomaly::UnknownOrder { .. })
    ));
    assert_eq!(canceled_order(&instrument(), &ctx(), &applied), None);
}

#[test]
fn a_partial_fill_carries_its_book_change_and_its_trade() {
    let mut book = PerpsBook::new();
    let order_id = ask_id(100 * ONE, 7);
    book.seed(order_id, MAKER, 3 * ONE);
    book.seed(ask_id(100 * ONE, 8), MAKER, ONE);
    let applied = book.apply_fill(&fill(order_id, ONE, 2 * ONE, 0));

    let update = maker_fill(&instrument(), &ctx(), 4, &applied).unwrap();
    assert_eq!(
        event_type(&update),
        AftermathPerpsSourceEventType::MakerOrderFilled
    );
    assert_eq!(update.timestamp(), ctx().timestamp_ns);
    let MarketDataUpdatePayload::TradeOrder(TradeOrderUpdate::AftermathPerps(filled)) =
        &update.payload
    else {
        panic!("not a fill: {update:?}");
    };
    assert_eq!(filled.fill_index, 4);
    assert_eq!(filled.order_id, order_id);
    assert_eq!(filled.maker_account_id, MAKER);
    assert_eq!(filled.taker_account_id, TAKER);
    assert_eq!(filled.maker_side, Side::Sell);
    assert_eq!(filled.taker_side, Side::Buy);
    assert_eq!(filled.price_raw, 100 * ONE);
    assert_eq!(filled.price, units(100 * ONE));
    assert_eq!(filled.filled_size_raw, ONE);
    assert_eq!(filled.filled_size, units(ONE));
    assert_eq!(filled.remaining_size_raw, 2 * ONE);
    assert_eq!(filled.remaining_size, units(2 * ONE));
    assert_eq!(filled.notional, units(100 * ONE) * units(ONE));
    assert_eq!(filled.maker_fee_quote, REBATE_RAW as f64 / 1e18);
    assert!(filled.maker_fee_quote < 0.0, "a rebate is negative");

    // The trade prints on the taker's side at the maker's price.
    assert_eq!(filled.trade_update.side, Side::Buy);
    assert_eq!(filled.trade_update.price, units(100 * ONE));
    assert_eq!(filled.trade_update.size, units(ONE));
    assert_eq!(filled.trade_update.timestamp, ctx().timestamp_ns);

    let order = &filled.order_book_update;
    assert_eq!(order.order_id.to_string(), order_id.to_string());
    assert_eq!(order.order_qty_after, units(2 * ONE));
    assert_eq!(order.queue_sequence, Some(7));
    assert_eq!(order.book_update.side, Side::Sell);
    assert_eq!(order.book_update.qty_before, units(4 * ONE));
    assert_eq!(order.book_update.qty_after, units(3 * ONE));
    assert_eq!(order.book_update.blockchain_attrs, Some(attrs(17)));
}

#[test]
fn a_fill_of_a_bid_prints_a_sell() {
    let mut book = PerpsBook::new();
    let order_id = bid_id(99 * ONE, 2);
    book.seed(order_id, MAKER, ONE);
    let applied = book.apply_fill(&fill(order_id, ONE, 0, 0));
    let update = maker_fill(&instrument(), &ctx(), 0, &applied).unwrap();
    let MarketDataUpdatePayload::TradeOrder(TradeOrderUpdate::AftermathPerps(filled)) =
        &update.payload
    else {
        panic!("not a fill: {update:?}");
    };
    assert_eq!(filled.maker_side, Side::Buy);
    assert_eq!(filled.taker_side, Side::Sell);
    assert_eq!(filled.trade_update.side, Side::Sell);
    assert_eq!(filled.remaining_size_raw, 0);
    assert_eq!(filled.order_book_update.order_qty_after, 0.0);
    assert_eq!(filled.order_book_update.book_update.qty_after, 0.0);
}

/// A fill that also takes the order's remainder off the book is still one
/// fill: the trade is the size filled, and the order is left with nothing.
#[test]
fn a_fill_that_removes_the_remainder_leaves_nothing_resting() {
    let mut book = PerpsBook::new();
    let order_id = ask_id(100 * ONE, 7);
    book.seed(order_id, MAKER, 3 * ONE);
    let applied = book.apply_fill(&fill(order_id, ONE, 0, 2 * ONE));
    let update = maker_fill(&instrument(), &ctx(), 0, &applied).unwrap();
    let MarketDataUpdatePayload::TradeOrder(TradeOrderUpdate::AftermathPerps(filled)) =
        &update.payload
    else {
        panic!("not a fill: {update:?}");
    };
    assert_eq!(filled.filled_size_raw, ONE);
    assert_eq!(filled.trade_update.size, units(ONE));
    assert_eq!(filled.remaining_size_raw, 0);
    assert_eq!(filled.order_book_update.order_qty_after, 0.0);
    assert_eq!(filled.order_book_update.book_update.qty_after, 0.0);
}

/// A match that takes a resting order off the book without filling it prints
/// no trade: the update is a removal, with the entry's place in its event.
#[test]
fn a_fill_of_no_size_is_a_removal_and_prints_no_trade() {
    let mut book = PerpsBook::new();
    let order_id = ask_id(100 * ONE, 7);
    book.seed(order_id, MAKER, 3 * ONE);
    book.seed(ask_id(100 * ONE, 8), MAKER, ONE);
    let applied = book.apply_fill(&fill(order_id, 0, 0, 3 * ONE));
    // Whether or not the book itself prints a trade of no size, none leaves.
    assert!(applied.change.is_some());
    assert!(
        applied
            .trade
            .as_ref()
            .is_none_or(|trade| trade.size_raw == 0)
    );

    let update = maker_fill(&instrument(), &ctx(), 2, &applied).unwrap();
    assert_eq!(
        event_type(&update),
        AftermathPerpsSourceEventType::MakerOrderRemoved
    );
    assert!(update.as_trade_update().is_none());
    assert!(update.updates_book());
    let MarketDataUpdatePayload::Order(OrderUpdate::Cancel(CancelOrderUpdate::AftermathPerps(
        removed,
    ))) = &update.payload
    else {
        panic!("not a removal: {update:?}");
    };
    assert_eq!(removed.fill_index, 2);
    assert_eq!(removed.order_id, order_id);
    assert_eq!(removed.maker_account_id, MAKER);
    assert_eq!(removed.maker_side, Side::Sell);
    assert_eq!(removed.price_raw, 100 * ONE);
    assert_eq!(removed.price, units(100 * ONE));
    assert_eq!(removed.removed_size_raw, 3 * ONE);
    assert_eq!(removed.removed_size, units(3 * ONE));
    assert_eq!(removed.remaining_size_raw, 0);
    assert_eq!(removed.remaining_size, 0.0);
    let order = &removed.order_book_update;
    assert_eq!(order.order_id.to_string(), order_id.to_string());
    assert_eq!(order.order_qty_after, 0.0);
    assert_eq!(order.book_update.qty_before, units(4 * ONE));
    assert_eq!(order.book_update.qty_after, units(ONE));
    assert_eq!(order.book_update.blockchain_attrs, Some(attrs(17)));
    assert!(book.order(order_id).is_none());
}

/// The same, from a book that reports the removal with no trade at all.
#[test]
fn a_book_change_with_no_trade_is_a_removal() {
    let order_id = ask_id(100 * ONE, 7);
    let change = |order_after| OrderChange {
        order_id,
        account_id: MAKER,
        side: Side::Sell,
        price_raw: 100 * ONE,
        level_before: u128::from(4 * ONE),
        level_after: u128::from(ONE) + u128::from(order_after),
        order_after,
    };
    let applied = Applied {
        change: Some(change(0)),
        trade: None,
        anomaly: None,
    };
    let update = maker_fill(&instrument(), &ctx(), 1, &applied).unwrap();
    assert_eq!(
        event_type(&update),
        AftermathPerpsSourceEventType::MakerOrderRemoved
    );
    assert!(update.as_trade_update().is_none());
    let MarketDataUpdatePayload::Order(OrderUpdate::Cancel(CancelOrderUpdate::AftermathPerps(
        removed,
    ))) = &update.payload
    else {
        panic!("not a removal: {update:?}");
    };
    assert_eq!(removed.fill_index, 1);
    assert_eq!(removed.removed_size_raw, 3 * ONE);
    assert_eq!(removed.remaining_size_raw, 0);

    // Should a match ever leave part of the order resting, the update says
    // how much, and the book change leaves it there.
    let applied = Applied {
        change: Some(change(ONE)),
        trade: None,
        anomaly: None,
    };
    let update = maker_fill(&instrument(), &ctx(), 1, &applied).unwrap();
    let MarketDataUpdatePayload::Order(OrderUpdate::Cancel(CancelOrderUpdate::AftermathPerps(
        removed,
    ))) = &update.payload
    else {
        panic!("not a removal: {update:?}");
    };
    assert_eq!(removed.removed_size_raw, 2 * ONE);
    assert_eq!(removed.remaining_size_raw, ONE);
    assert_eq!(removed.order_book_update.order_qty_after, units(ONE));
    assert_eq!(
        removed.order_book_update.book_update.qty_after,
        units(2 * ONE)
    );
}

/// A book that started after an order was posted still prints its fills: a
/// public trade that changes no book, but keeps its place on chain and its
/// position within its event.
#[test]
fn a_fill_of_an_order_the_book_does_not_hold_is_a_trade_that_keeps_its_place() {
    let mut book = PerpsBook::new();
    let order_id = ask_id(100 * ONE, 7);
    let applied = book.apply_fill(&fill(order_id, ONE, 0, 0));
    assert!(applied.change.is_none());

    let update = maker_fill(&instrument(), &ctx(), 3, &applied).unwrap();
    assert_eq!(
        update.header.source_exchange,
        SourceExchange::AftermathPerps
    );
    assert_eq!(
        event_type(&update),
        AftermathPerpsSourceEventType::MakerOrderFilled
    );
    assert_eq!(update.timestamp(), ctx().timestamp_ns);
    let MarketDataUpdatePayload::PublicTrade(PublicTradeUpdate::AftermathPerps(unheld)) =
        &update.payload
    else {
        panic!("not a public trade of an unheld order: {update:?}");
    };
    let trade = &unheld.trade_update;
    assert_eq!(trade.side, Side::Buy);
    assert_eq!(trade.price, units(100 * ONE));
    assert_eq!(trade.size, units(ONE));
    assert_eq!(trade.timestamp, ctx().timestamp_ns);
    assert_eq!(update.as_trade_update(), Some(trade));
    assert!(!update.updates_book());
    assert!(update.as_order_book_update().is_none());

    assert_eq!(unheld.blockchain_attrs, attrs(17));
    assert_eq!(unheld.fill_index, 3);
    assert_eq!(unheld.order_id, order_id);
    assert_eq!(unheld.maker_account_id, MAKER);
    assert_eq!(unheld.taker_account_id, TAKER);
    assert_eq!(unheld.taker_side, Side::Buy);
    assert_eq!(unheld.price_raw, 100 * ONE);
    assert_eq!(unheld.price, units(100 * ONE));
    assert_eq!(unheld.filled_size_raw, ONE);
    assert_eq!(unheld.filled_size, units(ONE));
    assert_eq!(unheld.notional, units(100 * ONE) * units(ONE));
    assert_eq!(unheld.maker_fee_quote, REBATE_RAW as f64 / 1e18);
}

/// Two fills of orders the book does not hold, from one `FilledMakerOrders`
/// event, at one price and size: their trades alone are equal, and their
/// place on chain is shared, so the fill index is what keeps them two
/// updates, in the event's order.
#[test]
fn unheld_order_fills_of_one_event_stay_distinct_and_ordered() {
    let mut book = PerpsBook::new();
    let orders = [ask_id(100 * ONE, 3), ask_id(100 * ONE, 6)];
    let event = FilledMakerOrders {
        fills: vec![fill(orders[0], ONE, 0, 0), fill(orders[1], ONE, 0, 0)],
        book_price: None,
    };
    let ctx = ctx();
    let updates: Vec<MarketDataUpdate> = event
        .fills
        .iter()
        .enumerate()
        .filter_map(|(index, fill)| {
            let applied = book.apply_fill(fill);
            assert!(applied.change.is_none());
            maker_fill(&instrument(), &ctx, u32::try_from(index).unwrap(), &applied)
        })
        .collect();

    assert_eq!(updates.len(), 2);
    assert_ne!(updates[0], updates[1]);
    let unheld: Vec<_> = updates
        .iter()
        .map(|update| match &update.payload {
            MarketDataUpdatePayload::PublicTrade(PublicTradeUpdate::AftermathPerps(unheld)) => {
                unheld
            }
            other => panic!("not a public trade of an unheld order: {other:?}"),
        })
        .collect();
    assert_eq!(unheld[0].trade_update, unheld[1].trade_update);
    assert_eq!(unheld[0].blockchain_attrs, unheld[1].blockchain_attrs);
    assert_eq!(unheld[0].blockchain_attrs, attrs(17));
    assert_eq!(
        unheld
            .iter()
            .map(|unheld| (unheld.fill_index, unheld.order_id))
            .collect::<Vec<_>>(),
        vec![(0, orders[0]), (1, orders[1])]
    );
    // Sorting by place on chain, then fill index, keeps the event's order.
    let key = |unheld: &&monte_engine::AftermathPerpsUnheldOrderFillUpdate| {
        let attrs = &unheld.blockchain_attrs;
        (
            attrs.block_number,
            attrs.transaction_index,
            attrs.log_index,
            unheld.fill_index,
        )
    };
    let mut sorted = unheld.clone();
    sorted.reverse();
    sorted.sort_by_key(key);
    assert_eq!(sorted, unheld);
    assert!(key(&unheld[0]) < key(&unheld[1]));
    assert_eq!(book.order_count(), 0);
}

#[test]
fn a_fill_that_neither_trades_nor_moves_the_book_is_nothing() {
    // An order the book does not hold, removed by a match without trading.
    let mut book = PerpsBook::new();
    let applied = book.apply_fill(&fill(ask_id(100 * ONE, 7), 0, 0, ONE));
    assert_eq!(maker_fill(&instrument(), &ctx(), 0, &applied), None);
    assert_eq!(
        maker_fill(&instrument(), &ctx(), 0, &Applied::default()),
        None
    );
    // A trade of no size alone is not a trade either.
    let applied = Applied {
        change: None,
        trade: Some(Trade {
            order_id: ask_id(100 * ONE, 7),
            maker_account_id: MAKER,
            taker_account_id: TAKER,
            taker_side: Side::Buy,
            price_raw: 100 * ONE,
            size_raw: 0,
            maker_fees: ifixed(0),
        }),
        anomaly: None,
    };
    assert_eq!(maker_fill(&instrument(), &ctx(), 0, &applied), None);
}

/// One taker sweeping three resting orders is one Move event, so its fills
/// share a checkpoint, transaction, and event index. Each fill's position in
/// the event is what tells them apart, and keeps their order.
#[test]
fn fills_of_one_event_are_told_apart_by_their_position_in_it() {
    let mut book = PerpsBook::new();
    let orders = [
        ask_id(100 * ONE, 3),
        ask_id(100 * ONE, 6),
        ask_id(101 * ONE, 4),
    ];
    for order_id in orders {
        book.seed(order_id, MAKER, ONE);
    }
    // The taker buys two and a half: the first two whole, half the third.
    let event = FilledMakerOrders {
        fills: vec![
            fill(orders[0], ONE, 0, 0),
            fill(orders[1], ONE, 0, 0),
            fill(orders[2], ONE / 2, ONE / 2, 0),
        ],
        book_price: None,
    };
    let ctx = ctx();
    let updates: Vec<MarketDataUpdate> = event
        .fills
        .iter()
        .enumerate()
        .filter_map(|(index, fill)| {
            let applied = book.apply_fill(fill);
            maker_fill(&instrument(), &ctx, u32::try_from(index).unwrap(), &applied)
        })
        .collect();

    assert_eq!(updates.len(), 3);
    let fills: Vec<_> = updates
        .iter()
        .map(|update| match &update.payload {
            MarketDataUpdatePayload::TradeOrder(TradeOrderUpdate::AftermathPerps(filled)) => filled,
            other => panic!("not a fill: {other:?}"),
        })
        .collect();
    // In match order, each naming the order it filled.
    assert_eq!(
        fills
            .iter()
            .map(|filled| (filled.fill_index, filled.order_id))
            .collect::<Vec<_>>(),
        vec![(0, orders[0]), (1, orders[1]), (2, orders[2])]
    );
    // Their position on chain is the same, so it cannot tell them apart.
    for filled in &fills {
        assert_eq!(
            filled.order_book_update.book_update.blockchain_attrs,
            Some(attrs(17))
        );
    }
    // The first two fill equal sizes at one price: without the position and
    // the order they name, the two trades would be the same trade.
    assert_eq!(fills[0].trade_update, fills[1].trade_update);
    for (index, update) in updates.iter().enumerate() {
        for other in &updates[index + 1..] {
            assert_ne!(update, other);
        }
    }
    assert_eq!(fills[2].remaining_size_raw, ONE / 2);
    assert_eq!(book.order_count(), 1);
}

/// An entry that removes an order keeps its place among the fills around it.
#[test]
fn a_removal_among_fills_keeps_its_position() {
    let mut book = PerpsBook::new();
    let orders = [ask_id(100 * ONE, 3), ask_id(100 * ONE, 6)];
    for order_id in orders {
        book.seed(order_id, MAKER, ONE);
    }
    let fills = [fill(orders[0], 0, 0, ONE), fill(orders[1], ONE, 0, 0)];
    let ctx = ctx();
    let updates: Vec<MarketDataUpdate> = fills
        .iter()
        .enumerate()
        .filter_map(|(index, fill)| {
            let applied = book.apply_fill(fill);
            maker_fill(&instrument(), &ctx, u32::try_from(index).unwrap(), &applied)
        })
        .collect();
    assert_eq!(updates.len(), 2);
    let MarketDataUpdatePayload::Order(OrderUpdate::Cancel(CancelOrderUpdate::AftermathPerps(
        removed,
    ))) = &updates[0].payload
    else {
        panic!("not a removal: {:?}", updates[0]);
    };
    assert_eq!((removed.fill_index, removed.order_id), (0, orders[0]));
    let MarketDataUpdatePayload::TradeOrder(TradeOrderUpdate::AftermathPerps(filled)) =
        &updates[1].payload
    else {
        panic!("not a fill: {:?}", updates[1]);
    };
    assert_eq!((filled.fill_index, filled.order_id), (1, orders[1]));
    assert_eq!(book.order_count(), 0);
}

fn order(order_id: u128, size_raw: u64) -> BookOrder {
    BookOrder {
        order_id: Some(order_id.to_string().into()),
        quantity: units(size_raw),
        queue_sequence: Some(order_id as u64),
    }
}

#[test]
fn a_snapshot_lists_levels_best_first_and_orders_in_priority() {
    let mut book = PerpsBook::new();
    // Seeded out of order, on purpose.
    book.seed(ask_id(101 * ONE, 12), 1, ONE);
    book.seed(ask_id(100 * ONE, 9), 2, 2 * ONE);
    book.seed(ask_id(100 * ONE, 5), 3, ONE);
    book.seed(bid_id(98 * ONE, 4), 4, ONE);
    book.seed(bid_id(99 * ONE, 11), 5, 3 * ONE);
    book.seed(bid_id(99 * ONE, 7), 6, ONE);

    let snapshot = book_snapshot(&instrument(), 42, &book);
    assert_eq!(snapshot.timestamp, 42);
    assert_eq!(snapshot.instrument, instrument());
    assert!(snapshot.curves.is_none());
    assert_eq!(
        snapshot.bids,
        vec![
            FeedBookLevel::new(
                units(99 * ONE),
                vec![
                    order(bid_id(99 * ONE, 7), ONE),
                    order(bid_id(99 * ONE, 11), 3 * ONE),
                ]
            ),
            FeedBookLevel::new(units(98 * ONE), vec![order(bid_id(98 * ONE, 4), ONE)]),
        ]
    );
    assert_eq!(
        snapshot.asks,
        vec![
            FeedBookLevel::new(
                units(100 * ONE),
                vec![
                    order(ask_id(100 * ONE, 5), ONE),
                    order(ask_id(100 * ONE, 9), 2 * ONE),
                ]
            ),
            FeedBookLevel::new(units(101 * ONE), vec![order(ask_id(101 * ONE, 12), ONE)]),
        ]
    );
    // A level's quantity is its orders' sum, and its queue sequences are the
    // orders' counters.
    assert_eq!(snapshot.bids[0].quantity(), units(4 * ONE));
    assert_eq!(
        snapshot.asks[0]
            .orders()
            .iter()
            .map(|order| order.queue_sequence)
            .collect::<Vec<_>>(),
        vec![Some(5), Some(9)]
    );

    let update = order_book_snapshot(&instrument(), 42, &book);
    assert!(update.is_recorder_book_snapshot());
    assert_eq!(
        event_type(&update),
        AftermathPerpsSourceEventType::OrderBookSnapshot
    );
    assert_eq!(update.as_book_snapshot(), Some(&snapshot));
    assert_eq!(update.timestamp(), 42);
}

#[test]
fn an_empty_book_is_an_empty_snapshot() {
    let snapshot = book_snapshot(&instrument(), 42, &PerpsBook::new());
    assert!(snapshot.bids.is_empty());
    assert!(snapshot.asks.is_empty());
}

/// A post of no size published nothing, so a snapshot must not show an order
/// its feeds were never told of, whether or not the book kept one.
#[test]
fn a_snapshot_leaves_out_a_post_of_no_size() {
    let mut book = PerpsBook::new();
    book.seed(ask_id(100 * ONE, 5), MAKER, ONE);
    let applied = book.apply_posted(&posted(ask_id(100 * ONE, 9), 0));
    assert_eq!(posted_order(&instrument(), &ctx(), &applied), None);
    let applied = book.apply_posted(&posted(bid_id(99 * ONE, 10), 0));
    assert_eq!(posted_order(&instrument(), &ctx(), &applied), None);

    let snapshot = book_snapshot(&instrument(), 42, &book);
    assert!(snapshot.bids.is_empty());
    assert_eq!(
        snapshot.asks,
        vec![FeedBookLevel::new(
            units(100 * ONE),
            vec![order(ask_id(100 * ONE, 5), ONE)]
        )]
    );
}

/// A feed seeded from a snapshot and fed every update since holds the book a
/// fresh snapshot shows: the updates are the whole difference between two
/// snapshots, queue order included.
#[test]
fn a_feed_fed_the_updates_matches_the_next_snapshot() {
    let mut book = PerpsBook::new();
    book.seed(ask_id(100 * ONE, 5), MAKER, ONE);
    book.seed(ask_id(100 * ONE, 9), MAKER, 2 * ONE);
    book.seed(ask_id(101 * ONE, 12), MAKER, ONE);
    book.seed(bid_id(99 * ONE, 7), MAKER, ONE);
    book.seed(bid_id(98 * ONE, 4), MAKER, ONE);

    let seeded = book_snapshot(&instrument(), 1, &book);
    let mut feed = Feed::from_levels(instrument(), seeded.bids, seeded.asks);

    let mut updates = Vec::new();
    let mut event_index = 0;
    let mut next_ctx = || {
        event_index += 1;
        ctx_at(event_index)
    };
    // A new best bid, and a second order behind the best ask.
    for event in [
        posted(bid_id(99 * ONE + ONE / 2, 20), ONE),
        posted(ask_id(100 * ONE, 21), ONE / 2),
    ] {
        let applied = book.apply_posted(&event);
        updates.extend(posted_order(&instrument(), &next_ctx(), &applied));
    }
    // A cancel deep in the bids.
    let applied = book.apply_canceled(&canceled(bid_id(98 * ONE, 4), ONE));
    updates.extend(canceled_order(&instrument(), &next_ctx(), &applied));
    // One taker buys through the first ask, into the second, and the match
    // removes the order posted a moment ago without filling it.
    let sweep = [
        fill(ask_id(100 * ONE, 5), ONE, 0, 0),
        fill(ask_id(100 * ONE, 9), ONE / 2, 3 * ONE / 2, 0),
        fill(ask_id(100 * ONE, 21), 0, 0, ONE / 2),
    ];
    let sweep_ctx = next_ctx();
    for (index, event) in sweep.iter().enumerate() {
        let applied = book.apply_fill(event);
        assert_eq!(applied.anomaly, None);
        updates.extend(maker_fill(
            &instrument(),
            &sweep_ctx,
            u32::try_from(index).unwrap(),
            &applied,
        ));
    }
    assert_eq!(updates.len(), 6);
    assert_eq!(
        updates
            .iter()
            .filter(|update| update.as_trade_update().is_some())
            .count(),
        2
    );

    for update in &updates {
        feed.apply_order_book_update(update.as_order_book_update().unwrap());
    }
    let expected = book_snapshot(&instrument(), 2, &book);
    assert_eq!(
        feed.buy_book().levels().iter().collect::<Vec<_>>(),
        expected.bids.iter().collect::<Vec<_>>()
    );
    assert_eq!(
        feed.sell_book().levels().iter().collect::<Vec<_>>(),
        expected.asks.iter().collect::<Vec<_>>()
    );
    assert_eq!(expected.bids.len(), 2);
    assert_eq!(expected.asks.len(), 2);
    assert_eq!(feed.blockchain_attrs(), Some(&attrs(4)));
}
