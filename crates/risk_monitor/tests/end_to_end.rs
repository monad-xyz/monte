//! The whole risk monitor against a scripted NATS server: statuses in, a
//! `set_mode: Stopped` request out, retried when it gets no reply, confirmed
//! by a status in `Stopped` mode, and a latch cleared over the monitor's
//! control subject.

use monte_risk_monitor::audit::read_records;
use monte_risk_monitor::config::RiskMonitorConfig;
use monte_risk_monitor::run::{RunSettings, run};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(10);

/// One message a client published.
#[derive(Debug)]
struct Published {
    subject: String,
    payload: serde_json::Value,
}

struct FakeNats {
    addr: String,
    /// The monitor's subscriber connections, ready for `MSG`s.
    subscribers: Receiver<TcpStream>,
    /// What the monitor published on its subscriber connection (replies).
    replies: Receiver<Published>,
    /// Control requests, one per control connection.
    requests: Receiver<Published>,
}

/// Accept connections forever. The subscriber connection is handed to the
/// test; each control connection gets the next scripted reply (`None`: no
/// reply).
fn fake_nats(script: Vec<Option<&'static str>>) -> FakeNats {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let (subscriber_tx, subscribers) = mpsc::channel();
    let (reply_tx, replies) = mpsc::channel();
    let (request_tx, requests) = mpsc::channel();
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let subscriber_tx = subscriber_tx.clone();
            let reply_tx = reply_tx.clone();
            let request_tx = request_tx.clone();
            let script = Arc::clone(&script);
            thread::spawn(move || {
                serve_connection(stream, subscriber_tx, reply_tx, request_tx, script)
            });
        }
    });
    FakeNats {
        addr,
        subscribers,
        replies,
        requests,
    }
}

fn serve_connection(
    mut stream: TcpStream,
    subscriber_tx: Sender<TcpStream>,
    reply_tx: Sender<Published>,
    request_tx: Sender<Published>,
    script: Arc<Mutex<VecDeque<Option<&'static str>>>>,
) {
    stream.write_all(b"INFO {}\r\n").unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut control = false;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        if line.starts_with("CONNECT ") {
            control = line.contains("monte-risk-monitor-control");
        }
        if line.trim_end() == "PING" {
            break;
        }
    }
    if !control {
        subscriber_tx.send(stream.try_clone().unwrap()).unwrap();
    }
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        if !line.starts_with("PUB ") {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        let mut payload = vec![0u8; parts.last().unwrap().parse().unwrap()];
        reader.read_exact(&mut payload).unwrap();
        let published = Published {
            subject: parts[1].to_owned(),
            payload: serde_json::from_slice(&payload).unwrap(),
        };
        if !control {
            let _ = reply_tx.send(published);
            continue;
        }
        let inbox = parts[2].to_owned();
        let _ = request_tx.send(published);
        if let Some(Some(reply)) = script.lock().unwrap().pop_front() {
            write!(stream, "MSG {inbox} 1 {}\r\n{reply}\r\n", reply.len()).unwrap();
        }
    }
}

fn send(stream: &mut TcpStream, subject: &str, reply: Option<&str>, payload: &str) {
    let reply = reply.map(|reply| format!(" {reply}")).unwrap_or_default();
    write!(
        stream,
        "MSG {subject} 1{reply} {}\r\n{payload}\r\n",
        payload.len()
    )
    .unwrap();
}

fn status(sequence: u64, mode: &str, pnl: f64) -> String {
    serde_json::json!({
        "schema_version": 1,
        "strategy_id": "Strategy:test",
        "session_id": "test-20261218T000000Z-1",
        "control_subject": "strategy.test.control",
        "timestamp_ns": sequence,
        "sequence": sequence,
        "mode": mode,
        "pnl": pnl,
        "pnl_mark_valid": true,
        "high_water_mark": 0.0,
        "active_orders": [],
        "positions": []
    })
    .to_string()
}

fn audit_events(output_dir: &Path) -> Vec<serde_json::Value> {
    let Ok(entries) = std::fs::read_dir(output_dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.to_string_lossy().ends_with("-risk_events.jsonl"))
        .flat_map(|path| read_records(&path))
        .collect()
}

fn wait_for_event(output_dir: &Path, event: &str) -> serde_json::Value {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(record) = audit_events(output_dir)
            .into_iter()
            .find(|record| record["event"] == event)
        {
            return record;
        }
        assert!(Instant::now() < deadline, "no {event} in the audit log");
        thread::sleep(Duration::from_millis(20));
    }
}

fn settings(addr: &str, output_dir: &Path, observe_only: bool) -> RunSettings {
    RunSettings {
        nats_addr: addr.to_owned(),
        nats_label: format!("nats://{addr}"),
        strategy_subjects: vec!["strategy.*.status".to_owned()],
        control_subject: "risk_monitor.control".to_owned(),
        output_dir: output_dir.to_owned(),
        state_path: output_dir.join("state.json"),
        observe_only,
        reconnect_delay: Duration::from_millis(50),
        control_reply_timeout: Duration::from_millis(300),
        monte_bot_bin: PathBuf::from("/nonexistent/monte_bot"),
        venue_cancel_timeout: Duration::from_secs(5),
    }
}

fn start(settings: RunSettings) -> (Arc<AtomicBool>, thread::JoinHandle<anyhow::Result<()>>) {
    start_with(settings, r#"{"drawdown_shutdown": 50.0}"#)
}

fn start_with(
    settings: RunSettings,
    config: &str,
) -> (Arc<AtomicBool>, thread::JoinHandle<anyhow::Result<()>>) {
    let stop = Arc::new(AtomicBool::new(false));
    let config = RiskMonitorConfig::from_json(config).unwrap();
    let handle = {
        let stop = Arc::clone(&stop);
        thread::spawn(move || run(&settings, config, move || stop.load(Ordering::Relaxed)))
    };
    (stop, handle)
}

fn output_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "monte-risk-monitor-e2e-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn a_drawdown_breach_stops_the_strategy_and_an_operator_clears_the_latch() {
    // The first stop request gets no reply; the retry is accepted.
    let nats = fake_nats(vec![
        None,
        Some(r#"{"accepted":true,"message":"mode updated"}"#),
    ]);
    let dir = output_dir("stop");
    let (stop, monitor) = start(settings(&nats.addr, &dir, false));
    let mut subscriber = nats.subscribers.recv_timeout(WAIT).unwrap();

    send(&mut subscriber, "strategy.test.status", None, "{not json");
    send(
        &mut subscriber,
        "strategy.test.status",
        None,
        &status(1, "Normal", 100.0),
    );
    send(
        &mut subscriber,
        "strategy.test.status",
        None,
        &status(2, "Normal", 40.0),
    );

    let first = nats.requests.recv_timeout(WAIT).unwrap();
    assert_eq!(first.subject, "strategy.test.control");
    assert_eq!(first.payload["strategy_id"], "Strategy:test");
    assert_eq!(first.payload["command"], "set_mode");
    assert_eq!(first.payload["mode"], "Stopped");
    assert_eq!(
        first.payload["reason"],
        "risk_monitor: drawdown 60.0000 reached drawdown_shutdown 50"
    );
    wait_for_event(&dir, "control_timeout");
    let retry = nats.requests.recv_timeout(WAIT).unwrap();
    assert_eq!(retry.payload, first.payload);
    wait_for_event(&dir, "control_accepted");

    send(
        &mut subscriber,
        "strategy.test.status",
        None,
        &status(3, "Stopped", 40.0),
    );
    let confirmed = wait_for_event(&dir, "stop_confirmed");
    assert_eq!(confirmed["strategy_id"], "Strategy:test");
    assert_eq!(confirmed["mode"], "Stopped");

    send(
        &mut subscriber,
        "risk_monitor.control",
        Some("_INBOX.operator.1"),
        r#"{"command":"clear_latch","strategy_id":"Strategy:test"}"#,
    );
    let reply = nats.replies.recv_timeout(WAIT).unwrap();
    assert_eq!(reply.subject, "_INBOX.operator.1");
    assert_eq!(reply.payload["accepted"], true);
    wait_for_event(&dir, "latch_cleared");
    let state = monte_risk_monitor::state_file::load(&dir.join("state.json")).unwrap();
    let ledger = &state.strategies["Strategy:test"];
    assert!(!ledger.latched);
    assert_eq!(ledger.high_water_mark, 40.0);

    let records = audit_events(&dir);
    let events: Vec<&str> = records
        .iter()
        .map(|record| record["event"].as_str().unwrap())
        .collect();
    for expected in [
        "monitor_started",
        "status_invalid",
        "strategy_discovered",
        "latch_set",
        "control_sent",
    ] {
        assert!(events.contains(&expected), "{events:?}");
    }
    assert_eq!(
        events.iter().filter(|event| **event == "latch_set").count(),
        1
    );
    assert!(
        nats.requests.try_recv().is_err(),
        "no stop after the confirmation"
    );

    stop.store(true, Ordering::Relaxed);
    monitor.join().unwrap().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_observe_only_monitor_sends_no_control_request() {
    let nats = fake_nats(vec![Some(r#"{"accepted":true,"message":"mode updated"}"#)]);
    let dir = output_dir("observe");
    let (stop, monitor) = start(settings(&nats.addr, &dir, true));
    let mut subscriber = nats.subscribers.recv_timeout(WAIT).unwrap();
    send(
        &mut subscriber,
        "strategy.test.status",
        None,
        &status(1, "Normal", 100.0),
    );
    send(
        &mut subscriber,
        "strategy.test.status",
        None,
        &status(2, "Normal", 0.0),
    );
    wait_for_event(&dir, "observe_only_would_stop");
    assert!(
        nats.requests
            .recv_timeout(Duration::from_millis(500))
            .is_err()
    );
    assert!(!dir.join("state.json").exists());

    stop.store(true, Ordering::Relaxed);
    monitor.join().unwrap().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_dropped_connection_reconnects_and_keeps_the_ledgers() {
    let nats = fake_nats(vec![]);
    let dir = output_dir("reconnect");
    let mut config = settings(&nats.addr, &dir, true);
    config.reconnect_delay = Duration::from_millis(20);
    let (stop, monitor) = start(config);
    let mut subscriber = nats.subscribers.recv_timeout(WAIT).unwrap();
    send(
        &mut subscriber,
        "strategy.test.status",
        None,
        &status(1, "Normal", 100.0),
    );
    wait_for_event(&dir, "strategy_discovered");
    subscriber.shutdown(std::net::Shutdown::Both).unwrap();
    drop(subscriber);
    wait_for_event(&dir, "nats_disconnected");

    let mut subscriber = nats.subscribers.recv_timeout(WAIT).unwrap();
    // The high-water mark of 100 survived: 40 is a drawdown of 60.
    send(
        &mut subscriber,
        "strategy.test.status",
        None,
        &status(2, "Normal", 40.0),
    );
    let would_stop = wait_for_event(&dir, "observe_only_would_stop");
    assert_eq!(would_stop["drawdown"], 60.0);

    stop.store(true, Ordering::Relaxed);
    monitor.join().unwrap().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_offline_strategy_has_its_venue_orders_canceled_by_its_pre_check() {
    use std::os::unix::fs::PermissionsExt;

    let nats = fake_nats(vec![]);
    let dir = output_dir("venue-cancel");
    std::fs::create_dir_all(&dir).unwrap();
    let argv = dir.join("argv");
    let bin = dir.join("fake_monte_bot");
    std::fs::write(
        &bin,
        format!(
            "#!/bin/sh\nfor arg in \"$@\"; do echo \"$arg\"; done > {}\n\
             echo 'live runtime assembled: canceled resting orders'\n",
            argv.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut settings = settings(&nats.addr, &dir, false);
    settings.monte_bot_bin = bin;
    let config = r#"{
        "drawdown_shutdown": 50.0,
        "stale_warn_seconds": 0.2,
        "stale_offline_seconds": 0.5,
        "strategies": {"Strategy:test": {"drawdown_shutdown": 50.0, "venue_cancel": {
            "runtime_config": "/etc/monte/test/runtime.json",
            "strategy_config": "/etc/monte/test/strategy.json",
            "secrets_env": "/etc/monte/test/secrets.env"
        }}}
    }"#;
    let (stop, monitor) = start_with(settings, config);
    let mut subscriber = nats.subscribers.recv_timeout(WAIT).unwrap();
    send(
        &mut subscriber,
        "strategy.test.status",
        None,
        &status(1, "Normal", 100.0),
    );
    wait_for_event(&dir, "status_offline");
    wait_for_event(&dir, "venue_cancel_started");
    let succeeded = wait_for_event(&dir, "venue_cancel_succeeded");
    assert_eq!(
        succeeded["detail"],
        "live runtime assembled: canceled resting orders"
    );
    let args = std::fs::read_to_string(&argv).unwrap();
    assert!(args.contains("/etc/monte/test/runtime.json\n"), "{args}");
    assert!(args.contains("--live\n--max-messages\n0\n"), "{args}");
    let venue_cancel_dir = dir.join("venue_cancel");
    assert_eq!(std::fs::read_dir(&venue_cancel_dir).unwrap().count(), 0);
    assert!(
        nats.requests.try_recv().is_err(),
        "offline never sends set_mode"
    );

    stop.store(true, Ordering::Relaxed);
    monitor.join().unwrap().unwrap();
    let started = audit_events(&dir)
        .iter()
        .filter(|record| record["event"] == "venue_cancel_started")
        .count();
    assert_eq!(started, 1, "one cancel per offline episode");
    std::fs::remove_dir_all(&dir).unwrap();
}
