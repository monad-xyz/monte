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
    SwitchFailed,
    SocketLost,
    RetriesExhausted,
    Submit(Id),
    Cancel(Id),
    Event(OrderEvent),
    ShutdownRequested { pending_submit: bool },
    Sweep { succeeded: bool },
    Disarmed,
    DisarmFailed,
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

// Check cleanup in wire order. A failed read is evidence; a missing read
// is only valid when protection must stay armed without consulting the book.
fn verify_shutdown(records: &[Record], must_sweep: bool, pending_submit: bool) {
    use Record::*;
    let (sweep_failed, rest) = match records {
        [Sweep { succeeded }, rest @ ..] if must_sweep => (!succeeded, rest),
        _ if !must_sweep => (false, records),
        _ => panic!("missing shutdown sweep: {records:?}"),
    };
    if sweep_failed || pending_submit {
        assert!(
            matches!(rest, [Shutdown]),
            "must leave switch armed: {rest:?}"
        );
        return;
    }
    match rest {
        // Disarm is best effort. In either case there must be one attempt.
        [Remaining(Some(0)), Disarmed | DisarmFailed, Shutdown] => {}
        [Remaining(Some(0)), ..] => panic!("missing disarm after empty account: {rest:?}"),
        [Remaining(_), Shutdown] => {}
        [Remaining(_), ..] => panic!("disarm without empty account: {rest:?}"),
        _ => panic!("missing final account read: {rest:?}"),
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
        let mut arm = None;
        let mut armed = false;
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
                    let request = arm.take().expect("unrequested re-arm");
                    armed = !evidence.buffered();
                    if let Some(id) = &absent_cancel {
                        // Extended resolves this cancel before draining commands.
                        // The model still requires explicit closure evidence.
                        assert_eq!(model.pending, Some(Step::Read));
                        if armed {
                            expected.push(Action::Cancel(id.clone(), CancelOutcome::Accepted));
                        }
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
                Record::ShutdownRequested { pending_submit } => {
                    // A closed command queue can interrupt the final drain.
                    // Extended has already released cancels on resting orders.
                    if model.pending == Some(Step::Drain) {
                        for order in model
                            .ledger
                            .orders
                            .values()
                            .filter(|o| o.active() && o.cancel_pending)
                        {
                            expected
                                .push(Action::Cancel(order.id.clone(), CancelOutcome::Retryable));
                        }
                    }
                    let actions = model.apply(0, Input::Shutdown);
                    assert!(matches!(
                        actions.as_slice(),
                        [Action::CancelMarket, Action::Request(_, Step::Read)]
                    ));
                    verify_shutdown(
                        &records[index + 1..],
                        model.ledger.orders.values().any(|order| {
                            order.active() && !(armed && absent_cancel.as_ref() == Some(&order.id))
                        }),
                        *pending_submit,
                    );
                    break;
                }
                Record::Remaining(_)
                | Record::Disarmed
                | Record::DisarmFailed
                | Record::Shutdown => {
                    panic!("cleanup outside shutdown: {record:?}");
                }
                Record::Sweep { .. } => {
                    assert!(
                        matches!(&records[index + 1..], [Record::Fatal { .. }]),
                        "unexpected sweep"
                    );
                    continue;
                }
                Record::SwitchFailed | Record::SocketLost | Record::RetriesExhausted => {
                    assert!(
                        matches!(
                            &records[index + 1..],
                            [Record::Sweep { .. }, Record::Fatal { .. }]
                        ),
                        "Extended must sweep and stop after {record:?}"
                    );
                    continue;
                }
                Record::Resumed => {
                    assert!(
                        !evidence.buffered(),
                        "resumed with buffered account updates"
                    );
                    assert!(armed && arm.is_none(), "re-arm has not completed");
                    if absent_cancel.is_some() {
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
                    let [before @ .., Record::Sweep { .. }] = &records[..index] else {
                        panic!("fatal recovery must sweep");
                    };
                    if position_mismatch {
                        assert!(error.contains("position mismatch"));
                        assert_eq!(model.pending, Some(Step::Read));
                        continue;
                    }
                    if account_fault {
                        assert!(model.done);
                        continue;
                    }
                    let actions = match before.last() {
                        Some(Record::SwitchFailed) if model.pending == Some(Step::Arm) => model
                            .apply(
                                0,
                                Input::Reply(arm.expect("missing arm request"), Reply::Failed),
                            ),
                        Some(Record::SwitchFailed) => model.apply(0, Input::ProtectionLost),
                        Some(Record::SocketLost) => {
                            // Extended gives up on a second disconnect. The
                            // shared model reconnects while it still has time.
                            let retry = model.apply(0, Input::Lost);
                            assert!(matches!(
                                retry.as_slice(),
                                [Action::Request(_, Step::Connect)]
                            ));
                            continue;
                        }
                        Some(Record::RetriesExhausted) => {
                            // The next backoff would reach the deadline. The
                            // failed request is the last one in this budget.
                            let retry = model.apply(0, Input::Reply(token, Reply::Failed));
                            assert!(matches!(
                                retry.as_slice(),
                                [Action::Request(_, Step::Connect | Step::Read)]
                            ));
                            model.apply(budget, Input::Tick)
                        }
                        _ if *expired => model.apply(budget, Input::Tick),
                        _ => panic!("unexplained Extended failure: {error}"),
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
        replay_with_orders(vec![], records);
    }

    fn replay_with_orders(orders: Vec<Order>, records: Vec<Record>) {
        let market = "BTC-USD";
        let tracker = OrderTracker::new(market.into(), 0.001);
        let (evidence, _) = Evidence::seed(&tracker, market, 0.001, 0.0, MarketKind::Perp);
        Trace {
            evidence,
            orders,
            records,
        }
        .verify();
    }

    #[test]
    fn shutdown_during_drain_keeps_the_resolved_cancel_out_of_the_sweep() {
        let mut order = super::super::tests::buy("resting");
        order.state = OrderState::Accepted("1".into());
        order.cancel_pending = true;
        let event = OrderEvent::CancelAccepted {
            timestamp: 0,
            internal_order_id: order.id.clone(),
            transaction_hash: None,
        };
        replay_with_orders(
            vec![order],
            vec![
                Connected,
                Poll,
                Ready(true),
                Position(0.0),
                Arm,
                Armed,
                Event(event),
                ShutdownRequested {
                    pending_submit: false,
                },
                Remaining(Some(0)),
                Disarmed,
                Shutdown,
            ],
        );
    }

    #[test]
    fn unrelated_trade_during_rearm_requires_a_fresh_read_without_a_fill() {
        let trade = WsTrade {
            id: 777,
            market: "ETH-USD".into(),
            order_id: 1,
            external_order_id: None,
            side: "BUY".into(),
            price: "3000".into(),
            qty: "0.001".into(),
            fee: "0".into(),
            trade_type: "TRADE".into(),
            created_time: 1,
            is_taker: false,
        };
        replay(vec![
            Connected,
            Poll,
            Ready(true),
            Position(0.0),
            Arm,
            Socket(vec![], vec![trade]),
            Armed,
            Poll,
            Ready(true),
            Position(0.0),
            Arm,
            Armed,
            Resumed,
        ]);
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
    #[should_panic(expected = "missing final account read")]
    fn shutdown_cannot_skip_the_final_read() {
        replay(vec![
            Connected,
            ShutdownRequested {
                pending_submit: false,
            },
            Shutdown,
        ]);
    }

    #[test]
    fn shutdown_requires_the_read_only_when_disarm_is_safe_to_consider() {
        verify_shutdown(&[Sweep { succeeded: false }, Shutdown], true, false);
        verify_shutdown(&[Sweep { succeeded: true }, Shutdown], true, true);
        verify_shutdown(
            &[Sweep { succeeded: true }, Remaining(None), Shutdown],
            true,
            false,
        );
        verify_shutdown(&[Remaining(Some(1)), Shutdown], false, false);
        for result in [Disarmed, DisarmFailed] {
            verify_shutdown(&[Remaining(Some(0)), result, Shutdown], false, false);
        }
    }

    #[test]
    #[should_panic(expected = "must leave switch armed")]
    fn failed_sweep_cannot_be_overridden_by_an_empty_read() {
        verify_shutdown(
            &[
                Sweep { succeeded: false },
                Remaining(Some(0)),
                Disarmed,
                Shutdown,
            ],
            true,
            false,
        );
    }

    #[test]
    fn final_failed_read_exhausts_the_retry_budget() {
        replay(vec![
            Connected,
            Retry,
            RetriesExhausted,
            Sweep { succeeded: true },
            Fatal {
                error: "read failed".into(),
                expired: false,
            },
        ]);
    }

    #[test]
    #[should_panic(expected = "disarm without empty account")]
    fn disarm_requires_verified_empty_account() {
        replay(vec![
            ShutdownRequested {
                pending_submit: false,
            },
            Remaining(None),
            Disarmed,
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
