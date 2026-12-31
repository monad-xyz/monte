//! Decoder tests over event payloads captured from Sui mainnet
//! (checkpoints 353942578 to 353942596), checked against the JSON the
//! full node renders for the same events.

use monte_core::Side;

use super::events::*;

fn event_type(name: &str) -> String {
    format!("{EVENTS_MODULE}::{name}")
}

fn decode(name: &str, hex_chunks: &[&str]) -> PerpsEvent {
    let bytes = hex::decode(hex_chunks.concat()).expect("valid hex");
    decode_event(&event_type(name), &bytes)
        .expect("decodes")
        .expect("a book event")
}

const POSTED: &[&str] = &[
    "82a38960815f6983bbc50160723dbe774a37b8b88962bc8661ae9d8c3890935e1806000000000000b74c4400",
    "0000000040b65c998f060000003828850100000000000135380359a201000000000000000010ff36114621f5",
    "86010000000000000000000000000000000000000000000001c06c5def8e060000",
];

const CANCELED: &[&str] = &[
    "82a38960815f6983bbc50160723dbe774a37b8b88962bc8661ae9d8c3890935e180600000000000070278501",
    "00000000b14c44000000000050a1d79b8f060000000001e82c5c268f060000",
];

const MAKERS_BID: &[&str] = &[
    "01dc6c56990c660a57ac5f8a4f66238be7d09365dc181a79abdbe400c28a7273053601000000000000330100",
    "0000000000f8395c0000000000cffa506fdeffffff0030ad2b1a000000000000000000000000000000000000",
    "000000000000000000000000000000000000000000000000000000000000000000000038a4fc0697c1f4ffff",
    "ffffffffffffffffffffffffffffffffffffffffffffffd5593178d1ff83ce07000000000000000000000000",
    "0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
    "0148555a8721000000",
];

const MAKERS_ASK: &[&str] = &[
    "01a4cd7737ad09d4e6c8377b7efa88258ef13d5ded76021579ae40418f4207dd23dc08000000000000a20800",
    "0000000000f76c9d0100000000a0ce72000000000000004b2cccd50400000000000000000000000000000000",
    "000000660ef0586bda30fdffffffffffffffffffffffffffffffffffffffffffffffff00c9b58f04e5f8ffff",
    "ffffffffffffffffffffffffffffffffffffffffffffffb8f8b16197bf1a0000000000000000000000000000",
    "0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
    "01dcc4720000000000",
];

const TAKER: &[&str] = &[
    "dc6c56990c660a57ac5f8a4f66238be7d09365dc181a79abdbe400c28a727305330100000000000000000000",
    "00000000000000000000000000000000000000000000000000000000083a1ec1b03165000000000000000000",
    "0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
    "000000000000e087b5d6e3170600000000000000000000000000000000000000000000000000696226fec86b",
    "6e03000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
    "0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
    "00d5593178d1ff83ce070000000000000000000000000000000000000000000000",
];

fn market(hex_id: &str) -> MarketId {
    MarketId::from_hex(hex_id).expect("valid market id")
}

#[test]
fn decodes_a_posted_order() {
    let PerpsEvent::PostedOrder(order) = decode("PostedOrder", POSTED) else {
        panic!("not a PostedOrder");
    };
    assert_eq!(
        order.market,
        market("0x82a38960815f6983bbc50160723dbe774a37b8b88962bc8661ae9d8c3890935e")
    );
    assert_eq!(order.account_id, 1560);
    assert_eq!(order.order_id, 133071548149779184663952101756087);
    assert_eq!(order.client_order_id, None);
    assert_eq!(order.order_size, 25_503_800);
    assert!(!order.reduce_only);
    assert_eq!(order.expiration_timestamp_ms, Some(1_796_789_712_949));
    assert_eq!(order.integrator_id, None);
    assert_eq!(order.integrator_fee_rate, 0);
    assert!((order.mark_price.to_f64() - 7211.893665).abs() < 1e-9);
    assert_eq!(order.book_price, Some(7_210_971_000_000));

    // An ask resting above the mark.
    assert_eq!(order_side(order.order_id), Side::Sell);
    assert_eq!(order_price_raw(order.order_id), 7213823080000);
    assert_eq!(raw_to_f64(order_price_raw(order.order_id)), 7213.82308);
    assert_eq!(order_counter(order.order_id), 4476087);
}

#[test]
fn decodes_a_canceled_order() {
    let PerpsEvent::CanceledOrder(order) = decode("CanceledOrder", CANCELED) else {
        panic!("not a CanceledOrder");
    };
    assert_eq!(order.account_id, 1560);
    assert_eq!(order.size, 25_503_600);
    assert_eq!(order.order_id, 133072315718800091718394843516081);
    assert_eq!(order.client_order_id, None);
    assert_eq!(order.cancelation_reason, 0);
    assert_eq!(order.book_price, Some(7_211_893_665_000));
    assert_eq!(order_side(order.order_id), Side::Sell);
}

#[test]
fn decodes_a_fill_of_a_resting_bid() {
    let PerpsEvent::FilledMakerOrders(event) = decode("FilledMakerOrders", MAKERS_BID) else {
        panic!("not FilledMakerOrders");
    };
    assert_eq!(event.book_price, Some(144_004_765_000));
    let [fill] = event.fills.as_slice() else {
        panic!("expected one fill");
    };
    assert_eq!(
        fill.market,
        market("0xdc6c56990c660a57ac5f8a4f66238be7d09365dc181a79abdbe400c28a727305")
    );
    assert_eq!(fill.maker_account_id, 310);
    assert_eq!(fill.taker_account_id, 307);
    assert_eq!(fill.order_id, 340282364261631672544222342882887743992);
    assert_eq!(fill.filled_size, 439_070_000);
    assert_eq!(fill.remaining_size, 0);
    assert_eq!(fill.canceled_size, 0);
    assert_eq!(fill.cancelation_reason, None);
    assert_eq!(fill.pnl.to_f64(), 0.0);
    // A rebate: maker fees are negative.
    assert!(fill.maker_fees.is_negative());
    assert!((fill.maker_fees.to_f64() + 0.003164845319085).abs() < 1e-12);
    assert!((fill.mark_price.to_f64() - 144.00822738485886).abs() < 1e-9);

    // The bid's price is stored inverted, so the best bid has the least ID.
    // 144.16131 is the taker's quote over base in the same transaction
    // (`decodes_the_taker_side_of_a_match`): 63.2969063817 / 0.43907.
    assert_eq!(order_side(fill.order_id), Side::Buy);
    assert_eq!(order_price_raw(fill.order_id), 144_161_310_000);
}

#[test]
fn decodes_a_fill_of_a_resting_ask() {
    let PerpsEvent::FilledMakerOrders(event) = decode("FilledMakerOrders", MAKERS_ASK) else {
        panic!("not FilledMakerOrders");
    };
    assert_eq!(event.book_price, Some(7_521_500));
    let fill = &event.fills[0];
    assert_eq!(fill.maker_account_id, 2268);
    assert_eq!(fill.taker_account_id, 2210);
    assert_eq!(fill.filled_size, 5_316_300_000_000);
    assert_eq!(order_side(fill.order_id), Side::Sell);
    assert_eq!(order_price_raw(fill.order_id), 7_524_000);
    assert!(fill.pnl.is_negative());
}

#[test]
fn decodes_the_taker_side_of_a_match() {
    let PerpsEvent::FilledTakerOrder(taker) = decode("FilledTakerOrder", TAKER) else {
        panic!("not a FilledTakerOrder");
    };
    assert_eq!(taker.taker_account_id, 307);
    assert_eq!(taker.taker_pnl.to_f64(), 0.0);
    assert!((taker.taker_fees.to_f64() - 0.028483607871765).abs() < 1e-15);
    // The taker sold 0.43907 into the bid above, for 63.2969 quote.
    assert_eq!(taker.base_asset_delta_ask.to_f64(), 0.43907);
    assert!((taker.quote_asset_delta_ask.to_f64() - 63.2969063817).abs() < 1e-9);
    assert_eq!(taker.base_asset_delta_bid.to_f64(), 0.0);
    assert_eq!(taker.quote_asset_delta_bid.to_f64(), 0.0);
}

#[test]
fn ignores_events_that_do_not_touch_a_book() {
    for other in [
        event_type("SettledFunding"),
        event_type("AllocatedCollateral"),
        // Another package's event of the same name.
        "0x2::events::PostedOrder".to_owned(),
        // A module whose name only starts the same way.
        format!("{EVENTS_MODULE}_v2::PostedOrder"),
    ] {
        assert_eq!(decode_event(&other, &[1, 2, 3]), Ok(None), "{other}");
    }
}

#[test]
fn rejects_a_payload_whose_layout_changed() {
    let mut bytes = hex::decode(CANCELED.concat()).unwrap();
    bytes.push(0);
    assert!(decode_event(&event_type("CanceledOrder"), &bytes).is_err());
    bytes.truncate(40);
    assert!(decode_event(&event_type("CanceledOrder"), &bytes).is_err());
}
