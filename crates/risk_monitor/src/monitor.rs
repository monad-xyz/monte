//! The risk monitor's state machine, with no NATS connection of its own:
//! it reads strategy status messages, keeps each strategy's ledger, queues
//! `set_mode: Stopped` requests for a latched strategy until its status
//! shows `Stopped` mode, and answers `clear_latch` requests. The run loop
//! feeds it messages, control results, venue cancel results, connection
//! changes, and ticks.
//!
//! The status stream is each strategy's heartbeat: a strategy is offline
//! when the monitor is connected and has had no status from it for
//! `stale_offline_seconds`. An offline strategy with `venue_cancel`
//! configured has its resting venue orders canceled by its own live startup
//! pre-check, retried with backoff until one succeeds in that offline
//! episode. The monitor's own disconnection is not a strategy going offline.

use crate::audit::{AuditLog, AuditRecord, now_unix_ns};
use crate::cancel::{VenueCancelJob, VenueCancelOutcome, VenueCancelResult};
use crate::config::RiskMonitorConfig;
use crate::control::{ControlJob, ControlKind, ControlOutcome, ControlResult, stop_payload};
use crate::evaluator::{Evaluation, EvaluatorEvent, Ledger};
use crate::state_file::{self, PersistedLedger, StateFile};
use monte_core::strategy_subjects::default_control_subject;
use monte_core::strategy_telemetry::StrategyStatusMessage;
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::{Duration, Instant};

const STOP_MODE: &str = "Stopped";
const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(5);
/// How long an accepted stop waits for a status in `Stopped` mode.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);
/// How long after a confirmed stop resting orders are worth a record: the
/// first statuses in `Stopped` mode still show the orders it is canceling.
const ORDERS_RESTING_GRACE: Duration = Duration::from_secs(5);
/// The longest an unchanged-but-dirty ledger waits to be saved.
const SAVE_INTERVAL: Duration = Duration::from_secs(5);
/// The wait before retrying a failed venue cancel; doubles up to the max.
pub const CANCEL_RETRY_INITIAL: Duration = Duration::from_secs(5);
pub const CANCEL_RETRY_MAX: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
struct StopState {
    in_flight: bool,
    next_attempt_at: Option<Instant>,
    backoff: Option<Duration>,
    confirm_deadline: Option<Instant>,
    /// The latest status showed `Stopped` mode while latched.
    stop_confirmed: bool,
    confirmed_at: Option<Instant>,
    resting_warned: bool,
}

impl StopState {
    fn schedule_retry(&mut self, now: Instant) {
        let backoff = self.backoff.unwrap_or(INITIAL_BACKOFF);
        self.next_attempt_at = Some(now + backoff);
        self.backoff = Some((backoff * 2).min(MAX_BACKOFF));
    }
}

/// What the monitor knows about a strategy it has heard from in this run.
#[derive(Debug)]
struct Tracker {
    last_receipt: Instant,
    stale: bool,
    offline: bool,
    stop: StopState,
    cancel: CancelState,
}

/// Venue cancel progress for the current offline episode.
#[derive(Debug, Default)]
struct CancelState {
    in_flight: bool,
    next_attempt_at: Option<Instant>,
    backoff: Option<Duration>,
    /// A cancel succeeded during the current offline episode.
    done: bool,
}

impl CancelState {
    /// Forget the episode; a cancel still running stays in flight.
    fn reset_episode(&mut self) {
        self.next_attempt_at = None;
        self.backoff = None;
        self.done = false;
    }

    fn schedule_retry(&mut self, now: Instant) {
        let backoff = self.backoff.unwrap_or(CANCEL_RETRY_INITIAL);
        self.next_attempt_at = Some(now + backoff);
        self.backoff = Some((backoff * 2).min(CANCEL_RETRY_MAX));
    }
}

pub struct Monitor {
    config: RiskMonitorConfig,
    observe_only: bool,
    /// `None` in observe-only mode, which neither loads nor saves state.
    state_path: Option<PathBuf>,
    ledgers: BTreeMap<String, Ledger>,
    trackers: BTreeMap<String, Tracker>,
    unmonitored: BTreeSet<String>,
    audit: AuditLog,
    jobs: SyncSender<ControlJob>,
    /// `None`: no venue cancels are run (observe-only).
    cancel_jobs: Option<SyncSender<VenueCancelJob>>,
    /// The monitor's `--output-dir`, under which each cancel gets a fresh
    /// directory.
    output_root: PathBuf,
    /// Whether the monitor's own NATS connection is up. Staleness and venue
    /// cancels are suspended while it is down.
    connected: bool,
    state_dirty: bool,
    last_save: Instant,
}

#[derive(Deserialize)]
struct MonitorControlRequest {
    command: String,
    #[serde(default)]
    strategy_id: Option<String>,
}

impl Monitor {
    pub fn new(
        config: RiskMonitorConfig,
        observe_only: bool,
        state_path: Option<PathBuf>,
        state: StateFile,
        audit: AuditLog,
        jobs: SyncSender<ControlJob>,
        cancel_jobs: Option<SyncSender<VenueCancelJob>>,
        now: Instant,
    ) -> Self {
        let output_root = audit.path().parent().map(PathBuf::from).unwrap_or_default();
        let ledgers = state
            .strategies
            .into_iter()
            .map(|(id, persisted)| (id, Ledger::from(persisted)))
            .collect();
        Self {
            config,
            observe_only,
            state_path: if observe_only { None } else { state_path },
            ledgers,
            trackers: BTreeMap::new(),
            unmonitored: BTreeSet::new(),
            audit,
            output_root,
            jobs,
            cancel_jobs,
            connected: true,
            state_dirty: false,
            last_save: now,
        }
    }

    pub fn ledger(&self, strategy_id: &str) -> Option<&Ledger> {
        self.ledgers.get(strategy_id)
    }

    pub fn audit(&mut self, record: AuditRecord) {
        self.audit.write(record);
    }

    pub fn audit_path(&self) -> PathBuf {
        self.audit.path().to_owned()
    }

    /// Evaluate one status message.
    pub fn handle_status(&mut self, msg: &StrategyStatusMessage, now: Instant) {
        let id = msg.strategy_id.as_str();
        let Some(threshold) = self.config.threshold_for(id) else {
            if self.unmonitored.insert(id.to_owned()) {
                self.audit
                    .write(status_record("strategy_unmonitored", msg).detail("not in config"));
            }
            return;
        };
        match self.trackers.get_mut(id) {
            Some(tracker) => {
                tracker.last_receipt = now;
                tracker.stale = false;
                if tracker.offline {
                    tracker.offline = false;
                    tracker.cancel.reset_episode();
                }
            }
            None => {
                self.trackers.insert(
                    id.to_owned(),
                    Tracker {
                        last_receipt: now,
                        stale: false,
                        offline: false,
                        stop: StopState::default(),
                        cancel: CancelState::default(),
                    },
                );
                self.audit.write(AuditRecord {
                    threshold: Some(threshold),
                    ..status_record("strategy_discovered", msg)
                });
            }
        }

        let ledger = self.ledgers.entry(id.to_owned()).or_default();
        let evaluation = ledger.on_status(msg, threshold, now_unix_ns(), self.observe_only);
        let latched = ledger.latched;
        let mut save_now = evaluation.high_water_mark_raised;
        for event in &evaluation.events {
            save_now |= matches!(
                event,
                EvaluatorEvent::LatchSet { .. } | EvaluatorEvent::SessionChanged { .. }
            );
            if matches!(event, EvaluatorEvent::SessionChanged { .. }) {
                self.tracker(id).stop.resting_warned = false;
            }
            if matches!(event, EvaluatorEvent::LatchSet { .. }) {
                self.tracker(id).stop = StopState::default();
            }
            self.audit.write(event_record(event, msg, &evaluation));
        }
        if evaluation.accepted {
            self.state_dirty = true;
        }
        if save_now {
            self.save_state(now);
        }
        if latched && evaluation.accepted && !self.observe_only {
            self.confirm_or_enforce(msg, now);
        }
        self.send_stop_if_due(id, now);
    }

    fn tracker(&mut self, id: &str) -> &mut Tracker {
        self.trackers
            .get_mut(id)
            .expect("tracked before evaluation")
    }

    fn confirm_or_enforce(&mut self, msg: &StrategyStatusMessage, now: Instant) {
        let stop = &mut self
            .trackers
            .get_mut(&msg.strategy_id)
            .expect("tracked")
            .stop;
        let mut records = Vec::new();
        if msg.mode == STOP_MODE {
            if !stop.stop_confirmed {
                *stop = StopState {
                    stop_confirmed: true,
                    confirmed_at: Some(now),
                    resting_warned: stop.resting_warned,
                    ..StopState::default()
                };
                records.push(status_record("stop_confirmed", msg));
            }
            let settled = stop
                .confirmed_at
                .is_some_and(|at| now.duration_since(at) >= ORDERS_RESTING_GRACE);
            if settled && !msg.active_orders.is_empty() && !stop.resting_warned {
                stop.resting_warned = true;
                records.push(status_record("orders_still_resting", msg).detail(format!(
                    "{} active orders in Stopped mode",
                    msg.active_orders.len()
                )));
            }
        } else if stop.stop_confirmed {
            // Out of `Stopped` mode while latched: an operator or a restart
            // set another mode. Stop it again at once.
            stop.stop_confirmed = false;
            stop.confirmed_at = None;
            stop.next_attempt_at = None;
            records.push(status_record("latch_enforced", msg));
        }
        for record in records {
            self.audit.write(record);
        }
    }

    fn send_stop_if_due(&mut self, id: &str, now: Instant) {
        if self.observe_only {
            return;
        }
        let Some(ledger) = self.ledgers.get(id) else {
            return;
        };
        let Some(tracker) = self.trackers.get_mut(id) else {
            return;
        };
        let stop = &mut tracker.stop;
        if !ledger.latched
            || ledger.mode.as_deref() == Some(STOP_MODE)
            || stop.in_flight
            || stop.confirm_deadline.is_some()
            || stop.next_attempt_at.is_some_and(|at| now < at)
        {
            return;
        }
        let reason = format!(
            "risk_monitor: {}",
            ledger.latch_reason.as_deref().unwrap_or("latched")
        );
        let control_subject = ledger
            .control_subject
            .clone()
            .unwrap_or_else(|| default_control_subject(id));
        let job = ControlJob {
            strategy_id: id.to_owned(),
            kind: ControlKind::Stop,
            control_subject: control_subject.clone(),
            payload: stop_payload(id, &reason),
        };
        let record = AuditRecord {
            session_id: ledger.session_id.clone(),
            mode: ledger.mode.clone(),
            ..AuditRecord::strategy("control_sent", id)
        };
        match self.jobs.try_send(job) {
            Ok(()) => {
                stop.in_flight = true;
                self.audit.write(
                    record.detail(format!("set_mode Stopped on {control_subject}: {reason}")),
                );
            }
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                stop.schedule_retry(now);
                self.audit.write(
                    AuditRecord::strategy("control_error", id).detail("control queue unavailable"),
                );
            }
        }
    }

    /// Take in a control request's result.
    pub fn handle_control_result(&mut self, result: ControlResult, now: Instant) {
        let ControlKind::Stop = result.kind;
        let id = result.strategy_id.as_str();
        let latched = self.ledgers.get(id).is_some_and(|ledger| ledger.latched);
        let Some(tracker) = self.trackers.get_mut(id) else {
            return;
        };
        let stop = &mut tracker.stop;
        stop.in_flight = false;
        let (event, detail, accepted) = match result.outcome {
            ControlOutcome::Accepted { message } => ("control_accepted", message, true),
            ControlOutcome::Rejected { message } => ("control_rejected", message, false),
            ControlOutcome::Timeout => ("control_timeout", "no reply".to_owned(), false),
            ControlOutcome::Error(error) => ("control_error", error, false),
        };
        // A latch cleared while the request was out: record the result and
        // follow it no further.
        if !latched {
            *stop = StopState::default();
        } else if accepted {
            stop.confirm_deadline = Some(now + CONFIRM_TIMEOUT);
        } else {
            stop.schedule_retry(now);
        }
        self.audit
            .write(AuditRecord::strategy(event, id).detail(detail));
        self.send_stop_if_due(id, now);
    }

    /// Staleness, unconfirmed stops, retries, and the periodic save.
    pub fn tick(&mut self, now: Instant) {
        let warn = Duration::from_secs_f64(self.config.stale_warn_seconds);
        let offline = Duration::from_secs_f64(self.config.stale_offline_seconds);
        let connected = self.connected;
        let mut records = Vec::new();
        for (id, tracker) in &mut self.trackers {
            let age = now.saturating_duration_since(tracker.last_receipt);
            if !connected {
                // The monitor's own silence says nothing about the strategy.
            } else if age > offline && !tracker.offline {
                tracker.offline = true;
                tracker.stale = true;
                records.push(
                    AuditRecord::strategy("status_offline", id)
                        .detail(format!("no status for {:.1}s", age.as_secs_f64())),
                );
                if self.observe_only && self.config.venue_cancel_for(id).is_some() {
                    records.push(
                        AuditRecord::strategy("observe_only_would_cancel", id)
                            .detail("observe-only: would cancel resting venue orders"),
                    );
                }
            } else if age > warn && !tracker.stale {
                tracker.stale = true;
                records.push(
                    AuditRecord::strategy("status_stale", id)
                        .detail(format!("no status for {:.1}s", age.as_secs_f64())),
                );
            }
            let stop = &mut tracker.stop;
            if stop
                .confirm_deadline
                .is_some_and(|deadline| now >= deadline)
            {
                stop.confirm_deadline = None;
                stop.schedule_retry(now);
                records.push(
                    AuditRecord::strategy("stop_unconfirmed", id).detail(format!(
                        "no status in Stopped mode within {}s of an accepted stop",
                        CONFIRM_TIMEOUT.as_secs()
                    )),
                );
            }
        }
        for record in records {
            self.audit.write(record);
        }
        let ids: Vec<String> = self.trackers.keys().cloned().collect();
        for id in ids {
            self.send_stop_if_due(&id, now);
            self.start_venue_cancel_if_due(&id, now);
        }
        if self.state_dirty && now.duration_since(self.last_save) >= SAVE_INTERVAL {
            self.save_state(now);
        }
    }

    /// The monitor's NATS connection dropped: until it is back, no strategy
    /// goes stale or offline and no venue cancel starts.
    pub fn on_disconnected(&mut self, _now: Instant) {
        self.connected = false;
    }

    /// The monitor's NATS connection is up: every strategy's silence is
    /// timed afresh from `now`, so a full `stale_offline_seconds` of connected
    /// silence is needed before it counts as offline.
    pub fn on_connected(&mut self, now: Instant) {
        self.connected = true;
        for tracker in self.trackers.values_mut() {
            tracker.last_receipt = now;
            tracker.stale = false;
            tracker.offline = false;
            tracker.cancel.reset_episode();
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    fn start_venue_cancel_if_due(&mut self, id: &str, now: Instant) {
        if self.observe_only || !self.connected {
            return;
        }
        let Some(jobs) = &self.cancel_jobs else {
            return;
        };
        let Some(venue_cancel) = self.config.venue_cancel_for(id) else {
            return;
        };
        let Some(tracker) = self.trackers.get_mut(id) else {
            return;
        };
        let cancel = &mut tracker.cancel;
        if !tracker.offline
            || cancel.done
            || cancel.in_flight
            || cancel.next_attempt_at.is_some_and(|at| now < at)
        {
            return;
        }
        let job = VenueCancelJob {
            strategy_id: id.to_owned(),
            runtime_config: venue_cancel.runtime_config.clone(),
            strategy_config: venue_cancel.strategy_config.clone(),
            secrets_env: venue_cancel.secrets_env.clone(),
            output_root: self.output_root.clone(),
        };
        let record = match jobs.try_send(job) {
            Ok(()) => {
                cancel.in_flight = true;
                cancel.next_attempt_at = None;
                AuditRecord::strategy("venue_cancel_started", id).detail(format!(
                    "runtime_config={} strategy_config={}",
                    venue_cancel.runtime_config.display(),
                    venue_cancel.strategy_config.display()
                ))
            }
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                cancel.schedule_retry(now);
                AuditRecord::strategy("venue_cancel_failed", id)
                    .detail("venue cancel queue unavailable")
            }
        };
        self.audit.write(record);
    }

    /// Take in a venue cancel's result.
    pub fn handle_venue_cancel_result(&mut self, result: VenueCancelResult, now: Instant) {
        let id = result.strategy_id.as_str();
        let (event, detail, succeeded) = match result.outcome {
            VenueCancelOutcome::Succeeded { detail } => ("venue_cancel_succeeded", detail, true),
            VenueCancelOutcome::Failed { detail } => ("venue_cancel_failed", detail, false),
        };
        if let Some(tracker) = self.trackers.get_mut(id) {
            let cancel = &mut tracker.cancel;
            cancel.in_flight = false;
            // Back online (or the monitor reconnected) while it ran: record
            // the result and follow it no further.
            if tracker.offline {
                if succeeded {
                    cancel.done = true;
                    cancel.next_attempt_at = None;
                    cancel.backoff = None;
                } else {
                    cancel.schedule_retry(now);
                }
            }
        }
        self.audit
            .write(AuditRecord::strategy(event, id).detail(detail));
    }

    /// Answer a request on the monitor's own control subject.
    pub fn handle_monitor_control(&mut self, payload: &[u8], now: Instant) -> Vec<u8> {
        let (accepted, message) = self.apply_monitor_control(payload, now);
        json!({"accepted": accepted, "message": message})
            .to_string()
            .into_bytes()
    }

    fn apply_monitor_control(&mut self, payload: &[u8], now: Instant) -> (bool, String) {
        let request = match serde_json::from_slice::<MonitorControlRequest>(payload) {
            Ok(request) => request,
            Err(error) => return (false, format!("invalid request: {error}")),
        };
        if request.command != "clear_latch" {
            return (false, format!("unknown command {:?}", request.command));
        }
        let Some(id) = request.strategy_id else {
            return (false, "clear_latch requires strategy_id".to_owned());
        };
        let rejected = |reason: &str| {
            (
                AuditRecord::strategy("clear_latch_rejected", &id).detail(reason),
                (false, reason.to_owned()),
            )
        };
        let (record, reply) = if self.observe_only {
            rejected("an observe-only monitor holds no latch")
        } else if let Some(ledger) = self.ledgers.get_mut(&id) {
            let previous = ledger.latch_reason.clone();
            ledger.clear_latch();
            if let Some(tracker) = self.trackers.get_mut(&id) {
                tracker.stop = StopState::default();
            }
            (
                AuditRecord {
                    session_id: ledger.session_id.clone(),
                    mode: ledger.mode.clone(),
                    cum_pnl: ledger.cum_pnl(),
                    ..AuditRecord::strategy("latch_cleared", &id)
                }
                .detail(format!(
                    "high_water_mark reset to {}; was: {}",
                    ledger.high_water_mark,
                    previous.as_deref().unwrap_or("not latched")
                )),
                (true, "latch cleared".to_owned()),
            )
        } else {
            rejected("unknown strategy_id")
        };
        self.audit.write(record);
        if reply.0 {
            self.save_state(now);
        }
        reply
    }

    fn save_state(&mut self, now: Instant) {
        let Some(path) = &self.state_path else {
            return;
        };
        let state = StateFile {
            strategies: self
                .ledgers
                .iter()
                .map(|(id, ledger)| (id.clone(), PersistedLedger::from(ledger)))
                .collect(),
            ..StateFile::default()
        };
        match state_file::save(path, &state) {
            Ok(()) => {
                self.state_dirty = false;
                self.last_save = now;
            }
            Err(error) => {
                eprintln!("risk_monitor: failed to save state: {error:#}");
                self.audit
                    .write(AuditRecord::new("state_save_failed").detail(format!("{error:#}")));
            }
        }
    }
}

fn status_record(event: &'static str, msg: &StrategyStatusMessage) -> AuditRecord {
    AuditRecord {
        session_id: Some(msg.session_id.clone()),
        sequence: Some(msg.sequence),
        mode: Some(msg.mode.clone()),
        pnl: msg.pnl.filter(|pnl| pnl.is_finite()),
        ..AuditRecord::strategy(event, &msg.strategy_id)
    }
}

fn event_record(
    event: &EvaluatorEvent,
    msg: &StrategyStatusMessage,
    evaluation: &Evaluation,
) -> AuditRecord {
    let record = AuditRecord {
        cum_pnl: evaluation.cum_pnl,
        drawdown: evaluation.drawdown,
        ..status_record(event.name(), msg)
    };
    match event {
        EvaluatorEvent::SessionChanged {
            from,
            to,
            carried_pnl,
        } => record.detail(format!("{from} -> {to}; carried_pnl {carried_pnl}")),
        EvaluatorEvent::StatusSequenceRegressed { last, received } => {
            record.detail(format!("sequence {received} after {last}"))
        }
        EvaluatorEvent::StatusSequenceGap { dropped } => {
            record.detail(format!("{dropped} statuses missed"))
        }
        EvaluatorEvent::PnlMarkInvalid => record.detail("no valid PnL mark"),
        EvaluatorEvent::LatchSet {
            drawdown,
            threshold,
            reason,
        } => AuditRecord {
            drawdown: Some(*drawdown),
            threshold: Some(*threshold),
            ..record
        }
        .detail(reason.clone()),
        EvaluatorEvent::WouldStop {
            drawdown,
            threshold,
        } => AuditRecord {
            drawdown: Some(*drawdown),
            threshold: Some(*threshold),
            ..record
        }
        .detail("observe-only: would set Stopped mode"),
    }
}
