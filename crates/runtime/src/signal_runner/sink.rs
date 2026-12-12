//! Output envelope schema and non-blocking sinks for `monte_signal_runner`.

use monte_config::{DEFAULT_SIGNAL_NATS_PREFIX, SignalSinkConfig};
use monte_core::SignalId;
use monte_market_data::live_consume::{NatsClient, PermissionDenials};
use monte_signals::SignalValue;
use serde::{Serialize, Serializer};
use std::io::{self, BufWriter, ErrorKind, Write};
use std::net::TcpStream;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::SignalRunnerError;

/// Current wire schema version emitted by `monte_signal_runner`.
pub const SIGNAL_ENVELOPE_SCHEMA_VERSION: u32 = 1;

const SINK_QUEUE_CAPACITY: usize = 16_384;
const STREAM_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const FLUSH_WAIT_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(not(test))]
const RECONNECT_INITIAL_DELAY: Duration = Duration::from_millis(250);
#[cfg(test)]
const RECONNECT_INITIAL_DELAY: Duration = Duration::from_millis(20);
#[cfg(not(test))]
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(5);
#[cfg(test)]
const RECONNECT_MAX_DELAY: Duration = Duration::from_millis(100);
#[cfg(not(test))]
const NATS_ANSWER_INTERVAL: Duration = Duration::from_secs(1);
#[cfg(test)]
const NATS_ANSWER_INTERVAL: Duration = Duration::from_millis(50);

/// Serialized signal value inside [`SignalEnvelope`].
#[derive(Clone, Debug, PartialEq)]
pub enum SignalOutputValue {
    Number(f64),
    Integer(i128),
    Text(String),
}

impl SignalOutputValue {
    /// Convert from `SignalValue`, rejecting non-finite floating-point values.
    pub fn from_signal_value(value: &SignalValue) -> Option<Self> {
        match value {
            SignalValue::Number(v) if v.is_finite() => Some(Self::Number(*v)),
            SignalValue::Number(_) => None,
            SignalValue::Integer(v) => Some(Self::Integer(*v)),
            SignalValue::Text(v) => Some(Self::Text(v.clone())),
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(v) => Some(*v),
            Self::Integer(v) => Some(*v as f64),
            Self::Text(_) => None,
        }
    }
}

impl Serialize for SignalOutputValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Number(v) => serializer.serialize_f64(*v),
            Self::Integer(v) => serializer.serialize_i128(*v),
            Self::Text(v) => serializer.serialize_str(v),
        }
    }
}

/// JSON output envelope emitted for each named signal output.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SignalEnvelope {
    pub schema_version: u32,
    pub group: String,
    pub name: String,
    pub signal_id: SignalId,
    pub value: Option<SignalOutputValue>,
    pub valid: bool,
    pub event_ts_ns: u64,
    pub received_ts_ns: u64,
    pub published_ts_ns: u64,
}

/// Destination receiving [`SignalEnvelope`] values from [`super::SignalRunner`].
pub trait SignalSink {
    fn emit(&mut self, envelope: &SignalEnvelope);

    fn flush(&mut self) {}

    fn dropped_count(&self) -> u64 {
        0
    }
}

/// Concrete runtime sink opened from [`SignalSinkConfig`].
pub enum RuntimeSignalSink {
    Nats(NatsSignalSink),
    Stream(LineStreamSignalSink),
    Stdout(StdoutSignalSink),
}

impl RuntimeSignalSink {
    pub(super) fn open(
        sink: &SignalSinkConfig,
        nats_addr: &str,
    ) -> Result<Self, SignalRunnerError> {
        match sink {
            SignalSinkConfig::Nats { subject_prefix } => {
                let prefix = subject_prefix
                    .as_deref()
                    .unwrap_or(DEFAULT_SIGNAL_NATS_PREFIX)
                    .to_owned();
                Ok(Self::Nats(NatsSignalSink::connect(
                    nats_addr.to_owned(),
                    prefix,
                )))
            }
            SignalSinkConfig::Tcp { addr } => Ok(Self::Stream(LineStreamSignalSink::connect(
                StreamEndpoint::Tcp(addr.clone()),
            ))),
            SignalSinkConfig::Unix { path } => {
                #[cfg(unix)]
                {
                    Ok(Self::Stream(LineStreamSignalSink::connect(
                        StreamEndpoint::Unix(PathBuf::from(path)),
                    )))
                }
                #[cfg(not(unix))]
                {
                    let _ = path;
                    Err(SignalRunnerError::Usage(
                        "unix domain socket sink is only supported on Unix platforms".to_owned(),
                    ))
                }
            }
            SignalSinkConfig::Stdout => Ok(Self::Stdout(StdoutSignalSink::new())),
        }
    }
}

impl SignalSink for RuntimeSignalSink {
    fn emit(&mut self, envelope: &SignalEnvelope) {
        match self {
            Self::Nats(sink) => sink.emit(envelope),
            Self::Stream(sink) => sink.emit(envelope),
            Self::Stdout(sink) => sink.emit(envelope),
        }
    }

    fn flush(&mut self) {
        match self {
            Self::Nats(sink) => sink.flush(),
            Self::Stream(sink) => sink.flush(),
            Self::Stdout(sink) => sink.flush(),
        }
    }

    fn dropped_count(&self) -> u64 {
        match self {
            Self::Nats(sink) => sink.dropped_count(),
            Self::Stream(sink) => sink.dropped_count(),
            Self::Stdout(sink) => sink.dropped_count(),
        }
    }
}

enum NatsCommand {
    Publish { subject: String, payload: Vec<u8> },
    Flush(SyncSender<()>),
}

/// Best-effort Core NATS signal publisher running on a dedicated background
/// thread so slow or disconnected consumers never stall the market-data loop.
pub struct NatsSignalSink {
    subject_prefix: String,
    sender: Option<SyncSender<NatsCommand>>,
    dropped: Arc<AtomicU64>,
    worker: Option<JoinHandle<()>>,
}

impl NatsSignalSink {
    pub fn connect(nats_addr: String, subject_prefix: String) -> Self {
        let initial_client = match NatsClient::connect(&nats_addr, "monte-signal-runner-pub", &[]) {
            Ok(client) => Some(client),
            Err(error) => {
                eprintln!(
                    "signal runner NATS sink initial connect failed (will retry in background): \
                     {error:#}"
                );
                None
            }
        };
        let (sender, receiver) = mpsc::sync_channel(SINK_QUEUE_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));
        let worker_dropped = Arc::clone(&dropped);
        let worker = thread::Builder::new()
            .name("signal-runner-nats-sink".to_owned())
            .spawn(move || {
                nats_sink_loop(nats_addr, initial_client, receiver, worker_dropped);
            })
            .expect("signal runner NATS sink thread must spawn");
        Self {
            subject_prefix,
            sender: Some(sender),
            dropped,
            worker: Some(worker),
        }
    }
}

impl SignalSink for NatsSignalSink {
    fn emit(&mut self, envelope: &SignalEnvelope) {
        let Some(sender) = self.sender.as_ref() else {
            return;
        };
        let payload = match serde_json::to_vec(envelope) {
            Ok(payload) => payload,
            Err(error) => {
                eprintln!(
                    "signal runner failed to serialize envelope for {}: {error}",
                    envelope.name
                );
                record_drop(&self.dropped, "NATS sink");
                return;
            }
        };
        let subject = format!(
            "{}.{}.{}",
            self.subject_prefix, envelope.group, envelope.name
        );
        match sender.try_send(NatsCommand::Publish { subject, payload }) {
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                record_drop(&self.dropped, "NATS sink");
            }
        }
    }

    fn flush(&mut self) {
        let Some(sender) = self.sender.as_ref() else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if sender.send(NatsCommand::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(FLUSH_WAIT_TIMEOUT);
        }
    }

    fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl Drop for NatsSignalSink {
    fn drop(&mut self) {
        self.flush();
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn nats_sink_loop(
    nats_addr: String,
    mut client: Option<NatsClient>,
    rx: Receiver<NatsCommand>,
    dropped: Arc<AtomicU64>,
) {
    let mut answered_at = Instant::now();
    let mut denials = PermissionDenials::default();
    let mut reconnect_delay = RECONNECT_INITIAL_DELAY;
    let mut next_reconnect = Instant::now();

    loop {
        if answered_at.elapsed() >= NATS_ANSWER_INTERVAL {
            answered_at = Instant::now();
            if let Some(nats) = client.as_mut()
                && let Err(error) =
                    nats.answer_server_skipping_denials(&mut denials, "signal runner NATS sink")
            {
                eprintln!("signal runner NATS sink connection lost: {error:#}");
                client = None;
                next_reconnect = Instant::now();
            }
        }

        let command = match rx.recv_timeout(NATS_ANSWER_INTERVAL) {
            Ok(command) => command,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };

        match command {
            NatsCommand::Flush(ack) => {
                let _ = ack.try_send(());
            }
            NatsCommand::Publish { subject, payload } => {
                if client.is_none() && Instant::now() >= next_reconnect {
                    match NatsClient::connect(&nats_addr, "monte-signal-runner-pub", &[]) {
                        Ok(connected) => {
                            client = Some(connected);
                            reconnect_delay = RECONNECT_INITIAL_DELAY;
                        }
                        Err(error) => {
                            eprintln!("signal runner NATS sink reconnect failed: {error:#}");
                            next_reconnect = Instant::now() + reconnect_delay;
                            reconnect_delay = (reconnect_delay * 2).min(RECONNECT_MAX_DELAY);
                        }
                    }
                }
                let Some(nats) = client.as_mut() else {
                    record_drop(&dropped, "NATS sink");
                    continue;
                };
                if let Err(error) = nats.publish(&subject, &payload) {
                    eprintln!("signal runner NATS sink publish failed: {error:#}");
                    client = None;
                    next_reconnect = Instant::now() + reconnect_delay;
                    reconnect_delay = (reconnect_delay * 2).min(RECONNECT_MAX_DELAY);
                    record_drop(&dropped, "NATS sink");
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
enum StreamEndpoint {
    Tcp(String),
    #[cfg(unix)]
    Unix(PathBuf),
}

impl StreamEndpoint {
    fn label(&self) -> String {
        match self {
            Self::Tcp(addr) => format!("TCP sink {addr}"),
            #[cfg(unix)]
            Self::Unix(path) => format!("Unix sink {}", path.display()),
        }
    }

    fn connect(&self) -> io::Result<Box<dyn Write + Send>> {
        match self {
            Self::Tcp(addr) => {
                let stream = TcpStream::connect(addr)?;
                let _ = stream.set_nodelay(true);
                let _ = stream.set_write_timeout(Some(STREAM_WRITE_TIMEOUT));
                Ok(Box::new(stream))
            }
            #[cfg(unix)]
            Self::Unix(path) => {
                let stream = UnixStream::connect(path)?;
                let _ = stream.set_write_timeout(Some(STREAM_WRITE_TIMEOUT));
                Ok(Box::new(stream))
            }
        }
    }
}

enum StreamCommand {
    Line(Vec<u8>),
    Flush(SyncSender<()>),
}

/// Non-blocking newline-delimited JSON sink for TCP and Unix domain sockets.
/// Reconnects automatically on peer disconnects without blocking or panicking
/// the market-data loop.
pub struct LineStreamSignalSink {
    label: String,
    sender: Option<SyncSender<StreamCommand>>,
    dropped: Arc<AtomicU64>,
    worker: Option<JoinHandle<()>>,
}

impl LineStreamSignalSink {
    fn connect(endpoint: StreamEndpoint) -> Self {
        let label = endpoint.label();
        let initial_writer = match endpoint.connect() {
            Ok(writer) => Some(writer),
            Err(error) => {
                eprintln!(
                    "signal runner {label} initial connect failed (will retry in background): \
                     {error}"
                );
                None
            }
        };
        let (sender, receiver) = mpsc::sync_channel(SINK_QUEUE_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));
        let worker_dropped = Arc::clone(&dropped);
        let worker = thread::Builder::new()
            .name("signal-runner-stream-sink".to_owned())
            .spawn(move || {
                stream_sink_loop(endpoint, initial_writer, receiver, worker_dropped);
            })
            .expect("signal runner stream sink thread must spawn");
        Self {
            label,
            sender: Some(sender),
            dropped,
            worker: Some(worker),
        }
    }
}

impl SignalSink for LineStreamSignalSink {
    fn emit(&mut self, envelope: &SignalEnvelope) {
        let Some(sender) = self.sender.as_ref() else {
            return;
        };
        let mut line = match serde_json::to_vec(envelope) {
            Ok(bytes) => bytes,
            Err(error) => {
                eprintln!(
                    "signal runner failed to serialize envelope for {}: {error}",
                    envelope.name
                );
                record_drop(&self.dropped, &self.label);
                return;
            }
        };
        line.push(b'\n');
        match sender.try_send(StreamCommand::Line(line)) {
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                record_drop(&self.dropped, &self.label);
            }
        }
    }

    fn flush(&mut self) {
        let Some(sender) = self.sender.as_ref() else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if sender.send(StreamCommand::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(FLUSH_WAIT_TIMEOUT);
        }
    }

    fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl Drop for LineStreamSignalSink {
    fn drop(&mut self) {
        self.flush();
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn stream_sink_loop(
    endpoint: StreamEndpoint,
    mut writer: Option<Box<dyn Write + Send>>,
    rx: Receiver<StreamCommand>,
    dropped: Arc<AtomicU64>,
) {
    let label = endpoint.label();
    let mut reconnect_delay = RECONNECT_INITIAL_DELAY;
    let mut next_reconnect = Instant::now();

    while let Ok(command) = rx.recv() {
        match command {
            StreamCommand::Flush(ack) => {
                if let Some(stream) = writer.as_mut()
                    && let Err(error) = stream.flush()
                {
                    eprintln!("signal runner {label} flush failed: {error}");
                    writer = None;
                }
                let _ = ack.try_send(());
            }
            StreamCommand::Line(line) => {
                if writer.is_none() && Instant::now() >= next_reconnect {
                    match endpoint.connect() {
                        Ok(connected) => {
                            writer = Some(connected);
                            reconnect_delay = RECONNECT_INITIAL_DELAY;
                        }
                        Err(error) => {
                            eprintln!("signal runner {label} reconnect failed: {error}");
                            next_reconnect = Instant::now() + reconnect_delay;
                            reconnect_delay = (reconnect_delay * 2).min(RECONNECT_MAX_DELAY);
                        }
                    }
                }
                let Some(stream) = writer.as_mut() else {
                    record_drop(&dropped, &label);
                    continue;
                };
                if let Err(error) = stream.write_all(&line).and_then(|()| stream.flush()) {
                    eprintln!("signal runner {label} write failed: {error}");
                    writer = None;
                    next_reconnect = Instant::now() + reconnect_delay;
                    reconnect_delay = (reconnect_delay * 2).min(RECONNECT_MAX_DELAY);
                    record_drop(&dropped, &label);
                }
            }
        }
    }
    if let Some(stream) = writer.as_mut() {
        let _ = stream.flush();
    }
}

/// Newline-delimited JSON sink writing to standard output without panicking on
/// broken pipes.
pub struct StdoutSignalSink {
    writer: BufWriter<io::Stdout>,
    closed: bool,
    dropped: u64,
}

impl StdoutSignalSink {
    pub fn new() -> Self {
        Self {
            writer: BufWriter::new(io::stdout()),
            closed: false,
            dropped: 0,
        }
    }
}

impl Default for StdoutSignalSink {
    fn default() -> Self {
        Self::new()
    }
}

impl SignalSink for StdoutSignalSink {
    fn emit(&mut self, envelope: &SignalEnvelope) {
        if self.closed {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        let Ok(mut line) = serde_json::to_vec(envelope) else {
            self.dropped = self.dropped.saturating_add(1);
            return;
        };
        line.push(b'\n');
        if let Err(error) = self
            .writer
            .write_all(&line)
            .and_then(|()| self.writer.flush())
        {
            self.dropped = self.dropped.saturating_add(1);
            if error.kind() == ErrorKind::BrokenPipe {
                eprintln!("signal runner stdout sink closed (broken pipe)");
                self.closed = true;
            } else if self.dropped == 1 || self.dropped.is_power_of_two() {
                eprintln!("signal runner stdout sink write failed: {error}");
            }
        }
    }

    fn flush(&mut self) {
        if !self.closed {
            let _ = self.writer.flush();
        }
    }

    fn dropped_count(&self) -> u64 {
        self.dropped
    }
}

fn record_drop(counter: &AtomicU64, label: &str) {
    let dropped = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if dropped == 1 || dropped.is_power_of_two() {
        eprintln!("signal runner {label} dropped {dropped} signal envelope(s)");
    }
}
