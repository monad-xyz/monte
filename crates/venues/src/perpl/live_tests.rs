//! Real orders through the venue on mainnet, as the runtime starts it: the
//! RPC transport on its worker thread. Ignored: each needs a funded Perpl
//! account's key in `PERPL_TEST_KEY`, and `RPC_URL` (Monad's public RPC by
//! default). The account must have no resting orders, and should hold no
//! position in MON.

use super::tests::{params, submit};
use super::*;
use crate::evm::abi::{encode_call, uint_word};
use crate::evm::fees::FeeCaps;
use crate::evm::transport::JsonRpc;
use crate::worker::WorkerVenue;
use monte_core::{InternalOrderId, OrderType, Side, TimeInForce, VenueOrderId};
use monte_execution::{
    CancelOrderRequest, ExecutionVenue, OrderEvent, ReplaceOrderRequest, SubmitOrderRequest,
};
use std::time::{Duration, Instant};

fn rpc_url() -> String {
    std::env::var("RPC_URL").unwrap_or_else(|_| "https://rpc.monad.xyz".into())
}

/// The venue the runtime would build for MON at 5x.
fn start() -> WorkerVenue {
    let params = PerplMarketParams::fetch(
        &rpc_url(),
        crate::evm::chains::MONAD_CHAIN_ID,
        DEFAULT_EXCHANGE,
        params().perp_id,
        params().instrument,
    )
    .unwrap();
    let config = PerplRpcConfig {
        rpc_url: rpc_url(),
        private_key_hex: std::env::var("PERPL_TEST_KEY").expect("set PERPL_TEST_KEY"),
        exchange_address: DEFAULT_EXCHANGE.into(),
        chain_id: crate::evm::chains::MONAD_CHAIN_ID,
        fees: FeeCaps::default(),
        pending_timeout: Duration::from_secs(30),
    };
    let venue = PerplExecutionVenue::from_rpc(config, params, 500).unwrap();
    spawn_perpl_live_venue(venue, PerplLiveSettings::default()).unwrap()
}

/// MON's mark price in raw units.
fn mark() -> u128 {
    let data = JsonRpc::new(rpc_url(), Some(Duration::from_secs(30)))
        .unwrap()
        .eth_call(
            DEFAULT_EXCHANGE,
            &encode_call("getPerpetualInfo(uint256)", &[uint_word(10)]),
        )
        .unwrap();
    abi::read_u128(&data[32 + 11 * 32..32 + 12 * 32]).unwrap()
}

fn price(raw: u128) -> f64 {
    params().price(raw)
}

/// Poll until `count` events have arrived, printing each.
fn events(venue: &mut WorkerVenue, count: usize) -> Vec<OrderEvent> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut events = Vec::new();
    while events.len() < count {
        venue.check_health().unwrap();
        assert!(
            Instant::now() < deadline,
            "timed out; events so far: {events:?}"
        );
        for event in venue.poll() {
            println!("{event:?}");
            events.push(event);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    events
}

fn cancel(id: &str, venue_order_id: &VenueOrderId) -> CancelOrderRequest {
    CancelOrderRequest {
        timestamp: 0,
        internal_order_id: InternalOrderId::from(id),
        venue_order_id: Some(venue_order_id.clone()),
        actor_id: submit(Side::Buy).actor_id,
        instrument: params().instrument,
        side: Side::Buy,
    }
}

/// A post-only buy rests, a change moves it in place, a change across the
/// book is refused and leaves it resting, and a cancel takes it off.
#[test]
#[ignore = "trades on the Perpl mainnet exchange"]
fn a_resting_order_rests_changes_and_cancels_on_mainnet() {
    let mark = mark();
    let mut venue = start();
    venue
        .submit(SubmitOrderRequest {
            internal_order_id: InternalOrderId::from("rest"),
            price: price(mark * 7 / 10),
            ..submit(Side::Buy)
        })
        .unwrap();
    let placed = events(&mut venue, 1);
    let OrderEvent::Accepted { venue_order_id, .. } = &placed[0] else {
        panic!("{placed:?}");
    };
    let venue_order_id = venue_order_id.clone();

    let change = |child: &str, parent: &str, raw: u128| ReplaceOrderRequest {
        cancel: cancel(parent, &venue_order_id),
        submit: SubmitOrderRequest {
            internal_order_id: InternalOrderId::from(child),
            price: price(raw),
            quantity: 1200.0,
            ..submit(Side::Buy)
        },
    };
    venue
        .replace(change("changed", "rest", mark * 7 / 10 + 10))
        .unwrap();
    let changed = events(&mut venue, 2);
    assert!(
        matches!(
            &changed[..],
            [OrderEvent::CancelAccepted { .. }, OrderEvent::Accepted { venue_order_id: id, .. }]
                if *id == venue_order_id
        ),
        "{changed:?}"
    );

    venue
        .replace(change("crossing", "changed", mark * 13 / 10))
        .unwrap();
    let crossing = events(&mut venue, 2);
    assert!(
        matches!(
            &crossing[..],
            [OrderEvent::CancelRejected { .. }, OrderEvent::Rejected { reason, .. }]
                if reason.message().contains("Perpl request failed")
        ),
        "{crossing:?}"
    );

    venue.cancel(cancel("changed", &venue_order_id)).unwrap();
    let cancelled = events(&mut venue, 1);
    assert!(
        matches!(&cancelled[..], [OrderEvent::CancelAccepted { .. }]),
        "{cancelled:?}"
    );
}

/// An IOC buy and then an IOC sell of the same small size fill against the
/// book, leaving the account flat.
#[test]
#[ignore = "trades on the Perpl mainnet exchange"]
fn an_ioc_round_trip_fills_on_mainnet() {
    let mark = mark();
    let mut venue = start();
    let ioc = |id: &str, side: Side, raw: u128| SubmitOrderRequest {
        internal_order_id: InternalOrderId::from(id),
        side,
        order_type: OrderType::Ioc,
        time_in_force: TimeInForce::Ioc,
        price: price(raw),
        quantity: 100.0,
        post_only: false,
        ..submit(side)
    };
    for (id, side, limit) in [
        ("buy", Side::Buy, mark * 11 / 10),
        ("sell", Side::Sell, mark * 9 / 10),
    ] {
        venue.submit(ioc(id, side, limit)).unwrap();
        // Accepted, then at least one fill; any expiry follows in the same
        // receipt.
        let mut seen = events(&mut venue, 2);
        std::thread::sleep(Duration::from_millis(500));
        seen.extend(venue.poll());
        let filled: f64 = seen
            .iter()
            .filter_map(|event| match event {
                OrderEvent::Filled { quantity, .. } => Some(*quantity),
                _ => None,
            })
            .sum();
        assert_eq!(filled, 100.0, "{id}: {seen:?}");
    }
}
