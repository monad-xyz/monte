//! Offline differential check for the real Extended worker. Each session owns
//! a dedicated current-thread runtime. Capture decoded inputs before the
//! tracker sees them and replay only after the worker has made its decision.
//! No model output is sent to the worker, fake exchange or strategy.
use super::*;
use crate::extended::{MarketKind, OrderTracker, WsOrder, WsTrade};
use crate::worker::WorkerCommand;
use monte_execution::{OrderEvent, RejectReason};
use std::cell::RefCell;

mod evidence;
use evidence::Evidence;

thread_local! {
    static TRACE: RefCell<Option<Trace>> = const { RefCell::new(None) };
}

struct Trace {
    evidence: Evidence,
    orders: Vec<Order>,
    records: Vec<Record>,
}

#[derive(Debug)]
pub(crate) enum Record {
    Connected,
    Retry,
    Open(Vec<WsOrder>),
    History(Vec<WsOrder>),
    Trades(Vec<WsTrade>),
    Socket(Vec<WsOrder>, Vec<WsTrade>),
    Poll,
    Ready(bool),
    Position(f64),
    Arm,
    Armed,
    Switch(u64),
    Submit(Id),
    Cancel(Id),
    Event(OrderEvent),
    ShutdownRequested,
    Sweep,
    Remaining(Option<usize>),
    Shutdown,
    Resumed,
    Fatal { error: String, expired: bool },
}

pub(crate) fn begin(
    tracker: &OrderTracker,
    market: &str,
    step: f64,
    starting_position: f64,
    kind: MarketKind,
) {
    let (evidence, orders) = Evidence::seed(tracker, market, step, starting_position, kind);
    TRACE.with_borrow_mut(|slot| {
        assert!(slot.is_none());
        *slot = Some(Trace {
            evidence,
            orders,
            records: vec![],
        });
    });
}

pub(crate) fn record(record: Record) {
    TRACE.with_borrow_mut(|slot| {
        if let Some(trace) = slot {
            trace.records.push(record);
        }
    });
}

pub(crate) fn socket(orders: Option<&[WsOrder]>, trades: Option<&[WsTrade]>) {
    if orders.is_some() || trades.is_some() {
        record(Record::Socket(
            orders.unwrap_or_default().to_vec(),
            trades.unwrap_or_default().to_vec(),
        ));
    }
}

pub(crate) fn event(event: &OrderEvent) {
    TRACE.with_borrow_mut(|slot| {
        if let Some(trace) = slot {
            trace.records.push(Record::Event(event.clone()));
        }
    });
}

pub(crate) fn command(command: &WorkerCommand) {
    match command {
        WorkerCommand::Submit(req) => record(Record::Submit(req.internal_order_id.clone())),
        WorkerCommand::Cancel(req) => record(Record::Cancel(req.internal_order_id.clone())),
        WorkerCommand::CancelAll(reqs) => {
            for req in reqs {
                record(Record::Cancel(req.internal_order_id.clone()));
            }
        }
        WorkerCommand::Replace(req) => {
            record(Record::Cancel(req.cancel.internal_order_id.clone()));
            record(Record::Submit(req.submit.internal_order_id.clone()));
        }
    }
}

pub(crate) fn finish(end: Record) {
    let mut trace = TRACE
        .with_borrow_mut(Option::take)
        .expect("missing Extended recovery trace");
    trace.records.push(end);
    trace.verify();
}

// Compare actual strategy-visible outcomes. The worker uses timestamps and
// prices, while the model uses size steps and stable exchange identifiers.
fn compare(expected: &[Action], actual: &[&OrderEvent], evidence: &Evidence, ledger: &Ledger) {
    assert_eq!(
        expected.len(),
        actual.len(),
        "event count differs: model {expected:?}, worker {actual:?}"
    );
    for (action, event) in expected.iter().zip(actual) {
        let id = event.internal_order_id();
        let agrees = match (action, event) {
            (Action::Accepted(order, venue), OrderEvent::Accepted { venue_order_id, .. }) => {
                id == order && venue == venue_order_id
            }
            (
                Action::Filled(fill),
                OrderEvent::Filled {
                    fill_id,
                    quantity,
                    side,
                    ..
                },
            ) => {
                id == &fill.order
                    && fill_id == &fill.trade
                    && evidence.qty(*quantity) == fill.quantity
                    && ledger.orders[id].side == *side
            }
            (Action::Expired(order), OrderEvent::Expired { .. })
            | (Action::Cancel(order, CancelOutcome::Accepted), OrderEvent::CancelAccepted { .. })
            | (
                Action::RefuseSubmit(order),
                OrderEvent::Rejected {
                    reason: RejectReason::Reconnecting(_),
                    ..
                },
            )
            | (
                Action::RefuseCancel(order),
                OrderEvent::CancelRejected {
                    reason: RejectReason::Reconnecting(_) | RejectReason::BatchRolledBack,
                    ..
                },
            ) => id == order,
            (Action::Rejected(order), OrderEvent::Rejected { reason, .. }) => {
                id == order && !matches!(reason, RejectReason::Reconnecting(_))
            }
            (
                Action::Cancel(order, CancelOutcome::Retryable),
                OrderEvent::CancelRejected { reason, .. },
            ) => {
                id == order
                    && !matches!(
                        reason,
                        RejectReason::OrderAlreadyFilled
                            | RejectReason::ModifyFillPending
                            | RejectReason::Reconnecting(_)
                    )
            }
            _ => false,
        };
        assert!(agrees, "Extended model {action:?}, worker {event:?}");
    }
}

impl Trace {
    fn verify(self) {
        let Self {
            orders,
            mut evidence,
            records,
        } = self;
        let budget = 1;
        let config = Config {
            policy: Policy::Keep,
            rearm: true,
            reconnect_ns: budget,
            settle_ns: budget,
        };
        let (mut model, initial) =
            RecoveryManager::start(config, 0, evidence.position, orders, vec![]);
        assert_eq!(initial, [Action::Request(1, Step::Connect)]);
        let mut expected = vec![];
        let mut actual = vec![];
        let mut refusals = vec![];
        let mut rejected = vec![];
        let mut sweeps = 0;
        let mut arm = None;
        let mut armed = false;
        let mut remaining = None;
        let mut disarmed = false;
        let mut position_mismatch = false;
        let mut pass = None;
        let mut absent_cancel = None;
        let mut account_fault = false;
        // Use logical time for evidence ordering. Only a real expiry advances
        // the clock to the deadline, so a slow test runner cannot change it.
        for (index, record) in records.iter().enumerate() {
            let token = model.sequence;
            let actions = match record {
                Record::Connected => model.apply(0, Input::Reply(token, Reply::Connected)),
                Record::Retry => model.apply(0, Input::Reply(token, Reply::Failed)),
                Record::Open(_) | Record::History(_) | Record::Trades(_) | Record::Socket(..) => {
                    if evidence.observe(record, &model.ledger).is_err() {
                        account_fault = true;
                        model.apply(0, Input::AccountFault)
                    } else if matches!(record, Record::Socket(..))
                        && evidence.buffered()
                        && model.pending == Some(Step::Arm)
                    {
                        model.apply(0, Input::AccountChanged)
                    } else {
                        continue;
                    }
                }
                Record::Poll => {
                    armed = false;
                    assert_eq!(
                        model.pending,
                        Some(Step::Read),
                        "unexpected poll at {index}"
                    );
                    let snapshot = evidence.snapshot(&model.ledger);
                    pass = Some(snapshot.clone());
                    let empty = snapshot.book_empty == Some(true)
                        && snapshot.history_complete
                        && snapshot.orders.is_empty();
                    let actions = model.apply(0, Input::Reply(token, Reply::Snapshot(snapshot)));
                    position_mismatch = false;
                    // Extended infers a lost cancel from absence after the
                    // final checks. The model requires a terminal report.
                    absent_cancel = None;
                    if empty && model.pending == Some(Step::Read) {
                        let mut active = model.ledger.orders.values().filter(|o| o.active());
                        if let Some(order) = active.next()
                            && active.next().is_none()
                            && order.cancel_pending
                            && order.venue().is_some()
                        {
                            absent_cancel = Some(order.id.clone());
                        }
                    }
                    actions
                }
                Record::Ready(ready) => {
                    compare(&expected, &actual, &evidence, &model.ledger);
                    expected.clear();
                    actual.clear();
                    let snapshot = pass.as_ref().expect("ready without a poll");
                    let settled = model.ledger.settled(snapshot, true);
                    assert_eq!(
                        *ready,
                        settled || absent_cancel.is_some(),
                        "order readiness differs on pass {index}: {snapshot:?}"
                    );
                    continue;
                }
                Record::Position(live) => {
                    let mut snapshot = pass.take().expect("position without a poll");
                    assert!(evidence.perp());
                    if evidence.buffered() {
                        // A socket report during the position read invalidates this pass.
                        model.apply(0, Input::AccountChanged)
                    } else {
                        // Complete the same read with actual position evidence.
                        // Replaying its trades must be idempotent.
                        let position = evidence.position(*live);
                        position_mismatch = position != model.ledger.position;
                        snapshot.position = Some(position);
                        model.apply(0, Input::Reply(token, Reply::Snapshot(snapshot)))
                    }
                }
                Record::Arm => {
                    assert!(!position_mismatch, "re-arm after position mismatch");
                    assert!(
                        !evidence.perp() || pass.is_none(),
                        "re-arm before position check"
                    );
                    if absent_cancel.is_none() {
                        assert_eq!(
                            model.pending,
                            Some(Step::Arm),
                            "premature re-arm at {index}"
                        );
                    }
                    arm = Some(token);
                    continue;
                }
                Record::Armed => {
                    armed = true;
                    let request = arm.take().expect("unrequested re-arm");
                    if absent_cancel.is_some() {
                        continue;
                    }
                    model.apply(0, Input::Reply(request, Reply::Armed))
                }
                Record::Submit(id) => model.apply(0, Input::Submit(id.clone())),
                Record::Cancel(id) => model.apply(0, Input::Cancel(id.clone())),
                Record::Event(event) => {
                    if matches!(
                        event,
                        OrderEvent::Rejected {
                            reason: RejectReason::Reconnecting(_),
                            ..
                        } | OrderEvent::CancelRejected {
                            reason: RejectReason::Reconnecting(_) | RejectReason::BatchRolledBack,
                            ..
                        }
                    ) {
                        rejected.push(event);
                    } else {
                        actual.push(event);
                    }
                    continue;
                }
                Record::ShutdownRequested => {
                    let actions = model.apply(0, Input::Shutdown);
                    assert!(matches!(
                        actions.as_slice(),
                        [Action::CancelMarket, Action::Request(_, Step::Read)]
                    ));
                    continue;
                }
                Record::Remaining(count) => {
                    remaining = *count;
                    continue;
                }
                Record::Sweep => {
                    sweeps += 1;
                    continue;
                }
                Record::Switch(seconds) => {
                    if *seconds == 0 {
                        assert_eq!(remaining, Some(0), "disarm without empty account");
                        disarmed = true;
                    }
                    continue;
                }
                Record::Shutdown => {
                    assert!(model.shutdown && !model.done);
                    assert_eq!(model.pending, Some(Step::Read));
                    assert_eq!(
                        sweeps,
                        usize::from(model.ledger.orders.values().any(Order::active))
                    );
                    assert_eq!(disarmed, remaining == Some(0));
                    continue;
                }
                Record::Resumed => {
                    assert_eq!(sweeps, 0);
                    assert!(armed && arm.is_none(), "re-arm has not completed");
                    assert!(
                        !evidence.buffered(),
                        "resumed with buffered account updates"
                    );
                    if let Some(id) = absent_cancel.take() {
                        assert_eq!(model.pending, Some(Step::Read));
                        assert!(
                            matches!(actual.as_slice(), [OrderEvent::CancelAccepted {internal_order_id, ..}] if internal_order_id == &id),
                            "expected Extended's absence-based cancel, got {actual:?}"
                        );
                        actual.clear();
                        continue;
                    }
                    let mut actions = model.apply(0, Input::Reply(token, Reply::Drained));
                    assert_eq!(
                        actions.pop(),
                        Some(Action::Resume),
                        "worker resumed before model"
                    );
                    actions
                }
                Record::Fatal { error, expired } => {
                    assert_eq!(sweeps, 1, "fatal recovery must sweep");
                    if position_mismatch {
                        assert!(error.contains("position mismatch"));
                        assert_eq!(model.pending, Some(Step::Read));
                        continue;
                    }
                    if account_fault {
                        assert!(model.done);
                        continue;
                    }
                    let actions = if *expired {
                        model.apply(budget, Input::Tick)
                    } else if let Some(request) = arm {
                        model.apply(0, Input::Reply(request, Reply::Failed))
                    } else {
                        panic!("unexplained Extended failure: {error}");
                    };
                    assert!(matches!(
                        actions.as_slice(),
                        [Action::CancelMarket, Action::Stop(_)]
                    ));
                    continue;
                }
            };
            for action in actions {
                match action {
                    Action::Request(..) => {}
                    Action::CancelMarket | Action::Stop(_) if account_fault => {}
                    Action::RefuseSubmit(_) | Action::RefuseCancel(_) => refusals.push(action),
                    _ => expected.push(action),
                }
            }
        }
        compare(&expected, &actual, &evidence, &model.ledger);
        compare(&refusals, &rejected, &evidence, &model.ledger);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Record::*;

    fn replay(records: Vec<Record>) {
        let market = "BTC-USD";
        let tracker = OrderTracker::new(market.into(), 0.001);
        let (evidence, orders) = Evidence::seed(&tracker, market, 0.001, 0.0, MarketKind::Perp);
        Trace {
            evidence,
            orders,
            records,
        }
        .verify();
    }

    #[test]
    fn position_retry_does_not_complete_the_order_read_early() {
        replay(vec![
            Connected,
            Poll,
            Ready(true),
            Retry,
            Position(0.0),
            Arm,
            Armed,
            Resumed,
        ]);
    }

    #[test]
    #[should_panic(expected = "re-arm before position check")]
    fn missing_position_blocks_rearm() {
        replay(vec![Connected, Poll, Ready(true), Arm, Armed, Resumed]);
    }

    #[test]
    #[should_panic(expected = "event count differs")]
    fn missing_command_refusal_is_detected() {
        replay(vec![
            Connected,
            Submit("new".into()),
            Poll,
            Ready(true),
            Position(0.0),
            Arm,
            Armed,
            Resumed,
        ]);
    }

    #[test]
    #[should_panic(expected = "disarm without empty account")]
    fn disarm_requires_verified_empty_account() {
        replay(vec![
            ShutdownRequested,
            Remaining(None),
            Switch(0),
            Shutdown,
        ]);
    }

    #[test]
    #[should_panic(expected = "resumed with buffered account updates")]
    fn report_during_rearm_invalidates_readiness() {
        let report = WsOrder {
            id: 1,
            external_id: "outside".into(),
            market: "BTC-USD".into(),
            status: "NEW".into(),
            filled_qty: None,
            status_reason: None,
            updated_time: None,
            created_time: None,
        };
        replay(vec![
            Connected,
            Poll,
            Ready(true),
            Position(0.0),
            Arm,
            Socket(vec![report], vec![]),
            Armed,
            Resumed,
        ]);
    }
}
