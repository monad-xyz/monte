//! The risk monitor's NATS loop: subscribe to strategy status and the
//! monitor's control subject, feed the [`Monitor`], and reconnect when the
//! connection drops, keeping every ledger in memory.

use crate::audit::{AuditLog, AuditRecord, new_monitor_session_id};
use crate::cancel::{VENUE_CANCEL_TIMEOUT, VenueCancelResult, spawn_venue_cancel_worker};
use crate::config::RiskMonitorConfig;
use crate::control::{CONTROL_TIMEOUT, ControlResult, spawn_control_worker};
use crate::monitor::Monitor;
use crate::state_file::{self, StateFile};
use anyhow::{Context, Result, bail};
use monte_core::strategy_telemetry::StrategyStatusMessage;
use monte_market_data::live_consume::{NatsClient, NatsMessage, PermissionsViolation};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_TIMEOUT: Duration = Duration::from_millis(100);
const TICK_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone)]
pub struct RunSettings {
    pub nats_addr: String,
    pub nats_label: String,
    pub strategy_subjects: Vec<String>,
    pub control_subject: String,
    pub output_dir: PathBuf,
    pub state_path: PathBuf,
    pub observe_only: bool,
    pub reconnect_delay: Duration,
    pub control_reply_timeout: Duration,
    /// The `monte_bot` binary run to cancel an offline strategy's resting
    /// venue orders.
    pub monte_bot_bin: PathBuf,
    pub venue_cancel_timeout: Duration,
}

impl RunSettings {
    pub fn new(options: &crate::cli::CliOptions) -> Self {
        Self {
            nats_addr: options.nats_addr.clone(),
            nats_label: options.nats_label.clone(),
            strategy_subjects: options.strategy_subjects.clone(),
            control_subject: options.control_subject.clone(),
            output_dir: options.output_dir.clone(),
            state_path: options.state_path.clone(),
            observe_only: options.observe_only,
            reconnect_delay: Duration::from_secs(2),
            control_reply_timeout: CONTROL_TIMEOUT,
            monte_bot_bin: options.monte_bot_bin.clone(),
            venue_cancel_timeout: VENUE_CANCEL_TIMEOUT,
        }
    }
}

/// Run until `stop` holds (checked between messages), or a fatal error.
pub fn run(
    settings: &RunSettings,
    config: RiskMonitorConfig,
    stop: impl Fn() -> bool,
) -> Result<()> {
    let state = if settings.observe_only {
        StateFile::default()
    } else {
        state_file::load(&settings.state_path)?
    };
    let session_id = new_monitor_session_id();
    let mut audit = AuditLog::open(&settings.output_dir, &session_id)?;
    audit.write(AuditRecord::new("monitor_started").detail(format!(
        "session_id={session_id} observe_only={} nats={} subjects={:?} control_subject={} \
         state_path={} monte_bot_bin={} restored_strategies={} config: {}",
        settings.observe_only,
        settings.nats_label,
        settings.strategy_subjects,
        settings.control_subject,
        if settings.observe_only {
            "none".to_owned()
        } else {
            settings.state_path.display().to_string()
        },
        settings.monte_bot_bin.display(),
        state.strategies.len(),
        config.summary(),
    )));
    let (jobs, control_results) =
        spawn_control_worker(settings.nats_addr.clone(), settings.control_reply_timeout);
    // An observe-only monitor never cancels, so it starts no cancel worker.
    let (cancel_jobs, cancel_results) = if settings.observe_only {
        (None, None)
    } else {
        let (cancel_jobs, cancel_results) = spawn_venue_cancel_worker(
            settings.monte_bot_bin.clone(),
            settings.venue_cancel_timeout,
        );
        (Some(cancel_jobs), Some(cancel_results))
    };
    let results = Results {
        control: control_results,
        venue_cancel: cancel_results,
    };
    let mut monitor = Monitor::new(
        config,
        settings.observe_only,
        Some(settings.state_path.clone()),
        state,
        audit,
        jobs,
        cancel_jobs,
        Instant::now(),
    );
    let mut subjects = settings.strategy_subjects.clone();
    subjects.push(settings.control_subject.clone());

    while !stop() {
        let client = NatsClient::connect_with_timeouts(
            &settings.nats_addr,
            "monte-risk-monitor",
            &subjects,
            CONNECT_TIMEOUT,
            IO_TIMEOUT,
        );
        match client {
            Ok(client) => {
                eprintln!("risk_monitor: connected to {}", settings.nats_label);
                monitor.on_connected(Instant::now());
                let served = serve(settings, &mut monitor, &results, client, &stop);
                monitor.on_disconnected(Instant::now());
                served?;
            }
            Err(error) => {
                if PermissionsViolation::find(&error).is_some() {
                    return Err(error).context("NATS refused the risk monitor's subscription");
                }
                eprintln!(
                    "risk_monitor: failed to connect to {}: {error:#}; retrying in {:?}",
                    settings.nats_label, settings.reconnect_delay
                );
                if monitor.is_connected() {
                    monitor.on_disconnected(Instant::now());
                }
                // Stop retries and saves go on while disconnected; staleness
                // and venue cancels wait for the connection.
                let until = Instant::now() + settings.reconnect_delay;
                while Instant::now() < until && !stop() {
                    drain_results(&mut monitor, &results);
                    monitor.tick(Instant::now());
                    std::thread::sleep(POLL_TIMEOUT);
                }
            }
        }
    }
    Ok(())
}

/// Read one connection until it drops (`Ok`) or the server refuses the
/// subscription (`Err`).
fn serve(
    settings: &RunSettings,
    monitor: &mut Monitor,
    results: &Results,
    mut client: NatsClient,
    stop: &impl Fn() -> bool,
) -> Result<()> {
    let mut last_tick = Instant::now();
    while !stop() {
        drain_results(monitor, results);
        let message = client.next_message_timeout(POLL_TIMEOUT);
        let now = Instant::now();
        match message {
            Ok(Some(message)) if message.subject == settings.control_subject => {
                answer_monitor_control(monitor, &mut client, &message, now);
            }
            Ok(Some(message)) => {
                match serde_json::from_slice::<StrategyStatusMessage>(&message.payload) {
                    Ok(status) => monitor.handle_status(&status, now),
                    Err(error) => monitor.audit(
                        AuditRecord::new("status_invalid")
                            .detail(format!("{}: {error}", message.subject)),
                    ),
                }
            }
            Ok(None) => {}
            Err(error) => match PermissionsViolation::find(&error) {
                Some(violation) if violation.is_subscription() => {
                    bail!("NATS refused the risk monitor's subscription: {violation}");
                }
                Some(violation) => eprintln!("risk_monitor: {violation}"),
                None => {
                    monitor
                        .audit(AuditRecord::new("nats_disconnected").detail(format!("{error:#}")));
                    return Ok(());
                }
            },
        }
        // Statuses from many strategies can keep the connection busy, so
        // the tick runs on time rather than only when it is idle.
        if now.duration_since(last_tick) >= TICK_INTERVAL {
            monitor.tick(now);
            last_tick = now;
        }
    }
    Ok(())
}

/// The worker threads' result channels.
struct Results {
    control: Receiver<ControlResult>,
    venue_cancel: Option<Receiver<VenueCancelResult>>,
}

fn drain_results(monitor: &mut Monitor, results: &Results) {
    while let Ok(result) = results.control.try_recv() {
        monitor.handle_control_result(result, Instant::now());
    }
    if let Some(venue_cancel) = &results.venue_cancel {
        while let Ok(result) = venue_cancel.try_recv() {
            monitor.handle_venue_cancel_result(result, Instant::now());
        }
    }
}

fn answer_monitor_control(
    monitor: &mut Monitor,
    client: &mut NatsClient,
    message: &NatsMessage,
    now: Instant,
) {
    let reply = monitor.handle_monitor_control(&message.payload, now);
    if let Some(reply_subject) = &message.reply
        && let Err(error) = client.publish_with_reply(reply_subject, None, &reply)
    {
        eprintln!("risk_monitor: failed to answer a control request: {error:#}");
    }
}
