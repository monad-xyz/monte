//! Orders in `PT` and `YT` against the yield book of one `PENDLELOB` market.

use super::shuffled_trades::Rng;
use super::*;
use crate::PendleLobRules;
use monte_engine::MarketDataPacket;

pub(super) const BOOK: &str = "PENDLELOB.143.USDAT_14JAN2027_88C5D8";
pub(super) const PT: &str = "PENDLELOB.143.PT_USDAT_14JAN2027_88C5D8";
pub(super) const YT: &str = "PENDLELOB.143.YT_USDAT_14JAN2027_88C5D8";
pub(super) const EXPIRY: Timestamp = 1_799_884_800 * SEC;
pub(super) const SEC: Timestamp = 1_000_000_000;
pub(super) const DAY: Timestamp = 86_400 * SEC;
/// A tenth of a year before maturity.
pub(super) const T: Timestamp = EXPIRY - 73 * DAY / 2;

/// Each way to quote the market, and the side of the yield book it takes.
const WAYS: [(&str, Side, Side); 4] = [
    (PT, Side::Sell, Side::Buy),
    (YT, Side::Buy, Side::Buy),
    (PT, Side::Buy, Side::Sell),
    (YT, Side::Sell, Side::Sell),
];

/// What `token` costs at an implied yield, by the formula in Pendle's docs.
pub(super) fn price(token: &str, implied_yield: f64, at: Timestamp) -> f64 {
    let years = (EXPIRY - at) as f64 / (365.0 * DAY as f64);
    let pt = libm::pow(1.0 + implied_yield, -years);
    if token == PT { pt } else { 1.0 - pt }
}

pub(super) fn free() -> OrderBookExchangeSimulatorConfig {
    OrderBookExchangeSimulatorConfig::new(0, 0)
        .with_fees(monte_execution::FeeBps::new(0.0, 5.0).unwrap())
        .with_pendle_lob_rules(PendleLobRules::default())
}

pub(super) fn market(config: OrderBookExchangeSimulatorConfig) -> OrderBookExchangeSimulator {
    OrderBookExchangeSimulator::for_book(BOOK.into(), vec![PT.into(), YT.into()], config)
}

/// An image of yields and sizes, best first.
pub(super) fn image(at: Timestamp, bids: &[(f64, f64)], asks: &[(f64, f64)]) -> BookSnapshot {
    let levels = |levels: &[(f64, f64)]| -> Vec<FeedBookLevel> {
        levels
            .iter()
            .map(|&(implied_yield, size)| monte_core::BookLevel::new(implied_yield, size).into())
            .collect()
    };
    BookSnapshot::new(at, BOOK, levels(bids), levels(asks))
}

pub(super) fn order(
    at: Timestamp,
    id: &str,
    token: &str,
    side: Side,
    price: f64,
    quantity: f64,
) -> SubmitOrderRequest {
    let mut request = submit_request(id, token, side);
    request.timestamp = at;
    request.price = price;
    request.quantity = quantity;
    request
}

fn ioc(mut request: SubmitOrderRequest) -> SubmitOrderRequest {
    request.order_type = OrderType::Ioc;
    request.time_in_force = TimeInForce::Ioc;
    request
}

/// A taker's fill of makers on `resting` at a yield, settled in `block` and
/// seen a second later.
pub(super) fn print(
    block: Timestamp,
    resting: Side,
    implied_yield: f64,
    size: f64,
) -> MarketDataUpdate {
    let trade = TradeUpdate::new(block + SEC, opposite_side(resting), implied_yield, size);
    let mut update = MarketDataUpdate::trade_update(BOOK, trade);
    update.header.venue_timestamp_ns = Some(block);
    update
}

/// Each fill's order, price and quantity. Anything else but an acceptance or an
/// IOC's end fails the test.
fn fills(sim: &mut OrderBookExchangeSimulator) -> Vec<(String, f64, f64)> {
    sim.poll_order_events()
        .into_iter()
        .filter_map(|event| match event {
            OrderEvent::Filled {
                internal_order_id,
                price,
                quantity,
                ..
            } => Some((internal_order_id.to_string(), price, quantity)),
            OrderEvent::Rejected { .. } | OrderEvent::CancelRejected { .. } => {
                panic!("{event:?}")
            }
            _ => None,
        })
        .collect()
}

fn quantities(sim: &mut OrderBookExchangeSimulator) -> Vec<(String, f64)> {
    fills(sim)
        .into_iter()
        .map(|(id, _, quantity)| (id, quantity))
        .collect()
}

fn named(expected: &[(&str, f64)]) -> Vec<(String, f64)> {
    expected
        .iter()
        .map(|&(id, quantity)| (id.to_owned(), quantity))
        .collect()
}

fn assert_near(actual: f64, expected: f64, error: f64) {
    assert!(
        (actual - expected).abs() <= error,
        "{actual}, not {expected}"
    );
}

/// A book of 1,000 a side, 7.1% against 7.3%.
fn open(config: OrderBookExchangeSimulatorConfig) -> OrderBookExchangeSimulator {
    let mut sim = market(config);
    sim.on_book_snapshot(&image(T, &[(0.071, 1_000.0)], &[(0.073, 1_000.0)]));
    sim
}

#[test]
fn a_market_trades_its_tokens_and_not_its_yield() {
    for (instrument, trades) in [
        (PT, true),
        (YT, true),
        (BOOK, false),
        ("PENDLELOB.143.INVALID", false),
        ("PENDLELOB.143.PT_INVALID", false),
    ] {
        assert_eq!(
            OrderBookExchangeSimulator::simulates(&instrument.into()),
            trades,
            "{instrument}"
        );
    }
}

#[test]
fn each_order_rests_on_the_side_of_the_yield_it_trades() {
    for (token, side, book_side) in WAYS {
        let mut sim = open(free());
        // Between the best yields, so nobody is ahead.
        let quote = order(T + 1, "ours", token, side, price(token, 0.072, T + 1), 50.0);
        sim.submit(quote).unwrap();
        sim.advance_to(T + 1);
        assert_eq!(ahead(&sim, "ours"), Some(0.0), "{token} {side:?}");

        // A taker of the other side leaves it alone.
        let block = T + DAY;
        let (best, other) = match book_side {
            Side::Buy => (0.071, 0.073),
            Side::Sell => (0.073, 0.071),
        };
        sim.on_market_data_update(&print(block, opposite_side(book_side), other, 10.0));
        assert!(fills(&mut sim).is_empty(), "{token} {side:?}");
        sim.on_market_data_update(&print(block, book_side, best, 10.0));
        let filled = fills(&mut sim);
        let [(_, paid, quantity)] = filled.as_slice() else {
            panic!("{token} {side:?}: {filled:?}")
        };
        // Its yield stays, so a day later its price has moved.
        assert_eq!(*quantity, 10.0);
        assert_near(*paid, price(token, 0.072, block), 1e-12);
    }
}

#[test]
fn an_order_signs_the_yield_of_its_price_when_sent() {
    // An hour before maturity, a minute moves a price's yield by about 0.12%.
    let sent = EXPIRY - 3_600 * SEC;
    let arrives = sent + 60 * SEC;
    for (token, side, book_side) in WAYS {
        let mut config = free();
        config =
            OrderBookExchangeSimulatorConfig::with_latency_model(LatencyModel::ConstantReceive {
                request: RequestLatency {
                    alo_submit_ms: 60_000,
                    non_alo_submit_ms: 60_000,
                    cancel_ms: 60_000,
                },
                fill_delta_vs_md_ms: 0,
            })
            .with_fees(config.fees);
        let mut sim = market(config);
        let levels = [(0.072, 30.0)];
        let (bids, asks) = match book_side {
            Side::Buy => (&levels[..], &[][..]),
            Side::Sell => (&[][..], &levels[..]),
        };
        sim.on_book_snapshot(&image(sent - 1, bids, asks));
        sim.submit(order(
            sent,
            "ours",
            token,
            side,
            price(token, 0.072, sent),
            50.0,
        ))
        .unwrap();
        sim.advance_to(arrives);
        assert_eq!(ahead(&sim, "ours"), Some(30.0), "{token} {side:?}");
    }
}

/// Our price only worsens for us back in time on two of the four sides. There,
/// an older block would otherwise fill us past our limit.
#[test]
fn a_block_from_before_the_order_does_not_fill_it_past_its_limit() {
    for (token, side, book_side) in WAYS {
        let mut sim = open(free());
        let limit = price(token, 0.072, T + 10 * SEC);
        sim.submit(order(T + 10 * SEC, "ours", token, side, limit, 50.0))
            .unwrap();
        let worse = if book_side == Side::Buy { 0.071 } else { 0.073 };
        sim.on_market_data_update(&print(T + 10 * SEC - 1, book_side, worse, 10.0));
        let filled = fills(&mut sim);
        assert_eq!(filled.len(), 1, "{token} {side:?}");
        assert_eq!(filled[0].1, limit, "{token} {side:?}");
    }
}

/// Pendle publishes no rule for orders at one yield, so a taker of 50 from a
/// level of 1,000 either misses ours or fills it.
#[test]
fn an_order_joins_its_level_behind_or_in_front_as_configured() {
    for (queue, lost_book, filled) in [
        (LevelQueueModel::default(), false, 0.0),
        (LevelQueueModel::RiskAverse, false, 0.0),
        (LevelQueueModel::PendleFront, false, 50.0),
        (LevelQueueModel::default(), true, 0.0),
        (LevelQueueModel::RiskAverse, true, 0.0),
        (LevelQueueModel::PendleFront, true, 50.0),
    ] {
        let mut sim = open(free().with_level_queue_model(queue));
        if lost_book {
            // Nothing is known about the level until the next image.
            sim.on_book_snapshot(&image(T + 1, &[], &[]));
        }
        sim.submit(order(
            T + 2,
            "ours",
            PT,
            Side::Sell,
            price(PT, 0.071, T + 2),
            50.0,
        ))
        .unwrap();
        // The level growing or shrinking leaves an order in front there.
        for (at, size) in [(1, 1_500.0), (2, 800.0)] {
            sim.on_book_snapshot(&image(T + at * SEC, &[(0.071, size)], &[(0.073, 1_000.0)]));
        }
        sim.on_market_data_update(&print(T + 3 * SEC, Side::Buy, 0.071, 50.0));
        let total: f64 = fills(&mut sim).iter().map(|fill| fill.2).sum();
        assert_eq!(total, filled, "{queue:?} {lost_book}");
    }
}

#[test]
#[should_panic(expected = "level_queue_model pendle_front is only supported on PENDLELOB")]
fn pendle_front_is_refused_elsewhere() {
    let _ = OrderBookExchangeSimulator::new(
        "KRAKEN.BTCUSDP",
        OrderBookExchangeSimulatorConfig::new(0, 0)
            .with_level_queue_model(LevelQueueModel::PendleFront),
    );
}

#[test]
fn an_order_past_the_deepest_level_finds_it_empty() {
    let mut sim = open(free());
    sim.submit(order(
        T + 1,
        "ours",
        YT,
        Side::Buy,
        price(YT, 0.05, T + 1),
        50.0,
    ))
    .unwrap();
    sim.advance_to(T + 1);
    assert_eq!(ahead(&sim, "ours"), Some(0.0));
}

#[test]
fn pt_and_yt_orders_at_one_yield_share_one_queue() {
    let mut sim = open(free());
    for (i, (id, token, side)) in [("pt", PT, Side::Sell), ("yt", YT, Side::Buy)]
        .into_iter()
        .enumerate()
    {
        let at = T + (1 + i as u64) * SEC;
        sim.submit(order(at, id, token, side, price(token, 0.071, at), 50.0))
            .unwrap();
        sim.advance_to(at);
    }
    // Past the 1,000 ahead, 70 reaches the first order and then the second.
    sim.on_market_data_update(&print(T + 3 * SEC, Side::Buy, 0.071, 1_070.0));
    assert_eq!(quantities(&mut sim), named(&[("pt", 50.0), ("yt", 20.0)]));
}

#[test]
fn a_taker_reaches_better_yields_first_and_no_worse_ones() {
    for book_side in [Side::Buy, Side::Sell] {
        let sign = if book_side == Side::Buy { 1.0 } else { -1.0 };
        let (token, side) = if book_side == Side::Buy {
            (YT, Side::Buy)
        } else {
            (PT, Side::Buy)
        };
        let mut sim = market(free());
        let levels = [0.072, 0.072 - sign * 0.001].map(|level| (level, 100.0));
        let (bids, asks) = match book_side {
            Side::Buy => (&levels[..], &[][..]),
            Side::Sell => (&[][..], &levels[..]),
        };
        sim.on_book_snapshot(&image(T, bids, asks));
        for (id, offset) in [("worse", -0.002), ("at", -0.001), ("better", 0.0)] {
            let limit = price(token, 0.072 + sign * offset, T + 1);
            sim.submit(order(T + 1, id, token, side, limit, 50.0))
                .unwrap();
        }
        let second = 0.072 - sign * 0.001;
        sim.on_market_data_update(&print(T + SEC, book_side, second, 170.0));
        // Ours took 50 of the 170, and 100 was ahead at the second level.
        assert_eq!(
            quantities(&mut sim),
            named(&[("better", 50.0), ("at", 20.0)]),
            "{book_side:?}"
        );
    }
}

/// Pendle shows makers at 7.1004% and 7.1007% in one level of 7.100%. Its fills
/// carry each maker's own yield.
#[test]
fn a_fill_inside_a_level_fills_only_the_yields_it_reaches() {
    for (taken, filled) in [(0.071_007, 0.0), (0.071_004, 50.0), (0.071_001, 50.0)] {
        let mut sim = open(free().with_level_queue_model(LevelQueueModel::PendleFront));
        sim.submit(order(
            T + 1,
            "ours",
            YT,
            Side::Buy,
            price(YT, 0.071_004, T + 1),
            50.0,
        ))
        .unwrap();
        sim.on_market_data_update(&print(T + SEC, Side::Buy, taken, 60.0));
        let total: f64 = fills(&mut sim).iter().map(|fill| fill.2).sum();
        assert_eq!(total, filled, "{taken}");
    }

    // A maker behind a better one of ours was not ahead of it.
    let mut sim = open(free());
    let limit = price(YT, 0.071_004, T + 1);
    sim.submit(order(T + 1, "ours", YT, Side::Buy, limit, 50.0))
        .unwrap();
    sim.on_market_data_update(&print(T + SEC, Side::Buy, 0.071_001, 60.0));
    assert_eq!(quantities(&mut sim), named(&[("ours", 50.0)]));
}

/// Amounts settle in whole token units, so a maker at 7.1% fills a hair above or
/// below it. Below, the yield alone would name the level under it.
#[test]
fn a_fill_rounded_off_its_level_still_uses_its_queue() {
    for error in [-2e-8, 0.0, 2e-8] {
        let mut sim = open(free());
        sim.submit(order(
            T + 1,
            "ours",
            PT,
            Side::Sell,
            price(PT, 0.071, T + 1),
            50.0,
        ))
        .unwrap();
        sim.on_market_data_update(&print(T + SEC, Side::Buy, 0.071 + error, 1_000.0));
        assert!(fills(&mut sim).is_empty(), "{error}");
        sim.on_market_data_update(&print(T + 2 * SEC, Side::Buy, 0.071 + error, 30.0));
        assert_eq!(quantities(&mut sim), named(&[("ours", 30.0)]), "{error}");
    }
}

/// With 6 decimals, a fill of 60 tokens can be 5 steps off its maker's yield. The
/// level shown nearest to it that holds the fill is the likely one.
#[test]
fn a_fill_too_small_to_place_goes_to_the_nearest_level_that_holds_it() {
    let rules = PendleLobRules {
        pt_decimals: 6,
        precision_decimal: 3,
    };
    for (taken, filled) in [(0.071_02, 0.0), (0.070_98, 0.0), (0.070_92, 50.0)] {
        let mut sim = market(free().with_pendle_lob_rules(rules));
        sim.on_book_snapshot(&image(
            T,
            &[(0.071, 1_000.0), (0.070_98, 20.0), (0.070_92, 1_000.0)],
            &[],
        ));
        let limit = price(PT, 0.070_98, T + 1);
        sim.submit(order(T + 1, "ours", PT, Side::Sell, limit, 50.0))
            .unwrap();
        sim.on_market_data_update(&print(T + SEC, Side::Buy, taken, 60.0));
        let total: f64 = fills(&mut sim).iter().map(|fill| fill.2).sum();
        assert_eq!(total, filled, "{taken}");
    }
}

#[test]
fn levels_follow_the_step_of_the_market() {
    let rules = PendleLobRules {
        pt_decimals: 18,
        precision_decimal: 1,
    };
    let mut sim = open(free().with_pendle_lob_rules(rules));
    // In steps of 0.1%, a bid at 7.149% shows as 7.1% and an ask at 7.21% as 7.3%.
    for (id, side, implied_yield) in [("bid", Side::Buy, 0.071_49), ("ask", Side::Sell, 0.0721)] {
        let limit = price(YT, implied_yield, T + 1);
        sim.submit(order(T + 1, id, YT, side, limit, 50.0)).unwrap();
        sim.advance_to(T + 1);
        assert_eq!(ahead(&sim, id), Some(1_000.0), "{id}");
    }
}

/// In steps of 1%, makers buying yield at 0.5% show at 0%.
#[test]
fn a_yield_that_rounds_to_zero_still_has_a_queue() {
    let rules = PendleLobRules {
        pt_decimals: 18,
        precision_decimal: 0,
    };
    let mut sim = market(free().with_pendle_lob_rules(rules));
    sim.on_book_snapshot(&image(T, &[(0.0, 1_000.0)], &[(0.02, 1_000.0)]));
    let limit = price(YT, 0.005, T + 1);
    sim.submit(order(T + 1, "a", YT, Side::Buy, limit, 50.0))
        .unwrap();
    sim.advance_to(T + 1);
    assert_eq!(ahead(&sim, "a"), Some(1_000.0));

    sim.on_market_data_update(&print(T + 10 * SEC, Side::Buy, 0.005, 600.0));
    assert_eq!(quantities(&mut sim), named(&[]));
    sim.on_market_data_update(&print(T + 20 * SEC, Side::Buy, 0.005, 420.0));
    assert_eq!(quantities(&mut sim), named(&[("a", 20.0)]));
}

/// Posting on Pendle only signs an offer. It takes nothing, even at a price that
/// crosses the book, and waits for a taker.
#[test]
fn an_order_through_the_book_waits_for_a_taker() {
    for (token, side, book_side) in WAYS {
        for post_only in [false, true] {
            for replacement in [false, true] {
                let mut sim = open(free());
                let (crossing, touch) = match book_side {
                    Side::Buy => (0.074, 0.071),
                    Side::Sell => (0.070, 0.073),
                };
                let limit = price(token, crossing, T + 2);
                let mut request = order(T + 2, "ours", token, side, limit, 20.0);
                request.post_only = post_only;
                if replacement {
                    let parent = price(token, touch, T + 1);
                    sim.submit(order(T + 1, "parent", token, side, parent, 20.0))
                        .unwrap();
                    sim.advance_to(T + 1);
                    sim.replace(ReplaceOrderRequest {
                        cancel: CancelOrderRequest {
                            timestamp: T + 2,
                            internal_order_id: "parent".into(),
                            venue_order_id: None,
                            actor_id: ActorId::from("Actor:test"),
                            instrument: token.into(),
                            side,
                        },
                        submit: request,
                    })
                    .unwrap();
                } else {
                    sim.submit(request).unwrap();
                }
                // Later images of the crossed book do not fill it either.
                sim.on_book_snapshot(&image(T + SEC, &[(0.0705, 1_000.0)], &[(0.0725, 1_000.0)]));
                assert!(fills(&mut sim).is_empty(), "{token} {side:?} {post_only}");
                sim.on_market_data_update(&print(T + 2 * SEC, book_side, touch, 50.0));
                assert_eq!(
                    quantities(&mut sim),
                    named(&[("ours", 20.0)]),
                    "{token} {side:?} {post_only}"
                );
            }
        }
    }
}

#[test]
fn only_a_price_between_0_and_1_has_a_yield_to_rest_at() {
    for (limit, rests) in [(0.0, false), (0.5, true), (1.0, false), (1.2, false)] {
        let mut sim = open(free());
        let sent = sim.submit(order(T + 1, "ours", PT, Side::Sell, limit, 20.0));
        sim.advance_to(T + 1);
        let events = sim.poll_order_events();
        let accepted = sent.is_ok() && matches!(events.as_slice(), [OrderEvent::Accepted { .. }]);
        assert_eq!(accepted, rests, "{limit} {events:?}");
    }
}

/// An IOC stands for a call to Pendle's router, whose limit is an amount, and so
/// a price.
#[test]
fn an_ioc_takes_each_level_at_the_price_of_its_yield() {
    for (token, side, book_side) in WAYS {
        let mut sim = market(free());
        let at = T + DAY;
        // Best first for a taker of either side.
        let yields = match book_side {
            Side::Buy => [0.073, 0.074, 0.075],
            Side::Sell => [0.071, 0.070, 0.069],
        };
        let levels = yields.map(|level| (level, 100.0));
        let (bids, asks) = match book_side {
            Side::Buy => (&[][..], &levels[..]),
            Side::Sell => (&levels[..], &[][..]),
        };
        sim.on_book_snapshot(&image(T, bids, asks));
        // The limit is exactly the price of the second level.
        let limit = price(token, yields[1], at);
        sim.submit(ioc(order(at, "taker", token, side, limit, 500.0)))
            .unwrap();
        sim.advance_to(at);
        let filled = fills(&mut sim);
        assert_eq!(filled.len(), 2, "{token} {side:?}: {filled:?}");
        for ((_, paid, quantity), implied_yield) in filled.iter().zip(yields) {
            assert_eq!(*quantity, 100.0);
            assert_near(*paid, price(token, implied_yield, at), 1e-12);
        }
        // What it took stays gone from an image that repeats the level.
        sim.on_book_snapshot(&image(at + 1, bids, asks));
        sim.submit(ioc(order(at + 2, "again", token, side, limit, 500.0)))
            .unwrap();
        sim.advance_to(at + 2);
        assert!(fills(&mut sim).is_empty(), "{token} {side:?}");
    }
}

#[test]
fn iocs_in_pt_and_yt_take_the_same_makers() {
    let mut sim = open(free());
    let at = T + 1;
    for (id, token, side, size) in [("yt", YT, Side::Buy, 700.0), ("pt", PT, Side::Sell, 700.0)] {
        sim.submit(ioc(order(
            at,
            id,
            token,
            side,
            price(token, 0.08, at),
            size,
        )))
        .unwrap();
    }
    sim.advance_to(at);
    assert_eq!(quantities(&mut sim), named(&[("yt", 700.0), ("pt", 300.0)]));
}

#[test]
fn nothing_trades_after_maturity() {
    let mut sim = open(free());
    sim.submit(order(
        T + 1,
        "ours",
        PT,
        Side::Sell,
        price(PT, 0.072, T + 1),
        50.0,
    ))
    .unwrap();
    sim.advance_to(T + 1);
    sim.poll_order_events();
    sim.on_market_data_update(&print(EXPIRY - SEC / 2, Side::Buy, 0.071, 50.0));
    assert!(fills(&mut sim).is_empty());
    let late = ioc(order(EXPIRY, "late", YT, Side::Buy, 0.5, 50.0));
    sim.submit(late).unwrap();
    sim.on_book_snapshot(&image(EXPIRY + 1, &[(0.071, 9.0)], &[(0.073, 9.0)]));
    sim.submit(ioc(order(EXPIRY + 2, "later", YT, Side::Buy, 0.5, 50.0)))
        .unwrap();
    sim.advance_to(EXPIRY + 2);
    assert!(fills(&mut sim).is_empty());
}

/// Seconds before maturity, most prices are yields beyond what an `f64` holds.
#[test]
fn prices_near_maturity_stay_within_their_limits() {
    let sent = EXPIRY - 10 * SEC;
    for (token, side, book_side) in WAYS {
        for limit in [1e-9, 0.3, 0.5, 0.999_999] {
            let mut sim = market(free());
            sim.on_book_snapshot(&image(sent - 1, &[(0.05, 1.0)], &[(0.06, 1.0)]));
            sim.submit(order(sent, "ours", token, side, limit, 50.0))
                .unwrap();
            sim.advance_to(sent);
            // Past any yield of ours, for either side.
            let through = if book_side == Side::Buy { 1e-5 } else { 1e300 };
            sim.on_market_data_update(&print(sent + 5 * SEC, book_side, through, 50.0));
            for (_, paid, _) in fills(&mut sim) {
                // In half the time left, a PT at its yield is worth its root.
                let pt = if token == PT { limit } else { 1.0 - limit };
                let expected = if token == PT {
                    pt.sqrt()
                } else {
                    1.0 - pt.sqrt()
                };
                assert_near(paid, expected, 1e-12);
            }
        }
    }
}

/// The order manager checks each fill against the submitted price, and an error
/// there stops the backtest.
#[test]
fn the_order_manager_accepts_the_fill_of_an_order_that_waited() {
    for (token, side, book_side) in WAYS {
        let mut sim = open(free());
        let mut manager = monte_execution::OrderManager::new("Strategy:test");
        let touch = if book_side == Side::Buy { 0.071 } else { 0.073 };
        let intent = OrderIntent::SubmitLimit {
            actor_id: ActorId::from("Quoter:q1"),
            instrument: token.into(),
            side,
            price: price(token, touch, T + 1),
            quantity: 50.0,
            post_only: true,
        };
        for request in manager.apply_intents([intent], T + 1).unwrap() {
            let OrderRequest::Submit(request) = request else {
                panic!("{request:?}")
            };
            sim.submit(request).unwrap();
        }
        sim.on_market_data_update(&print(T + 3 * 3_600 * SEC, book_side, touch, 1_050.0));
        let events = sim.poll_order_events();
        assert!(matches!(events.last(), Some(OrderEvent::Filled { .. })));
        for event in events {
            manager
                .apply_order_event(event)
                .unwrap_or_else(|error| panic!("{token} {side:?}: {error}"));
        }
    }
}

/// The price, quantity and fee of the only fill of an IOC that buys.
fn bought(
    config: OrderBookExchangeSimulatorConfig,
    token: &str,
    implied_yield: f64,
    at: Timestamp,
    quantity: f64,
) -> (f64, f64, f64) {
    let mut sim = market(config);
    let level = [(implied_yield, quantity)];
    let (bids, asks) = if token == YT {
        (&[][..], &level[..])
    } else {
        (&level[..], &[][..])
    };
    sim.on_book_snapshot(&image(at - 1, bids, asks));
    let limit = price(token, implied_yield, at);
    sim.submit(ioc(order(at, "buy", token, Side::Buy, limit, quantity)))
        .unwrap();
    sim.advance_to(at);
    let events = sim.poll_order_events();
    events
        .iter()
        .find_map(|event| match event {
            OrderEvent::Filled {
                price,
                quantity,
                fee_quote,
                ..
            } => Some((*price, *quantity, *fee_quote)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{events:?}"))
}

fn with_taker_fee(annual_bps: f64) -> OrderBookExchangeSimulatorConfig {
    let mut config = OrderBookExchangeSimulatorConfig::new(0, 0);
    config.taker_fee_per_year_bps = Some(annual_bps);
    config
}

#[test]
fn a_taker_pays_the_annual_fee_for_the_time_left() {
    for (token, factor) in [
        (YT, 1.0 - libm::pow(1.002, -0.1)),
        (PT, libm::pow(1.002, 0.1) - 1.0),
    ] {
        let (_, _, fee) = bought(with_taker_fee(20.0), token, 0.071, T, 1_000.0);
        // A tenth of a year at 0.2% a year, on what the PT is worth.
        assert_near(fee, 1_000.0 * price(PT, 0.071, T) * factor, 1e-9);
    }
}

/// The purchase a taker made on Monad on 24 December 2026: 518.459262 YT for
/// 1.934734 USDat and a fee of 0.057666.
#[test]
fn a_taker_fill_settles_in_whole_token_units() {
    let rules = PendleLobRules {
        pt_decimals: 6,
        precision_decimal: 3,
    };
    let config = with_taker_fee(20.159_293_506_563_09).with_pendle_lob_rules(rules);
    let implied_yield = libm::expm1(0.067_144_497_629_330_39);
    let at = 1_798_128_840 * SEC;
    let (paid, filled, fee) = bought(config, YT, implied_yield, at, 518.459_262);
    assert_eq!(filled, 518.459_262);
    assert_near(paid * filled * 1e6, 1_934_734.0, 1e-4);
    assert_near(fee * 1e6, 57_666.0, 1e-4);
}

#[test]
fn a_market_of_18_decimals_settles_exactly() {
    let config = with_taker_fee(500.0).with_pendle_lob_rules(PendleLobRules::default());
    // A size that fits 6 decimals says nothing of the market's own.
    let (paid, _, fee) = bought(config, PT, 0.071, T, 100.123_456);
    assert_near(paid, price(PT, 0.071, T), 1e-15);
    assert!((fee * 1e6).fract() > 1e-3, "{fee}");
}

/// Cases replayed together share the depth of one image. Each must still get
/// what it gets alone.
#[test]
fn cases_that_share_depth_match_cases_run_alone() {
    let case = |i: u32| {
        let queue = if i == 1 {
            LevelQueueModel::PendleFront
        } else {
            LevelQueueModel::default()
        };
        market(free().with_level_queue_model(queue))
    };
    let mut filled = 0;
    let mut shared_images = 0;
    for seed in 1..=40 {
        let mut random = Rng(seed);
        let mut together = [0, 1, 2].map(case);
        let mut alone = [0, 1, 2].map(case);
        for step in 0..60 {
            let at = T + step * 5 * SEC;
            let level = |random: &mut Rng, sign: f64| {
                let implied_yield = 0.072 + sign * f64::from(1 + random.below(4)) * 1e-5;
                (implied_yield, f64::from(10 * (1 + random.below(20))))
            };
            let update = match random.below(5) {
                0..=2 => {
                    let mut side = |sign: f64| {
                        let (best, size) = level(&mut random, sign);
                        let deeper = f64::from(10 * random.below(20));
                        [(best, size), (best + sign * 1e-5, 5.0 + deeper)]
                    };
                    let (bids, asks) = (side(-1.0), side(1.0));
                    MarketDataUpdate::book_snapshot(image(at, &bids, &asks))
                }
                3 => {
                    let (implied_yield, size) = level(&mut random, -1.0);
                    print(at, Side::Buy, implied_yield, size)
                }
                _ => {
                    let (implied_yield, size) = level(&mut random, 1.0);
                    print(at, Side::Sell, implied_yield, size)
                }
            };
            let packet = MarketDataPacket::new(vec![update]);
            let [a, b, c] = &mut together;
            OrderBookExchangeSimulator::replay_level_batch(&mut [a, b, c], &packet);
            shared_images += u32::from(together[0].shares_depth_with(&together[1]));
            for sim in &mut alone {
                sim.on_market_data_packet(&packet);
            }
            for i in 0..3 {
                let events = together[i].poll_events();
                assert_eq!(events, alone[i].poll_events(), "{seed} {step} {i}");
                filled += filled_quantities(&events).len();
                if random.below(3) == 0 {
                    continue;
                }
                let (token, side, book_side) = WAYS[random.below(4) as usize];
                let sign = if book_side == Side::Buy { -1.0 } else { 1.0 };
                let (implied_yield, size) = level(&mut random, sign);
                let sent = at + 2 * SEC;
                let id = format!("{step}");
                let mut request = order(sent, &id, token, side, 0.0, size);
                if random.below(4) == 0 {
                    request = ioc(request);
                    request.price = price(token, 0.072 - sign * 3e-5, sent);
                } else {
                    request.price = price(token, implied_yield, sent);
                }
                together[i].submit(request.clone()).unwrap();
                alone[i].submit(request).unwrap();
            }
        }
    }
    assert!(
        filled > 500 && shared_images > 500,
        "{filled} {shared_images}"
    );
}
