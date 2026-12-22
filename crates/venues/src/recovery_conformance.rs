//! Black-box recovery contract for live workers. The fake account changes only
//! on wire requests and explicit fills. Worker events never update its state.

use crate::WorkerVenue;
use monte_core::Side;
use monte_execution::{
    CancelOrderRequest, ExecutionVenue, OrderEvent, RejectReason, SubmitOrderRequest,
};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CancelFault {
    // Sever the connection before or after applying the cancel.
    Before,
    After,
}

#[derive(Default, Debug)]
pub(crate) struct Account {
    pub placements: Vec<(String, String)>, // venue ID, client ID
    pub open: bool,
    pub hidden: bool,
    pub fail_next_read: bool,
    pub empty_reads: usize,
    pub cancels: Vec<String>,
    pub cancel_fault: Option<CancelFault>,
}

impl Account {
    // Scenarios have at most one live order. Every submit commits, but its
    // HTTP reply is a gateway error, including any accidental resubmission.
    pub fn place(&mut self, venue_id: String, client_id: String) -> Option<&(String, String)> {
        let fill_previous = self.open;
        self.placements.push((venue_id, client_id));
        self.open = true;
        // Execute the previous buy as the next placement reaches the venue.
        fill_previous.then(|| &self.placements[self.placements.len() - 2])
    }

    pub fn snapshot(&mut self) -> Option<&(String, String)> {
        if self.hidden && self.open {
            self.empty_reads += 1;
        }
        (self.open && !self.hidden).then(|| self.placements.last().unwrap())
    }

    pub fn cancel(&mut self, id: &str, by_client_id: bool) -> bool {
        self.cancels.push(id.to_owned());
        let fault = self.cancel_fault.take();
        let (venue, client) = self.placements.last().unwrap();
        let expected = if by_client_id { client } else { venue };
        if fault != Some(CancelFault::Before) && id == expected {
            self.open = false;
        }
        fault.is_some()
    }
}

pub(crate) trait Fixture: Sized {
    fn connect() -> (Self, WorkerVenue);
    fn buy(id: &str) -> SubmitOrderRequest;
    fn account<R>(&self, f: impl FnOnce(&mut Account) -> R) -> R;
}

fn next(venue: &mut WorkerVenue) -> OrderEvent {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        venue.check_health().unwrap();
        let mut events = venue.poll();
        if !events.is_empty() {
            assert_eq!(events.len(), 1, "unexpected extra events: {events:?}");
            return events.pop().unwrap();
        }
        assert!(
            Instant::now() < deadline,
            "worker did not resolve the request"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

// A worker can report an event before finishing its position check. Only a
// local refusal proves it is safe to retry. Never retry a lost wire reply.
fn when_ready(venue: &mut WorkerVenue, send: impl Fn(&mut WorkerVenue)) -> OrderEvent {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        send(venue);
        let event = next(venue);
        match event {
            OrderEvent::Rejected {
                reason: RejectReason::Reconnecting(_),
                ..
            }
            | OrderEvent::CancelRejected {
                reason: RejectReason::Reconnecting(_),
                ..
            } => {
                assert!(Instant::now() < deadline, "stuck recovering: {event:?}");
            }
            _ => return event,
        }
    }
}

fn accepted<F: Fixture>(fake: &F, event: OrderEvent, id: &str, count: usize) {
    let OrderEvent::Accepted {
        internal_order_id,
        venue_order_id,
        ..
    } = event
    else {
        panic!("expected acceptance of {id}: {event:?}");
    };
    assert_eq!(internal_order_id.as_str(), id);
    fake.account(|a| {
        assert_eq!(a.placements.len(), count, "{a:?}");
        assert!(a.open && !a.hidden, "{a:?}");
        assert_eq!(venue_order_id.as_str(), a.placements.last().unwrap().0);
    });
}

pub(crate) fn missed_fill<F: Fixture>() {
    let (fake, mut venue) = F::connect();
    let expected = F::buy("first");
    venue.submit(expected.clone()).unwrap();
    accepted(&fake, next(&mut venue), "first", 1);
    fake.account(|a| a.hidden = true);
    let fill = when_ready(&mut venue, |v| v.submit(F::buy("pending")).unwrap());
    assert!(
        matches!(&fill, OrderEvent::Filled {
        internal_order_id, side: Side::Buy, quantity, price, left_book: true, ..
    } if internal_order_id.as_str() == "first" && *quantity == expected.quantity && *price == expected.price),
        "{fill:?}"
    );
    venue.submit(F::buy("blocked")).unwrap();
    let refusal = next(&mut venue);
    assert!(
        matches!(&refusal, OrderEvent::Rejected {
        internal_order_id, reason: RejectReason::Reconnecting(_), ..
    } if internal_order_id.as_str() == "blocked"),
        "{refusal:?}"
    );
    fake.account(|a| {
        assert!(a.empty_reads > 0);
        assert_eq!(a.placements.len(), 2);
        a.hidden = false;
    });
    accepted(&fake, next(&mut venue), "pending", 2);
    // Force another history replay and prove the worker resumed.
    cancel(&fake, &mut venue, "pending", CancelFault::After);
    shutdown(venue);
    fake.account(|a| assert!(!a.open && a.placements.len() == 2, "{a:?}"));
}

fn cancel<F: Fixture>(fake: &F, venue: &mut WorkerVenue, id: &str, fault: CancelFault) {
    let buy = F::buy(id);
    let (venue_id, count) = fake.account(|a| {
        a.cancel_fault = Some(fault);
        (a.placements.last().unwrap().0.clone(), a.cancels.len())
    });
    let event = when_ready(venue, |v| {
        v.cancel(CancelOrderRequest {
            timestamp: 0,
            internal_order_id: buy.internal_order_id.clone(),
            actor_id: buy.actor_id.clone(),
            instrument: buy.instrument.clone(),
            venue_order_id: Some(venue_id.clone().into()),
            side: buy.side,
        })
        .unwrap()
    });
    assert_eq!(event.internal_order_id().as_str(), id);
    assert!(
        matches!(
            (fault, &event),
            (CancelFault::Before, OrderEvent::CancelRejected { .. })
                | (CancelFault::After, OrderEvent::CancelAccepted { .. })
        ),
        "{fault:?}: {event:?}"
    );
    fake.account(|a| {
        assert_eq!(a.cancels.len(), count + 1, "{a:?}");
        assert_eq!(a.open, fault == CancelFault::Before);
    });
}

pub(crate) fn lost_cancel<F: Fixture>() {
    let (fake, mut venue) = F::connect();
    venue.submit(F::buy("resting")).unwrap();
    accepted(&fake, next(&mut venue), "resting", 1);
    cancel(&fake, &mut venue, "resting", CancelFault::Before);
    cancel(&fake, &mut venue, "resting", CancelFault::After);
    shutdown(venue);
    fake.account(|a| {
        assert_eq!(a.placements.len(), 1);
        assert_eq!(a.cancels.len(), 2);
        assert_eq!(a.cancels[0], a.cancels[1]);
    });
}

fn shutdown(venue: WorkerVenue) {
    // Join before draining so a late duplicate cannot escape the assertions.
    let mut venue = venue.with_verified_shutdown();
    venue.verify_shutdown().unwrap();
    let extra = venue.poll();
    assert!(extra.is_empty(), "unexpected events: {extra:?}");
}

pub(crate) fn failed_read<F: Fixture>() {
    let (fake, mut venue) = F::connect();
    fake.account(|a| a.fail_next_read = true);
    venue.submit(F::buy("retry")).unwrap();
    accepted(&fake, next(&mut venue), "retry", 1);
    shutdown(venue);
    fake.account(|a| {
        assert!(!a.fail_next_read && !a.open, "{a:?}");
        assert_eq!(a.placements.len(), 1);
    });
}

/// Run several order lifetimes on one session. A lost cancel before commit
/// keeps the same order live, while a loss after commit requires a new ID.
/// Shrinking the sequence preserves those preconditions.
pub(crate) fn cancel_sequence<F: Fixture>(committed: &[bool]) {
    let (fake, mut venue) = F::connect();
    let mut placements = 0;
    let mut resting = None;
    for &applied in committed {
        let id = resting.get_or_insert_with(|| {
            placements += 1;
            let id = format!("order-{placements}");
            let event = when_ready(&mut venue, |v| v.submit(F::buy(&id)).unwrap());
            accepted(&fake, event, &id, placements);
            id
        });
        let fault = if applied {
            CancelFault::After
        } else {
            CancelFault::Before
        };
        cancel(&fake, &mut venue, id, fault);
        if applied {
            resting = None;
        }
    }
    shutdown(venue);
    fake.account(|a| {
        assert_eq!(a.placements.len(), placements, "{a:?}");
        assert!(!a.open, "shutdown left an order resting: {a:?}");
    });
}

macro_rules! recovery_suite {
    ($fake:ty) => {
        proptest::proptest! {
            // Each case boots real HTTP and WebSocket servers and a live worker.
            #![proptest_config(proptest::test_runner::Config::with_cases(8))]
            #[test]
            fn recovery_conformance_cancel_sequence(
                committed in proptest::collection::vec(proptest::bool::ANY, 1..=6)
            ) {
                crate::recovery_conformance::cancel_sequence::<$fake>(&committed);
            }
        }
        #[test]
        fn recovery_conformance_failed_read_then_shutdown() {
            crate::recovery_conformance::failed_read::<$fake>();
        }
        #[test]
        fn recovery_conformance_missed_fill_during_uncertain_submit() {
            crate::recovery_conformance::missed_fill::<$fake>();
        }
        #[test]
        fn recovery_conformance_lost_cancel_before_and_after_commit() {
            crate::recovery_conformance::lost_cancel::<$fake>();
        }
    };
}
pub(crate) use recovery_suite;
