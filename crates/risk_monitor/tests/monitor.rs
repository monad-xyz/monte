//! The monitor's state machine driven with injected statuses, control
//! results, and ticks, with no NATS behind it.

use monte_core::strategy_telemetry::{StrategyOrderSnapshot, StrategyStatusMessage};
use monte_risk_monitor::audit::{AuditLog, read_records};
use monte_risk_monitor::cancel::{VenueCancelJob, VenueCancelOutcome, VenueCancelResult};
use monte_risk_monitor::config::RiskMonitorConfig;
use monte_risk_monitor::control::{ControlJob, ControlKind, ControlOutcome, ControlResult};
use monte_risk_monitor::monitor::Monitor;
use monte_risk_monitor::state_file::{self, StateFile};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const ID: &str = "Strategy:test";

struct Harness {
    monitor: Monitor,
    jobs: Receiver<ControlJob>,
    cancel_jobs: Receiver<VenueCancelJob>,
    state_path: PathBuf,
    output_root: PathBuf,
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "monte-risk-monitor-it-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn harness_in(dir: &Path, run: &str, config: &str, observe_only: bool, now: Instant) -> Harness {
    let state_path = dir.join("state.json");
    let state = if observe_only {
        StateFile::default()
    } else {
        state_file::load(&state_path).unwrap()
    };
    let output_root = dir.join(run);
    let audit = AuditLog::open(&output_root, "risk_monitor-test-1").unwrap();
    let (job_tx, jobs) = mpsc::sync_channel(64);
    let (cancel_tx, cancel_jobs) = mpsc::sync_channel(16);
    let monitor = Monitor::new(
        RiskMonitorConfig::from_json(config).unwrap(),
        observe_only,
        Some(state_path.clone()),
        state,
        audit,
        job_tx,
        Some(cancel_tx),
        now,
    );
    Harness {
        monitor,
        jobs,
        cancel_jobs,
        state_path,
        output_root,
    }
}

fn harness(name: &str, observe_only: bool, now: Instant) -> Harness {
    harness_in(
        &temp_dir(name),
        "run1",
        r#"{"drawdown_shutdown": 50.0}"#,
        observe_only,
        now,
    )
}

fn status(session: &str, sequence: u64, mode: &str, pnl: f64) -> StrategyStatusMessage {
    StrategyStatusMessage {
        strategy_id: ID.to_owned(),
        session_id: session.to_owned(),
        control_subject: Some("strategy.test.control".to_owned()),
        timestamp_ns: sequence,
        sequence,
        mode: mode.to_owned(),
        pnl: Some(pnl),
        pnl_mark_valid: true,
        high_water_mark: 0.0,
        drawdown: None,
        active_orders: Vec::new(),
    }
}

fn result(outcome: ControlOutcome) -> ControlResult {
    ControlResult {
        strategy_id: ID.to_owned(),
        kind: ControlKind::Stop,
        outcome,
    }
}

fn accepted() -> ControlOutcome {
    ControlOutcome::Accepted {
        message: "mode updated".to_owned(),
    }
}

impl Harness {
    fn events(&self) -> Vec<String> {
        read_records(&self.monitor.audit_path())
            .iter()
            .map(|record| record["event"].as_str().unwrap().to_owned())
            .collect()
    }

    fn count(&self, event: &str) -> usize {
        self.events().iter().filter(|name| *name == event).count()
    }

    /// Statuses that take the strategy to a drawdown of 60 from a
    /// high-water mark of 100: the latch sets on the second.
    fn trip(&mut self, now: Instant) {
        self.monitor
            .handle_status(&status("s1", 1, "Normal", 100.0), now);
        self.monitor
            .handle_status(&status("s1", 2, "Normal", 40.0), now);
    }

    fn take_jobs(&self) -> Vec<ControlJob> {
        self.jobs.try_iter().collect()
    }

    fn take_cancel_jobs(&self) -> Vec<VenueCancelJob> {
        self.cancel_jobs.try_iter().collect()
    }
}

#[test]
fn a_breach_sends_one_stop_until_a_stopped_status_confirms_it() {
    let t0 = Instant::now();
    let mut h = harness("stop", false, t0);
    h.trip(t0);
    let jobs = h.take_jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].control_subject, "strategy.test.control");
    let payload: serde_json::Value = serde_json::from_slice(&jobs[0].payload).unwrap();
    assert_eq!(payload["strategy_id"], ID);
    assert_eq!(payload["command"], "set_mode");
    assert_eq!(payload["mode"], "Stopped");
    assert_eq!(
        payload["reason"],
        "risk_monitor: drawdown 60.0000 reached drawdown_shutdown 50"
    );

    // In flight, then accepted and awaiting confirmation: nothing resent.
    h.monitor
        .handle_status(&status("s1", 3, "Normal", 40.0), t0);
    h.monitor.handle_control_result(result(accepted()), t0);
    h.monitor.handle_status(
        &status("s1", 4, "Normal", 40.0),
        t0 + Duration::from_secs(1),
    );
    h.monitor.tick(t0 + Duration::from_secs(2));
    assert!(h.take_jobs().is_empty());

    h.monitor.handle_status(
        &status("s1", 5, "Stopped", 40.0),
        t0 + Duration::from_secs(2),
    );
    h.monitor.tick(t0 + Duration::from_secs(10));
    assert!(h.take_jobs().is_empty());
    let events = h.events();
    for expected in [
        "strategy_discovered",
        "latch_set",
        "control_sent",
        "control_accepted",
        "stop_confirmed",
    ] {
        assert!(events.iter().any(|event| event == expected), "{events:?}");
    }
    assert_eq!(h.count("stop_unconfirmed"), 0);
    let saved = state_file::load(&h.state_path).unwrap();
    assert!(saved.strategies[ID].latched, "the latch is saved at once");
}

#[test]
fn a_missing_reply_is_retried_with_backoff() {
    let t0 = Instant::now();
    let mut h = harness("retry", false, t0);
    h.trip(t0);
    assert_eq!(h.take_jobs().len(), 1);
    h.monitor
        .handle_control_result(result(ControlOutcome::Timeout), t0);
    h.monitor.tick(t0 + Duration::from_millis(900));
    assert!(h.take_jobs().is_empty(), "waits out the 1s backoff");
    h.monitor.tick(t0 + Duration::from_secs(1));
    assert_eq!(h.take_jobs().len(), 1);

    let t1 = t0 + Duration::from_secs(1);
    h.monitor.handle_control_result(
        result(ControlOutcome::Error("connection refused".to_owned())),
        t1,
    );
    h.monitor.tick(t1 + Duration::from_millis(1900));
    assert!(h.take_jobs().is_empty(), "the backoff doubled to 2s");
    h.monitor.tick(t1 + Duration::from_secs(2));
    assert_eq!(h.take_jobs().len(), 1);
    assert_eq!(h.count("control_timeout"), 1);
    assert_eq!(h.count("control_error"), 1);
    assert_eq!(h.count("control_sent"), 3);
}

#[test]
fn an_accepted_stop_without_a_stopped_status_is_sent_again() {
    let t0 = Instant::now();
    let mut h = harness("unconfirmed", false, t0);
    h.trip(t0);
    h.take_jobs();
    h.monitor.handle_control_result(result(accepted()), t0);
    h.monitor.tick(t0 + Duration::from_millis(4900));
    assert!(h.take_jobs().is_empty());
    h.monitor.tick(t0 + Duration::from_secs(5));
    assert_eq!(h.count("stop_unconfirmed"), 1);
    h.monitor.tick(t0 + Duration::from_secs(6));
    assert_eq!(h.take_jobs().len(), 1);
}

#[test]
fn leaving_stopped_mode_while_latched_is_stopped_again() {
    let t0 = Instant::now();
    let mut h = harness("enforce", false, t0);
    h.trip(t0);
    h.take_jobs();
    h.monitor.handle_control_result(result(accepted()), t0);
    h.monitor
        .handle_status(&status("s1", 3, "Stopped", 40.0), t0);
    assert!(h.take_jobs().is_empty());
    h.monitor
        .handle_status(&status("s1", 4, "Normal", 40.0), t0);
    assert_eq!(h.count("latch_enforced"), 1);
    assert_eq!(h.take_jobs().len(), 1);
    // A new session in `Normal` mode is stopped too.
    h.monitor.handle_control_result(result(accepted()), t0);
    h.monitor
        .handle_status(&status("s1", 5, "Stopped", 40.0), t0);
    h.monitor.handle_status(&status("s2", 1, "Normal", 0.0), t0);
    assert_eq!(h.take_jobs().len(), 1);
    assert_eq!(h.count("latch_enforced"), 2);
    assert_eq!(h.count("session_changed"), 1);
}

#[test]
fn a_restarted_monitor_keeps_the_latch_and_stops_a_normal_strategy() {
    let dir = temp_dir("restart");
    let config = r#"{"drawdown_shutdown": 50.0}"#;
    let t0 = Instant::now();
    {
        let mut first = harness_in(&dir, "run1", config, false, t0);
        first.trip(t0);
        assert_eq!(first.take_jobs().len(), 1);
    }
    let mut second = harness_in(&dir, "run2", config, false, t0);
    let ledger = second.monitor.ledger(ID).unwrap();
    assert!(ledger.latched);
    assert_eq!(ledger.high_water_mark, 100.0);
    second
        .monitor
        .handle_status(&status("s2", 1, "Normal", 80.0), t0);
    let jobs = second.take_jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(second.count("latch_set"), 0, "already latched");
    // The new session carries the first session's last PnL.
    assert_eq!(second.monitor.ledger(ID).unwrap().carried_pnl, 40.0);
}

#[test]
fn clear_latch_resets_the_high_water_mark_to_the_current_pnl() {
    let t0 = Instant::now();
    let mut h = harness("clear", false, t0);
    h.trip(t0);
    h.take_jobs();
    let reply = h.monitor.handle_monitor_control(
        br#"{"command":"clear_latch","strategy_id":"Strategy:test"}"#,
        t0,
    );
    let reply: serde_json::Value = serde_json::from_slice(&reply).unwrap();
    assert_eq!(reply["accepted"], true);
    assert_eq!(reply["message"], "latch cleared");
    let ledger = h.monitor.ledger(ID).unwrap();
    assert!(!ledger.latched);
    assert_eq!(ledger.high_water_mark, 40.0);
    assert!(!state_file::load(&h.state_path).unwrap().strategies[ID].latched);

    // The stop that was out comes back: no retry, no confirmation wait.
    h.monitor.handle_control_result(result(accepted()), t0);
    h.monitor
        .handle_status(&status("s1", 3, "Normal", 0.0), t0 + Duration::from_secs(1));
    h.monitor.tick(t0 + Duration::from_secs(10));
    assert!(h.take_jobs().is_empty());
    assert!(!h.monitor.ledger(ID).unwrap().latched);
    assert_eq!(h.count("stop_unconfirmed"), 0);
    assert_eq!(h.count("latch_cleared"), 1);

    // It can set again from the new high-water mark.
    h.monitor.handle_status(
        &status("s1", 4, "Normal", -10.0),
        t0 + Duration::from_secs(10),
    );
    assert!(h.monitor.ledger(ID).unwrap().latched);
    assert_eq!(h.take_jobs().len(), 1);
}

#[test]
fn clear_latch_rejects_unknown_strategies_and_commands() {
    let t0 = Instant::now();
    let mut h = harness("clear-reject", false, t0);
    for (payload, expected) in [
        (
            &br#"{"command":"clear_latch","strategy_id":"Strategy:nope"}"#[..],
            "unknown strategy_id",
        ),
        (br#"{"command":"reboot"}"#, "unknown command"),
        (b"not json", "invalid request"),
    ] {
        let reply = h.monitor.handle_monitor_control(payload, t0);
        let reply: serde_json::Value = serde_json::from_slice(&reply).unwrap();
        assert_eq!(reply["accepted"], false);
        assert!(
            reply["message"].as_str().unwrap().contains(expected),
            "{reply}"
        );
    }
    assert_eq!(h.count("clear_latch_rejected"), 1);
}

#[test]
fn observe_only_sends_nothing_and_saves_nothing() {
    let t0 = Instant::now();
    let mut h = harness("observe", true, t0);
    h.trip(t0);
    h.monitor
        .handle_status(&status("s1", 3, "Normal", 30.0), t0);
    h.monitor.tick(t0 + Duration::from_secs(1));
    assert!(h.take_jobs().is_empty());
    assert!(!h.monitor.ledger(ID).unwrap().latched);
    assert_eq!(h.count("observe_only_would_stop"), 1);
    assert_eq!(h.count("latch_set"), 0);
    assert!(!h.state_path.exists());
}

#[test]
fn silent_strategies_are_reported_stale_then_offline_once() {
    let t0 = Instant::now();
    let mut h = harness("stale", false, t0);
    h.monitor.handle_status(&status("s1", 1, "Normal", 0.0), t0);
    h.monitor.tick(t0 + Duration::from_secs(2));
    assert_eq!(h.count("status_stale"), 0);
    h.monitor.tick(t0 + Duration::from_millis(3100));
    h.monitor.tick(t0 + Duration::from_secs(4));
    assert_eq!(h.count("status_stale"), 1);
    h.monitor.tick(t0 + Duration::from_millis(10100));
    h.monitor.tick(t0 + Duration::from_secs(12));
    assert_eq!(h.count("status_offline"), 1);
    // A status resets both; staleness never stops the strategy.
    let t1 = t0 + Duration::from_secs(13);
    h.monitor.handle_status(&status("s1", 2, "Normal", 0.0), t1);
    h.monitor.tick(t1 + Duration::from_secs(4));
    assert_eq!(h.count("status_stale"), 2);
    assert!(h.take_jobs().is_empty());
}

#[test]
fn unlisted_strategies_are_left_alone_when_configured() {
    let t0 = Instant::now();
    let mut h = harness_in(
        &temp_dir("unlisted"),
        "run1",
        r#"{"drawdown_shutdown": 50.0, "monitor_unlisted": false}"#,
        false,
        t0,
    );
    h.trip(t0);
    assert!(h.take_jobs().is_empty());
    assert!(h.monitor.ledger(ID).is_none());
    assert_eq!(h.count("strategy_unmonitored"), 1);
}

#[test]
fn orders_resting_after_a_confirmed_stop_are_reported_once() {
    let t0 = Instant::now();
    let mut h = harness("resting", false, t0);
    h.trip(t0);
    let order = StrategyOrderSnapshot {
        internal_order_id: "Strategy:test|Quoter:q|buy|1".to_owned(),
        venue_order_id: None,
        actor_id: "Quoter:q".to_owned(),
        instrument: "KURU2.MONUSDC".to_owned(),
        side: "buy".to_owned(),
        order_type: "limit".to_owned(),
        time_in_force: "gtc".to_owned(),
        price: 0.03,
        quantity: 10.0,
        remaining_quantity: 10.0,
        filled_quantity: 0.0,
        fee_quote: 0.0,
        status: "pending_cancel".to_owned(),
        created_timestamp: 1,
        updated_timestamp: 2,
    };
    let stopped = |sequence| {
        let mut msg = status("s1", sequence, "Stopped", 40.0);
        msg.active_orders = vec![order.clone()];
        msg
    };
    h.monitor.handle_status(&stopped(3), t0);
    assert_eq!(h.count("orders_still_resting"), 0, "still canceling");
    h.monitor
        .handle_status(&stopped(4), t0 + Duration::from_secs(6));
    h.monitor
        .handle_status(&stopped(5), t0 + Duration::from_secs(7));
    assert_eq!(h.count("orders_still_resting"), 1);
}

#[test]
fn hwm_rises_are_saved_and_other_changes_every_few_seconds() {
    let t0 = Instant::now();
    let mut h = harness("save", false, t0);
    h.monitor
        .handle_status(&status("s1", 1, "Normal", 10.0), t0);
    let saved = state_file::load(&h.state_path).unwrap();
    assert_eq!(saved.strategies[ID].high_water_mark, 10.0);
    h.monitor.handle_status(&status("s1", 2, "Normal", 5.0), t0);
    h.monitor.tick(t0 + Duration::from_secs(1));
    let saved = state_file::load(&h.state_path).unwrap();
    assert_eq!(saved.strategies[ID].last_sequence, Some(1));
    h.monitor.tick(t0 + Duration::from_secs(5));
    let saved = state_file::load(&h.state_path).unwrap();
    assert_eq!(saved.strategies[ID].last_sequence, Some(2));
    assert_eq!(saved.strategies[ID].last_pnl, Some(5.0));
}

/// Stale after 3s, offline after 10s; `Strategy:test` cancels its venue
/// orders when offline.
const VENUE_CANCEL_CONFIG: &str = r#"{
    "drawdown_shutdown": 50.0,
    "strategies": {"Strategy:test": {"drawdown_shutdown": 50.0, "venue_cancel": {
        "runtime_config": "/etc/monte/test/runtime.json",
        "strategy_config": "/etc/monte/test/strategy.json",
        "secrets_env": "/etc/monte/test/secrets.env"
    }}}
}"#;

const OFFLINE: Duration = Duration::from_millis(10_100);

fn cancel_harness(name: &str, observe_only: bool, now: Instant) -> Harness {
    harness_in(
        &temp_dir(name),
        "run1",
        VENUE_CANCEL_CONFIG,
        observe_only,
        now,
    )
}

fn cancel_result(outcome: VenueCancelOutcome) -> VenueCancelResult {
    VenueCancelResult {
        strategy_id: ID.to_owned(),
        outcome,
    }
}

fn cancel_succeeded() -> VenueCancelOutcome {
    VenueCancelOutcome::Succeeded {
        detail: "live runtime assembled".to_owned(),
    }
}

fn cancel_failed() -> VenueCancelOutcome {
    VenueCancelOutcome::Failed {
        detail: "exit code 1 | wallet lock held".to_owned(),
    }
}

#[test]
fn an_offline_strategy_with_venue_cancel_is_canceled_once() {
    let t0 = Instant::now();
    let mut h = cancel_harness("cancel-once", false, t0);
    h.monitor.handle_status(&status("s1", 1, "Normal", 0.0), t0);
    h.monitor.tick(t0 + Duration::from_secs(10));
    assert!(h.take_cancel_jobs().is_empty(), "not offline yet");

    h.monitor.tick(t0 + OFFLINE);
    let jobs = h.take_cancel_jobs();
    assert_eq!(
        jobs,
        vec![VenueCancelJob {
            strategy_id: ID.to_owned(),
            runtime_config: PathBuf::from("/etc/monte/test/runtime.json"),
            strategy_config: PathBuf::from("/etc/monte/test/strategy.json"),
            secrets_env: PathBuf::from("/etc/monte/test/secrets.env"),
            output_root: h.output_root.clone(),
        }]
    );
    assert_eq!(h.count("status_offline"), 1);
    assert_eq!(h.count("venue_cancel_started"), 1);
    let started = read_records(&h.monitor.audit_path())
        .into_iter()
        .find(|record| record["event"] == "venue_cancel_started")
        .unwrap();
    let detail = started["detail"].as_str().unwrap();
    assert!(detail.contains("runtime_config=/etc/monte/test/runtime.json"));
    assert!(detail.contains("strategy_config=/etc/monte/test/strategy.json"));

    // In flight: nothing more is sent.
    h.monitor.tick(t0 + Duration::from_secs(20));
    assert!(h.take_cancel_jobs().is_empty());

    h.monitor.handle_venue_cancel_result(
        cancel_result(cancel_succeeded()),
        t0 + Duration::from_secs(21),
    );
    assert_eq!(h.count("venue_cancel_succeeded"), 1);
    for later in [30, 120, 600] {
        h.monitor.tick(t0 + Duration::from_secs(later));
    }
    assert!(
        h.take_cancel_jobs().is_empty(),
        "done for this offline episode"
    );
    assert!(h.take_jobs().is_empty(), "offline never sends set_mode");
}

#[test]
fn a_failed_venue_cancel_is_retried_with_backoff() {
    let t0 = Instant::now();
    let mut h = cancel_harness("cancel-retry", false, t0);
    h.monitor.handle_status(&status("s1", 1, "Normal", 0.0), t0);
    let t1 = t0 + OFFLINE;
    h.monitor.tick(t1);
    assert_eq!(h.take_cancel_jobs().len(), 1);

    h.monitor
        .handle_venue_cancel_result(cancel_result(cancel_failed()), t1);
    assert_eq!(h.count("venue_cancel_failed"), 1);
    h.monitor.tick(t1 + Duration::from_millis(4900));
    assert!(h.take_cancel_jobs().is_empty(), "waits out the 5s backoff");
    h.monitor.tick(t1 + Duration::from_secs(5));
    assert_eq!(h.take_cancel_jobs().len(), 1);

    let t2 = t1 + Duration::from_secs(5);
    h.monitor
        .handle_venue_cancel_result(cancel_result(cancel_failed()), t2);
    h.monitor.tick(t2 + Duration::from_millis(9900));
    assert!(
        h.take_cancel_jobs().is_empty(),
        "the backoff doubled to 10s"
    );
    h.monitor.tick(t2 + Duration::from_secs(10));
    assert_eq!(h.take_cancel_jobs().len(), 1);

    let t3 = t2 + Duration::from_secs(10);
    h.monitor
        .handle_venue_cancel_result(cancel_result(cancel_succeeded()), t3);
    h.monitor.tick(t3 + Duration::from_secs(120));
    assert!(h.take_cancel_jobs().is_empty());
    assert_eq!(h.count("venue_cancel_failed"), 2);
    assert_eq!(h.count("venue_cancel_started"), 3);
    assert_eq!(h.count("venue_cancel_succeeded"), 1);
}

#[test]
fn the_retry_backoff_is_capped() {
    let t0 = Instant::now();
    let mut h = cancel_harness("cancel-cap", false, t0);
    h.monitor.handle_status(&status("s1", 1, "Normal", 0.0), t0);
    let mut now = t0 + OFFLINE;
    h.monitor.tick(now);
    // 5, 10, 20, 40, then 60 and 60.
    for expected in [5, 10, 20, 40, 60, 60] {
        assert_eq!(h.take_cancel_jobs().len(), 1);
        h.monitor
            .handle_venue_cancel_result(cancel_result(cancel_failed()), now);
        h.monitor
            .tick(now + Duration::from_secs(expected) - Duration::from_millis(1));
        assert!(h.take_cancel_jobs().is_empty(), "{expected}s");
        now += Duration::from_secs(expected);
        h.monitor.tick(now);
    }
}

#[test]
fn a_new_offline_episode_cancels_again() {
    let t0 = Instant::now();
    let mut h = cancel_harness("cancel-again", false, t0);
    h.monitor.handle_status(&status("s1", 1, "Normal", 0.0), t0);
    h.monitor.tick(t0 + OFFLINE);
    assert_eq!(h.take_cancel_jobs().len(), 1);
    h.monitor
        .handle_venue_cancel_result(cancel_result(cancel_succeeded()), t0 + OFFLINE);

    // Back online, then silent again.
    let t1 = t0 + Duration::from_secs(30);
    h.monitor.handle_status(&status("s2", 1, "Normal", 0.0), t1);
    h.monitor.tick(t1 + Duration::from_secs(5));
    assert!(h.take_cancel_jobs().is_empty());
    h.monitor.tick(t1 + OFFLINE);
    assert_eq!(h.take_cancel_jobs().len(), 1);
    assert_eq!(h.count("status_offline"), 2);
    assert_eq!(h.count("venue_cancel_started"), 2);
}

#[test]
fn a_result_after_the_strategy_came_back_is_not_retried() {
    let t0 = Instant::now();
    let mut h = cancel_harness("cancel-back", false, t0);
    h.monitor.handle_status(&status("s1", 1, "Normal", 0.0), t0);
    h.monitor.tick(t0 + OFFLINE);
    assert_eq!(h.take_cancel_jobs().len(), 1);
    let t1 = t0 + Duration::from_secs(11);
    h.monitor.handle_status(&status("s2", 1, "Normal", 0.0), t1);
    h.monitor
        .handle_venue_cancel_result(cancel_result(cancel_failed()), t1);
    assert_eq!(h.count("venue_cancel_failed"), 1);
    h.monitor
        .handle_status(&status("s2", 2, "Normal", 0.0), t1 + Duration::from_secs(5));
    h.monitor.tick(t1 + Duration::from_secs(6));
    assert!(h.take_cancel_jobs().is_empty());
}

#[test]
fn the_monitors_own_disconnection_is_not_a_strategy_offline() {
    let t0 = Instant::now();
    let mut h = cancel_harness("cancel-disconnected", false, t0);
    h.monitor.handle_status(&status("s1", 1, "Normal", 0.0), t0);
    h.monitor.on_disconnected(t0 + Duration::from_secs(1));
    for secs in [5, 15, 60] {
        h.monitor.tick(t0 + Duration::from_secs(secs));
    }
    assert_eq!(h.count("status_stale"), 0);
    assert_eq!(h.count("status_offline"), 0);
    assert!(h.take_cancel_jobs().is_empty());

    // Reconnected: a fresh, full stale_offline_seconds of silence is needed.
    let t1 = t0 + Duration::from_secs(60);
    h.monitor.on_connected(t1);
    h.monitor.tick(t1);
    h.monitor.tick(t1 + Duration::from_secs(10));
    assert_eq!(h.count("status_offline"), 0);
    assert!(h.take_cancel_jobs().is_empty());
    h.monitor.tick(t1 + OFFLINE);
    assert_eq!(h.count("status_offline"), 1);
    assert_eq!(h.take_cancel_jobs().len(), 1);
}

#[test]
fn a_disconnect_while_offline_restarts_the_episode() {
    let t0 = Instant::now();
    let mut h = cancel_harness("cancel-reconnect", false, t0);
    h.monitor.handle_status(&status("s1", 1, "Normal", 0.0), t0);
    let t1 = t0 + OFFLINE;
    h.monitor.tick(t1);
    assert_eq!(h.take_cancel_jobs().len(), 1);
    h.monitor.on_disconnected(t1);
    h.monitor.on_connected(t1 + Duration::from_secs(1));
    // The result of the cancel that was out is recorded but not retried.
    h.monitor
        .handle_venue_cancel_result(cancel_result(cancel_failed()), t1 + Duration::from_secs(2));
    h.monitor.tick(t1 + Duration::from_secs(10));
    assert!(h.take_cancel_jobs().is_empty());
    h.monitor.tick(t1 + Duration::from_secs(1) + OFFLINE);
    assert_eq!(h.take_cancel_jobs().len(), 1, "offline again: cancel again");
}

#[test]
fn observe_only_reports_a_would_be_cancel_once() {
    let t0 = Instant::now();
    let mut h = cancel_harness("cancel-observe", true, t0);
    h.monitor.handle_status(&status("s1", 1, "Normal", 0.0), t0);
    for secs in [11, 20, 60] {
        h.monitor.tick(t0 + Duration::from_secs(secs));
    }
    assert!(h.take_cancel_jobs().is_empty());
    assert_eq!(h.count("observe_only_would_cancel"), 1);
    assert_eq!(h.count("venue_cancel_started"), 0);
}

#[test]
fn a_strategy_without_venue_cancel_is_never_canceled() {
    let t0 = Instant::now();
    let mut h = harness("cancel-none", false, t0);
    h.monitor.handle_status(&status("s1", 1, "Normal", 0.0), t0);
    for secs in [11, 20, 60] {
        h.monitor.tick(t0 + Duration::from_secs(secs));
    }
    assert_eq!(h.count("status_offline"), 1);
    assert!(h.take_cancel_jobs().is_empty());
    assert_eq!(h.count("venue_cancel_started"), 0);
    assert_eq!(h.count("observe_only_would_cancel"), 0);
}
