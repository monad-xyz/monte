//! What a `PENDLELOB` simulator reports about the orders in range for Pendle's
//! maker rewards.

use super::pendle_lob::{PT, SEC, T, YT, free, image, market, order, print};
use super::*;

/// The `PT` price of an implied yield at `T`.
fn pt_price(implied_yield: f64) -> f64 {
    super::pendle_lob::price(PT, implied_yield, T)
}

fn ranges(at: Timestamp) -> RewardRanges {
    RewardRanges {
        at,
        long: 0.07..=0.08,
        short: 0.06..=0.09,
    }
}

/// A simulator that samples once a second from `T`, over a 10% wide book.
fn metered(samples: u64) -> OrderBookExchangeSimulator {
    let mut sim = market(free());
    sim.meter_rewards((0..samples).map(|i| ranges(T + i * SEC)).collect());
    sim.on_book_snapshot(&image(T - SEC, &[(0.02, 1_000.0)], &[(0.12, 1_000.0)]));
    sim
}

fn rest(sim: &mut OrderBookExchangeSimulator, at: Timestamp, token: &str, side: Side, price: f64) {
    let mut request = order(at, token, token, side, price, 200.0);
    request.post_only = true;
    sim.submit(request).unwrap();
}

fn assert_close(actual: QualifyingOrders, notional: f64, capital: f64) {
    assert!(
        (actual.notional - notional).abs() < 1e-6 && (actual.capital - capital).abs() < 1e-6,
        "{actual:?}, not {notional} and {capital}"
    );
}

#[test]
fn a_pt_order_and_the_yt_order_on_the_same_side_share_notional_but_not_capital() {
    let price = pt_price(0.075);
    // Selling PT and buying YT both quote the long yield side.
    for (instrument, side, price_of_order, long) in [
        (PT, Side::Sell, price, true),
        (PT, Side::Buy, price, false),
        (YT, Side::Buy, 1.0 - price, true),
        (YT, Side::Sell, 1.0 - price, false),
    ] {
        let mut sim = metered(1);
        rest(&mut sim, T - 1, instrument, side, price_of_order);
        sim.advance_to(T);
        let [sample] = sim.reward_samples() else {
            panic!("one sample");
        };
        let (paid, other) = if long {
            (sample.long, sample.short)
        } else {
            (sample.short, sample.long)
        };
        assert_close(paid, 200.0 * price, 200.0 * price_of_order);
        assert_eq!(other, QualifyingOrders::default());
    }
}

#[test]
fn each_side_has_its_own_range() {
    // 8.5% is in range for makers who buy PT, not for those who sell it.
    for (side, pays) in [(Side::Sell, false), (Side::Buy, true)] {
        let mut sim = metered(1);
        rest(&mut sim, T - 1, PT, side, pt_price(0.085));
        sim.advance_to(T);
        let sample = sim.reward_samples()[0];
        assert_eq!(sample.long, QualifyingOrders::default());
        assert_eq!(sample.short.notional > 0.0, pays);
    }
}

#[test]
fn pt_and_yt_orders_of_one_side_add_up() {
    let mut sim = metered(1);
    let price = pt_price(0.075);
    rest(&mut sim, T - 1, PT, Side::Sell, price);
    rest(&mut sim, T - 1, YT, Side::Buy, 1.0 - price);
    sim.advance_to(T);
    assert_close(sim.reward_samples()[0].long, 400.0 * price, 200.0);
}

#[test]
fn the_others_are_the_recorded_levels_up_to_the_edge_of_each_range() {
    // Pendle rounds the yields it shows, down for makers who buy yield and up for
    // those who sell it. So a maker at 7.0004% shows at 7.000%, and one right at
    // the edge can show one step past it.
    let mut sim = metered(1);
    sim.on_book_snapshot(&image(
        T - 1,
        &[(0.075, 2.0), (0.069_99, 20.0), (0.069_98, 200.0)],
        &[(0.08, 1.0), (0.090_01, 10.0), (0.090_02, 100.0)],
    ));
    // Ours do not count among the others.
    rest(&mut sim, T - 1, PT, Side::Sell, pt_price(0.075));
    sim.advance_to(T);
    let sample = sim.reward_samples()[0];
    let long = 2.0 * pt_price(0.075) + 20.0 * pt_price(0.07);
    let short = pt_price(0.08) + 10.0 * pt_price(0.09);
    assert!((sample.long.others - long).abs() < 1e-3, "{sample:?}");
    assert!((sample.short.others - short).abs() < 1e-3, "{sample:?}");
}

#[test]
fn nothing_is_earned_before_the_first_book() {
    let mut sim = market(free());
    sim.meter_rewards([ranges(T)].into());
    rest(&mut sim, T - 1, PT, Side::Sell, pt_price(0.075));
    sim.advance_to(T);
    assert_eq!(sim.reward_samples(), [RewardSample::default()]);
}

#[test]
fn a_sample_counts_only_what_rests_at_its_time() {
    let price = pt_price(0.075);
    let mut sim = metered(4);
    // Submitted after the first sample, filled in part after the second and
    // canceled after the third, all before the simulator advances again.
    rest(&mut sim, T + SEC / 2, PT, Side::Sell, price);
    sim.advance_to(T + 3 * SEC / 2);
    sim.on_market_data_update(&print(T + SEC / 2, Side::Buy, 0.075, 50.0));
    sim.cancel_order(T + 5 * SEC / 2, GenericCancel::new(PT, None))
        .unwrap();
    sim.advance_to(T + 10 * SEC);

    let notional: Vec<_> = sim
        .reward_samples()
        .iter()
        .map(|sample| sample.long.notional.round())
        .collect();
    let full = (200.0 * price).round();
    assert_eq!(notional, [0.0, full, (150.0 * price).round(), 0.0]);
}

#[test]
fn what_trades_and_our_own_iocs_took_no_longer_competes() {
    let price = pt_price(0.075);
    let books = |sim: &mut OrderBookExchangeSimulator, at: Timestamp, size: f64| {
        sim.on_book_snapshot(&image(at, &[(0.075, size)], &[(0.12, 1_000.0)]));
    };
    let others = |sim: &OrderBookExchangeSimulator| -> Vec<f64> {
        sim.reward_samples()
            .iter()
            .map(|sample| (sample.long.others / price).round())
            .collect()
    };
    let take = |sim: &mut OrderBookExchangeSimulator, at: Timestamp| {
        let mut request = order(at, "ioc", PT, Side::Buy, price + 1e-4, 90.0);
        request.order_type = OrderType::Ioc;
        request.time_in_force = TimeInForce::Ioc;
        sim.submit(request).unwrap();
    };

    // The recorded book never shows our IOC, so what it took stays gone, until
    // the level shrinks below it.
    let mut sim = metered(4);
    books(&mut sim, T - 10, 100.0);
    take(&mut sim, T + 1);
    books(&mut sim, T + SEC + 1, 100.0);
    sim.advance_to(T + 2 * SEC);
    books(&mut sim, T + 2 * SEC + 1, 40.0);
    books(&mut sim, T + 2 * SEC + 2, 100.0);
    sim.advance_to(T + 3 * SEC);
    assert_eq!(others(&sim), [100.0, 10.0, 10.0, 60.0]);

    // A trade is gone until the book shows it.
    let mut sim = metered(3);
    books(&mut sim, T - 10, 100.0);
    sim.advance_to(T);
    sim.on_market_data_update(&print(T + 1 - SEC, Side::Buy, 0.075, 90.0));
    sim.advance_to(T + SEC);
    books(&mut sim, T + SEC + 1, 25.0);
    sim.advance_to(T + 2 * SEC);
    assert_eq!(others(&sim), [100.0, 10.0, 25.0]);
}
