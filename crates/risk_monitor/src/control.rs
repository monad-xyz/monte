//! Control requests the risk monitor sends: `set_mode` to a strategy, on a
//! worker thread so a slow reply never holds up status evaluation, and the
//! one-shot `clear_latch` request `--clear-latch` sends to a running monitor.

use monte_market_data::live_consume::{NatsClient, PermissionsViolation};
use serde::Deserialize;
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::Duration;

pub const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);
const JOB_QUEUE_CAPACITY: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlKind {
    Stop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlJob {
    pub strategy_id: String,
    pub kind: ControlKind,
    pub control_subject: String,
    pub payload: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlOutcome {
    Accepted { message: String },
    Rejected { message: String },
    Timeout,
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlResult {
    pub strategy_id: String,
    pub kind: ControlKind,
    pub outcome: ControlOutcome,
}

/// A strategy's or the monitor's reply to a control request. Other fields,
/// such as the strategy's status, are ignored.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ControlReply {
    pub accepted: bool,
    #[serde(default)]
    pub message: String,
}

/// The `set_mode: Stopped` request for `strategy_id`.
pub fn stop_payload(strategy_id: &str, reason: &str) -> Vec<u8> {
    json!({
        "strategy_id": strategy_id,
        "command": "set_mode",
        "mode": "Stopped",
        "reason": reason,
    })
    .to_string()
    .into_bytes()
}

/// Start the worker. Jobs go in on the returned sender; each one's result
/// comes back on the receiver. The worker ends when the sender is dropped.
pub fn spawn_control_worker(
    nats_addr: String,
    reply_timeout: Duration,
) -> (SyncSender<ControlJob>, Receiver<ControlResult>) {
    let (job_tx, job_rx) = mpsc::sync_channel::<ControlJob>(JOB_QUEUE_CAPACITY);
    let (result_tx, result_rx) = mpsc::channel();
    thread::Builder::new()
        .name("risk-monitor-control".to_owned())
        .spawn(move || {
            for job in job_rx {
                let outcome = request(
                    &nats_addr,
                    &job.control_subject,
                    &job.payload,
                    reply_timeout,
                );
                let result = ControlResult {
                    strategy_id: job.strategy_id,
                    kind: job.kind,
                    outcome,
                };
                if result_tx.send(result).is_err() {
                    return;
                }
            }
        })
        .expect("risk monitor control thread must spawn");
    (job_tx, result_rx)
}

/// Send one request on its own connection and wait for the reply.
pub fn request(
    nats_addr: &str,
    subject: &str,
    payload: &[u8],
    reply_timeout: Duration,
) -> ControlOutcome {
    match request_raw(nats_addr, subject, payload, reply_timeout) {
        Ok(Some(reply)) => match serde_json::from_slice::<ControlReply>(&reply) {
            Ok(ControlReply {
                accepted: true,
                message,
            }) => ControlOutcome::Accepted { message },
            Ok(ControlReply {
                accepted: false,
                message,
            }) => ControlOutcome::Rejected { message },
            Err(error) => ControlOutcome::Error(format!("invalid control reply: {error}")),
        },
        Ok(None) => ControlOutcome::Timeout,
        Err(error) => ControlOutcome::Error(error),
    }
}

fn request_raw(
    nats_addr: &str,
    subject: &str,
    payload: &[u8],
    reply_timeout: Duration,
) -> Result<Option<Vec<u8>>, String> {
    static INBOX_COUNTER: AtomicU64 = AtomicU64::new(0);
    let inbox = format!(
        "_INBOX.risk_monitor.{}.{}",
        std::process::id(),
        INBOX_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let describe = |error: anyhow::Error| match PermissionsViolation::find(&error) {
        // A denied publish or reply inbox: the server's reason, not a
        // timeout, is what the operator needs to see.
        Some(violation) => format!("control request refused: {violation}"),
        None => format!("{error:#}"),
    };
    let mut client = NatsClient::connect_with_timeouts(
        nats_addr,
        "monte-risk-monitor-control",
        std::slice::from_ref(&inbox),
        CONTROL_TIMEOUT,
        CONTROL_TIMEOUT,
    )
    .map_err(describe)?;
    client
        .publish_with_reply(subject, Some(&inbox), payload)
        .map_err(describe)?;
    let reply = client
        .next_message_timeout(reply_timeout)
        .map_err(describe)?;
    Ok(reply.map(|message| message.payload))
}

/// Ask the monitor listening on `control_subject` to clear `strategy_id`'s
/// latch. The reply, or why there was none.
pub fn request_clear_latch(
    nats_addr: &str,
    control_subject: &str,
    strategy_id: &str,
) -> Result<ControlReply, String> {
    let payload = json!({"command": "clear_latch", "strategy_id": strategy_id}).to_string();
    match request_raw(
        nats_addr,
        control_subject,
        payload.as_bytes(),
        CONTROL_TIMEOUT,
    )? {
        Some(reply) => serde_json::from_slice(&reply)
            .map_err(|error| format!("invalid reply from the risk monitor: {error}")),
        None => Err(format!(
            "no reply from a risk monitor on {control_subject} within {CONTROL_TIMEOUT:?}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    /// A one-connection NATS server: reads the client's `PUB`, hands its
    /// subject and payload to `respond`, and writes back what it returns as
    /// the reply (nothing for `None`).
    fn scripted_server(
        respond: impl FnOnce(&str, &[u8]) -> Option<Vec<u8>> + Send + 'static,
    ) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            socket.write_all(b"INFO {}\r\n").unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let mut line = String::new();
            while !line.starts_with("PUB ") {
                line.clear();
                reader.read_line(&mut line).unwrap();
            }
            let parts: Vec<&str> = line.split_whitespace().collect();
            let reply_subject = parts[2].to_owned();
            assert!(reply_subject.starts_with("_INBOX.risk_monitor."));
            let mut payload = vec![0u8; parts[3].parse().unwrap()];
            reader.read_exact(&mut payload).unwrap();
            if let Some(response) = respond(parts[1], &payload) {
                write!(socket, "MSG {reply_subject} 1 {}\r\n", response.len()).unwrap();
                socket.write_all(&response).unwrap();
                socket.write_all(b"\r\n").unwrap();
            }
            // Hold the connection until the client closes it.
            let mut rest = String::new();
            while reader.read_line(&mut rest).is_ok_and(|read| read > 0) {}
        });
        (addr, server)
    }

    #[test]
    fn a_stop_request_carries_the_command_and_reads_an_accepted_reply() {
        let (addr, server) = scripted_server(|subject, payload| {
            assert_eq!(subject, "strategy.test.control");
            let request: serde_json::Value = serde_json::from_slice(payload).unwrap();
            assert_eq!(request["strategy_id"], "Strategy:test");
            assert_eq!(request["command"], "set_mode");
            assert_eq!(request["mode"], "Stopped");
            assert_eq!(request["reason"], "risk_monitor: drawdown");
            Some(br#"{"accepted":true,"message":"mode updated","status":{"x":1}}"#.to_vec())
        });
        let outcome = request(
            &addr,
            "strategy.test.control",
            &stop_payload("Strategy:test", "risk_monitor: drawdown"),
            Duration::from_secs(3),
        );
        assert_eq!(
            outcome,
            ControlOutcome::Accepted {
                message: "mode updated".to_owned()
            }
        );
        server.join().unwrap();
    }

    #[test]
    fn a_rejected_reply_is_rejected() {
        let (addr, server) = scripted_server(|_, _| {
            Some(br#"{"accepted":false,"message":"invalid mode"}"#.to_vec())
        });
        let outcome = request(
            &addr,
            "strategy.test.control",
            b"{}",
            Duration::from_secs(3),
        );
        assert_eq!(
            outcome,
            ControlOutcome::Rejected {
                message: "invalid mode".to_owned()
            }
        );
        server.join().unwrap();
    }

    #[test]
    fn no_reply_is_a_timeout() {
        let (addr, server) = scripted_server(|_, _| None);
        let outcome = request(
            &addr,
            "strategy.test.control",
            b"{}",
            Duration::from_millis(200),
        );
        assert_eq!(outcome, ControlOutcome::Timeout);
        server.join().unwrap();
    }

    #[test]
    fn an_unreachable_server_is_an_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let outcome = request(
            &addr,
            "strategy.test.control",
            b"{}",
            Duration::from_millis(200),
        );
        assert!(matches!(outcome, ControlOutcome::Error(_)), "{outcome:?}");
    }

    #[test]
    fn the_worker_returns_each_jobs_result() {
        let (addr, server) =
            scripted_server(|_, _| Some(br#"{"accepted":true,"message":"mode updated"}"#.to_vec()));
        let (jobs, results) = spawn_control_worker(addr, Duration::from_secs(3));
        jobs.send(ControlJob {
            strategy_id: "Strategy:test".to_owned(),
            kind: ControlKind::Stop,
            control_subject: "strategy.test.control".to_owned(),
            payload: stop_payload("Strategy:test", "r"),
        })
        .unwrap();
        let result = results.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(result.strategy_id, "Strategy:test");
        assert_eq!(result.kind, ControlKind::Stop);
        assert!(matches!(result.outcome, ControlOutcome::Accepted { .. }));
        server.join().unwrap();
    }

    #[test]
    fn clear_latch_sends_its_command_and_reads_the_reply() {
        let (addr, server) = scripted_server(|subject, payload| {
            assert_eq!(subject, "risk_monitor.control");
            let request: serde_json::Value = serde_json::from_slice(payload).unwrap();
            assert_eq!(request["command"], "clear_latch");
            assert_eq!(request["strategy_id"], "Strategy:test");
            Some(br#"{"accepted":true,"message":"latch cleared"}"#.to_vec())
        });
        let reply = request_clear_latch(&addr, "risk_monitor.control", "Strategy:test").unwrap();
        assert_eq!(
            reply,
            ControlReply {
                accepted: true,
                message: "latch cleared".to_owned()
            }
        );
        server.join().unwrap();
    }
}
