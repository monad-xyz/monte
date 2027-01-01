//! Sends order requests over HTTP/1.1 connections it keeps open to one venue.
//!
//! It does three things `reqwest` does not: it spends less time between
//! starting a send and writing the request, it opens connections before an
//! order needs one, and it says when the request was written.
//!
//! **Sent or not.** A failed send is either [`Sent::No`], which is safe to send
//! again, or [`Sent::Maybe`], which never is: the venue may have the order. The
//! line between them is the first byte handed to the connection. This module
//! never writes a request twice.
//!
//! **Connections.** Each carries one request at a time, so a slow submit cannot
//! hold up a cancel. A background task watches the idle ones. It replaces any
//! the venue closes, or that has been idle for so long that the venue might, and
//! opens a spare when every one is busy. An order that still finds none ready
//! opens its own, and says how long that took.
//!
//! Unlike `reqwest`, it does not follow redirects, ask for compressed replies, or
//! use a proxy from the environment.

use crate::worker::now_timestamp_ns;
use futures_util::future::join_all;
use monte_core::Timestamp;
use reqwest::{Method, Url};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use socket2::{SockRef, TcpKeepalive};
use std::future::poll_fn;
use std::io::Write as _;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// Longest to spend on one of the venue's addresses, then on all of them.
const ADDRESS_LIMIT: Duration = Duration::from_secs(3);
const CONNECT_LIMIT: Duration = Duration::from_secs(10);
/// How long to wait to open another connection in the background after failing
/// to, or after the venue closes a new one this soon without an order on it.
const RETRY_DELAY: Duration = Duration::from_secs(1);
/// `reqwest`'s defaults, which notice a connection that died silently.
const KEEPALIVE: Duration = Duration::from_secs(15);
const KEEPALIVE_RETRIES: u32 = 3;
#[cfg(target_os = "linux")]
const UNACKNOWLEDGED_LIMIT: Duration = Duration::from_secs(30);

const MAX_HEAD_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_HEADERS: usize = 128;
/// Headers the sender writes itself. A second copy could change where the venue
/// thinks the request ends.
const OWN_HEADERS: [&str; 6] = [
    "host",
    "accept",
    "accept-encoding",
    "connection",
    "content-length",
    "transfer-encoding",
];

pub(crate) struct OrderSenderConfig {
    /// Names the venue in logs.
    pub venue: &'static str,
    /// `https://host[:port][/prefix]`. Tests can use `http://`.
    pub base_url: String,
    /// Headers that are the same on every request.
    pub headers: Vec<(&'static str, String)>,
    /// Covers the whole request: waiting for a connection, writing, and reading
    /// all of the reply.
    pub timeout: Duration,
    /// How many connections to keep open. More are opened while all are busy.
    pub connections: usize,
    /// Replace a connection idle for this long. Set it above zero and below the
    /// venue's idle timeout. An order written just as the venue closes the connection
    /// may or may not have arrived.
    pub idle_limit: Duration,
    /// Path to `GET` once on each connection opened ahead of an order, for a
    /// venue that soon closes one that has carried no request. Choose a public
    /// endpoint that does not count toward the order rate limit.
    pub warm_up_path: Option<&'static str>,
}

pub(crate) struct OrderRequest<'a> {
    pub method: Method,
    /// Path and query, already encoded, to add to the base URL.
    pub path: &'a str,
    /// Each value is given in parts, such as `["Bearer ", token]`, which go
    /// straight into the request. Joining them first takes microseconds.
    pub headers: &'a [(&'a str, &'a [&'a str])],
    pub body: &'a [u8],
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SendTiming {
    /// When the socket had accepted the whole encrypted request. Empty if it
    /// never did.
    pub send_done_ts: Option<Timestamp>,
    /// When the reply's status and headers had arrived, which is when
    /// `reqwest`'s `send` returns.
    pub response_ts: Option<Timestamp>,
    /// How long the request waited because no connection was ready. It is part
    /// of the time from `send_start_ts` to `send_done_ts`.
    pub connection_wait: Option<Duration>,
}

#[derive(Debug)]
pub(crate) struct OrderReply {
    pub status: u16,
    pub body: Vec<u8>,
    pub timing: SendTiming,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sent {
    /// Nothing was written. Safe to send again.
    No,
    /// Some or all of it may have been written. Never send it again: find out
    /// what happened through the venue's recovery.
    Maybe,
}

impl std::fmt::Display for Sent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::No => "not sent",
            Self::Maybe => "may have been sent",
        })
    }
}

#[derive(Debug)]
pub(crate) struct SendFailure {
    pub sent: Sent,
    pub message: String,
    /// The reply's status, if the failure came while reading its body.
    // For venues, such as Polymarket, that treat a failure with one differently.
    #[cfg_attr(not(test), expect(dead_code))]
    pub status: Option<u16>,
    pub timing: SendTiming,
}

/// Cheap to clone; every clone shares the same connections. They close once the
/// last clone is dropped.
#[derive(Clone)]
pub(crate) struct OrderSender {
    inner: Arc<Inner>,
}

struct Inner {
    venue: &'static str,
    /// Path prefix from the base URL, without a trailing slash.
    prefix: String,
    /// The header lines that never change, starting with `host`.
    fixed_headers: Vec<u8>,
    timeout: Duration,
    dialer: Arc<Dialer>,
    pool: Arc<Pool>,
    maintenance: AbortHandle,
    requests: AtomicU64,
    waits: AtomicU64,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.maintenance.abort();
    }
}

/// How far a request has got. It outlives the attempt, so a timeout can tell.
#[derive(Default)]
struct Progress {
    write_started: bool,
    status: Option<u16>,
    waiting_since: Option<Instant>,
    timing: SendTiming,
}

impl OrderSender {
    /// Open the connections. Fails only if none could be opened. Call it on the
    /// runtime that will send the orders.
    pub(crate) async fn connect(config: OrderSenderConfig) -> Result<Self, String> {
        let roots = webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect();
        Self::connect_trusting(config, roots).await
    }

    /// [`connect`](Self::connect), accepting only certificates from `roots`.
    pub(crate) async fn connect_trusting(
        config: OrderSenderConfig,
        roots: RootCertStore,
    ) -> Result<Self, String> {
        let venue = config.venue;
        let invalid = |what: String| format!("{venue} order sender: {what}");
        if config.connections == 0 {
            return Err(invalid("needs at least one connection".to_owned()));
        }
        if config.idle_limit.is_zero() {
            return Err(invalid("idle_limit must be positive".to_owned()));
        }
        let url = Url::parse(&config.base_url)
            .map_err(|e| invalid(format!("base URL {:?}: {e}", config.base_url)))?;
        let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
            return Err(invalid(format!(
                "base URL {:?} has no host",
                config.base_url
            )));
        };
        let authority = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        let mut fixed_headers = format!("host: {authority}\r\naccept: */*\r\n").into_bytes();
        for (name, value) in &config.headers {
            write_header(&mut fixed_headers, name, &[value]).map_err(invalid)?;
        }
        // A URL writes an IPv6 address in brackets.
        let host = host.trim_matches(['[', ']']).to_owned();
        let tls = match url.scheme() {
            "http" => None,
            "https" => {
                let name = ServerName::try_from(host.clone())
                    .map_err(|e| invalid(format!("host {host:?}: {e}")))?;
                Some((TlsConnector::from(tls_config(roots)?), name))
            }
            other => return Err(invalid(format!("cannot use a {other:?} URL"))),
        };
        let prefix = url.path().trim_end_matches('/').to_owned();
        let warm_up = config.warm_up_path.map(|path| {
            let mut request = format!("GET {prefix}{path} HTTP/1.1\r\n").into_bytes();
            request.extend_from_slice(&fixed_headers);
            request.extend_from_slice(b"\r\n");
            request
        });
        let dialer = Arc::new(Dialer {
            host,
            port,
            tls,
            warm_up,
        });

        let opened = join_all((0..config.connections).map(|_| dialer.open_ahead())).await;
        let pool = Arc::new(Pool::default());
        let mut failure = String::new();
        for connection in opened {
            match connection {
                Ok(connection) => pool.add(connection),
                Err(error) => failure = error,
            }
        }
        if pool.state().idle.is_empty() {
            return Err(invalid(failure));
        }
        let maintenance = tokio::spawn(maintain(
            venue,
            pool.clone(),
            dialer.clone(),
            config.connections,
            config.idle_limit,
        ))
        .abort_handle();
        Ok(Self {
            inner: Arc::new(Inner {
                venue,
                prefix,
                fixed_headers,
                timeout: config.timeout,
                dialer,
                pool,
                maintenance,
                requests: AtomicU64::new(0),
                waits: AtomicU64::new(0),
            }),
        })
    }

    /// Send one request and read its reply, whatever its status. Take
    /// `send_start_ts` just before calling this. Dropping the future closes its
    /// connection; the venue may still have the order.
    pub(crate) async fn send(&self, request: &OrderRequest<'_>) -> Result<OrderReply, SendFailure> {
        let mut progress = Progress::default();
        let deadline = Instant::now() + self.inner.timeout;
        let result =
            match timeout_at(deadline, self.attempt(request, &mut progress, deadline)).await {
                Ok(result) => result,
                Err(_) => Err(self.timeout_message()),
            };
        if let Some(since) = progress.waiting_since {
            // Timed out while waiting.
            progress.timing.connection_wait = Some(since.elapsed());
        }
        self.count(&progress.timing);
        let timing = progress.timing;
        match result {
            Ok((status, body)) => Ok(OrderReply {
                status,
                body,
                timing,
            }),
            Err(message) => Err(SendFailure {
                sent: if progress.write_started {
                    Sent::Maybe
                } else {
                    Sent::No
                },
                message,
                status: progress.status,
                timing,
            }),
        }
    }

    fn timeout_message(&self) -> String {
        format!("timed out after {:?}", self.inner.timeout)
    }

    fn count(&self, timing: &SendTiming) {
        let requests = self.inner.requests.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some(wait) = timing.connection_wait {
            let waits = self.inner.waits.fetch_add(1, Ordering::Relaxed) + 1;
            eprintln!(
                "{}: an order request waited {wait:.1?} for a connection ({waits} of {requests} so far)",
                self.inner.venue
            );
        }
    }

    async fn attempt(
        &self,
        request: &OrderRequest<'_>,
        progress: &mut Progress,
        deadline: Instant,
    ) -> Result<(u16, Vec<u8>), String> {
        let mut lease = match self.inner.pool.take() {
            Some(lease) => lease,
            // Boxed to keep this future small: every order moves it.
            None => Box::pin(self.wait_for_connection(progress)).await?,
        };
        if let Err(error) = self.encode(request, &mut lease.connection().request) {
            lease.finish();
            return Err(error);
        }
        // Tokio polls the attempt before its timer. A connection can become
        // available while this task is asleep past the deadline.
        if Instant::now() >= deadline {
            lease.finish();
            return Err(self.timeout_message());
        }
        let connection = lease.connection();

        // From here on the venue may have the request.
        progress.write_started = true;
        connection.used = true;
        let done = write_request(&mut connection.io, &connection.request).await;
        progress.timing.send_done_ts = Some(done.map_err(|e| format!("writing the request: {e}"))?);

        connection.reply.clear();
        let head = read_head(&mut connection.io, &mut connection.reply).await?;
        progress.timing.response_ts = Some(now_timestamp_ns());
        progress.status = Some(head.status);
        let (body, complete) = read_body(&mut connection.io, &mut connection.reply, &head).await?;
        if complete && head.keep_alive {
            lease.finish();
        }
        Ok((head.status, body))
    }

    /// Open a connection, or take one that becomes free sooner.
    async fn wait_for_connection(&self, progress: &mut Progress) -> Result<Lease, String> {
        let pool = &self.inner.pool;
        let since = Instant::now();
        progress.waiting_since = Some(since);
        let place = Place::new(pool);
        let mut opening = pin!(self.inner.dialer.open());
        let result = loop {
            let mut freed = pin!(pool.freed.notified());
            freed.as_mut().enable();
            if let Some(lease) = pool.take() {
                break Ok(lease);
            }
            tokio::select! {
                biased;
                () = freed => {}
                opened = &mut opening => {
                    break opened.map(|connection| Lease {
                        connection: Some(connection),
                        place,
                    });
                }
            }
        };
        progress.waiting_since = None;
        progress.timing.connection_wait = Some(since.elapsed());
        result
    }

    /// The whole request in one buffer, so that it goes out in one write.
    fn encode(&self, request: &OrderRequest<'_>, out: &mut Vec<u8>) -> Result<(), String> {
        let path = request.path;
        if !path.starts_with('/') || !path.bytes().all(|b| b.is_ascii_graphic() && b != b'#') {
            return Err(format!("path {path:?} is not an encoded path"));
        }
        if request.method == Method::HEAD {
            // Its reply gives the length of a body that never comes.
            return Err("cannot send a HEAD request".to_owned());
        }
        out.clear();
        out.extend_from_slice(request.method.as_str().as_bytes());
        out.push(b' ');
        out.extend_from_slice(self.inner.prefix.as_bytes());
        out.extend_from_slice(path.as_bytes());
        out.extend_from_slice(b" HTTP/1.1\r\n");
        out.extend_from_slice(&self.inner.fixed_headers);
        for (name, value) in request.headers {
            write_header(out, name, value)?;
        }
        if !(request.body.is_empty() && request.method == Method::GET) {
            write!(out, "content-length: {}\r\n", request.body.len())
                .expect("writing to a Vec cannot fail");
        }
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(request.body);
        Ok(())
    }
}

/// Returns when the connection had taken every byte.
pub(crate) async fn write_request(
    io: &mut (impl AsyncWrite + Unpin),
    request: &[u8],
) -> std::io::Result<Timestamp> {
    io.write_all(request).await?;
    // TLS holds back what the socket had no room for.
    io.flush().await?;
    Ok(now_timestamp_ns())
}

/// Refuses anything that could end the header early. The error leaves out the
/// value, which may be a credential.
fn write_header(out: &mut Vec<u8>, name: &str, value: &[&str]) -> Result<(), String> {
    let is_name = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    if name.is_empty() || !name.bytes().all(is_name) {
        return Err(format!("{name:?} is not a header name"));
    }
    if OWN_HEADERS.iter().any(|own| name.eq_ignore_ascii_case(own)) {
        return Err(format!("the sender sets the {name} header itself"));
    }
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(b": ");
    for part in value {
        if part.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
            return Err(format!("the {name} header's value has a control character"));
        }
        out.extend_from_slice(part.as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    Ok(())
}

// Connections.

pub(crate) trait Io: AsyncRead + AsyncWrite + Send + Unpin {
    /// Whether anything has arrived that nobody has read: data, or the end.
    fn has_unread(&self, cx: &mut Context<'_>) -> bool;
}

impl Io for TcpStream {
    fn has_unread(&self, cx: &mut Context<'_>) -> bool {
        self.poll_read_ready(cx).is_ready()
    }
}

impl Io for TlsStream<TcpStream> {
    fn has_unread(&self, cx: &mut Context<'_>) -> bool {
        self.get_ref().0.has_unread(cx)
    }
}

pub(crate) struct Connection {
    io: Box<dyn Io>,
    /// Buffers kept from one request to the next.
    request: Vec<u8>,
    reply: Vec<u8>,
    idle_since: Instant,
    /// Whether it has carried an order.
    used: bool,
}

impl Connection {
    pub(crate) fn new(io: Box<dyn Io>) -> Self {
        Self {
            io,
            request: Vec::with_capacity(4 * 1024),
            reply: Vec::with_capacity(16 * 1024),
            idle_since: Instant::now(),
            used: false,
        }
    }

    /// Send `request` and read its reply, whatever its status.
    async fn warm_up(&mut self, request: &[u8]) -> Result<(), String> {
        write_request(&mut self.io, request)
            .await
            .map_err(|e| e.to_string())?;
        let head = read_head(&mut self.io, &mut self.reply).await?;
        let (_, complete) = read_body(&mut self.io, &mut self.reply, &head).await?;
        if complete && head.keep_alive {
            Ok(())
        } else {
            Err("the venue closed it".to_owned())
        }
    }

    /// Ready once an idle connection is no use: the venue closed it, or sent
    /// something that would be taken for the next order's reply.
    fn poll_unusable(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        let mut byte = [0];
        Pin::new(&mut self.io)
            .poll_read(cx, &mut ReadBuf::new(&mut byte))
            .map(|_| ())
    }
}

fn tls_config(roots: RootCertStore) -> Result<Arc<ClientConfig>, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("cannot set up TLS: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

pub(crate) struct Dialer {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) tls: Option<(TlsConnector, ServerName<'static>)>,
    /// The request to send on each connection opened ahead of an order.
    pub(crate) warm_up: Option<Vec<u8>>,
}

impl Dialer {
    /// Open a connection for later. It is ready only once warmed up.
    async fn open_ahead(&self) -> Result<Connection, String> {
        let mut connection = self.open().await?;
        if let Some(request) = &self.warm_up {
            match timeout(CONNECT_LIMIT, connection.warm_up(request)).await {
                Ok(result) => result.map_err(|e| format!("warming up a connection: {e}"))?,
                Err(_) => return Err(format!("warming up timed out after {CONNECT_LIMIT:?}")),
            }
        }
        Ok(connection)
    }

    async fn open(&self) -> Result<Connection, String> {
        let at = format!("connecting to {}:{}", self.host, self.port);
        let opening = async { self.open_any(self.addresses().await?).await };
        match timeout(CONNECT_LIMIT, opening).await {
            Ok(result) => result.map_err(|e| format!("{at}: {e}")),
            Err(_) => Err(format!("{at}: timed out after {CONNECT_LIMIT:?}")),
        }
    }

    async fn addresses(&self) -> Result<Vec<SocketAddr>, String> {
        let mut addresses: Vec<SocketAddr> = tokio::net::lookup_host((&*self.host, self.port))
            .await
            .map_err(|e| e.to_string())?
            .collect();
        // A host with a broken IPv6 route would otherwise time out on it first.
        addresses.sort_by_key(SocketAddr::is_ipv6);
        Ok(addresses)
    }

    /// Connect to the first address that works, through TLS and not just TCP.
    pub(crate) async fn open_any(&self, addresses: Vec<SocketAddr>) -> Result<Connection, String> {
        let mut failures = Vec::new();
        for address in addresses {
            let connecting = async { self.set_up(TcpStream::connect(address).await?).await };
            match timeout(ADDRESS_LIMIT, connecting).await {
                Ok(Ok(connection)) => return Ok(connection),
                Ok(Err(e)) => failures.push(format!("{address}: {e}")),
                Err(_) => failures.push(format!("{address} did not answer in {ADDRESS_LIMIT:?}")),
            }
        }
        if failures.is_empty() {
            return Err("the host has no address".to_owned());
        }
        Err(failures.join("; "))
    }

    async fn set_up(&self, socket: TcpStream) -> std::io::Result<Connection> {
        socket.set_nodelay(true)?;
        let options = SockRef::from(&socket);
        options.set_tcp_keepalive(
            &TcpKeepalive::new()
                .with_time(KEEPALIVE)
                .with_interval(KEEPALIVE)
                .with_retries(KEEPALIVE_RETRIES),
        )?;
        #[cfg(target_os = "linux")]
        options.set_tcp_user_timeout(Some(UNACKNOWLEDGED_LIMIT))?;
        let io: Box<dyn Io> = match &self.tls {
            Some((tls, name)) => Box::new(tls.connect(name.clone(), socket).await?),
            None => Box::new(socket),
        };
        Ok(Connection::new(io))
    }
}

#[derive(Default)]
pub(crate) struct Pool {
    state: Mutex<PoolState>,
    /// Wakes the background task.
    changed: Notify,
    /// Wakes one request waiting for a connection.
    freed: Notify,
}

#[derive(Default)]
struct PoolState {
    /// Longest idle first.
    idle: Vec<Connection>,
    /// Requests that have a connection, or are opening their own.
    in_use: usize,
}

impl Pool {
    fn state(&self) -> MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The connection used most recently that is still open.
    pub(crate) fn take(self: &Arc<Self>) -> Option<Lease> {
        let mut state = self.state();
        let mut cx = Context::from_waker(Waker::noop());
        let connection = loop {
            let mut connection = state.idle.pop()?;
            // Reading through TLS costs microseconds, so ask the socket first.
            if !connection.io.has_unread(&mut cx) || connection.poll_unusable(&mut cx).is_pending()
            {
                break connection;
            }
            self.changed.notify_one();
        };
        if state.idle.is_empty() {
            // Open a spare.
            self.changed.notify_one();
        }
        drop(state);
        Some(Lease {
            connection: Some(connection),
            place: Place::new(self),
        })
    }

    pub(crate) fn add(&self, mut connection: Connection) {
        connection.idle_since = Instant::now();
        self.state().idle.push(connection);
        self.freed.notify_one();
        self.changed.notify_one();
    }

    /// Drop idle connections past `idle_limit` once enough others are open.
    /// Returns how many to open, and when the next one passes the limit.
    fn tidy(
        &self,
        target: usize,
        idle_limit: Duration,
        opening: usize,
    ) -> (usize, Option<Instant>) {
        let mut state = self.state();
        let now = Instant::now();
        let expired = state
            .idle
            .partition_point(|connection| connection.idle_since + idle_limit <= now);
        let next = state.idle.get(expired).map(|c| c.idle_since + idle_limit);
        let fresh = state.idle.len() - expired;
        let open = fresh + state.in_use;
        if fresh > 0 && open >= target {
            state.idle.drain(..expired);
        }
        let mut missing = target.saturating_sub(open + opening);
        if fresh + opening + missing == 0 {
            missing = 1;
        }
        (missing, next)
    }

    /// Remove idle connections as they become unusable. Returns how long each
    /// had been idle, and whether it had carried an order.
    async fn closed(&self) -> Vec<(Duration, bool)> {
        poll_fn(|cx| {
            let mut closed = Vec::new();
            self.state().idle.retain_mut(|connection| {
                let open = connection.poll_unusable(cx).is_pending();
                if !open {
                    closed.push((connection.idle_since.elapsed(), connection.used));
                }
                open
            });
            if closed.is_empty() {
                Poll::Pending
            } else {
                Poll::Ready(closed)
            }
        })
        .await
    }
}

/// One request's place in [`PoolState::in_use`].
struct Place {
    pool: Arc<Pool>,
}

impl Place {
    fn new(pool: &Arc<Pool>) -> Self {
        pool.state().in_use += 1;
        Self { pool: pool.clone() }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.pool.state().in_use -= 1;
        self.pool.changed.notify_one();
    }
}

/// A connection carrying one request. Dropping it closes the connection, whose
/// state is unknown until a whole reply has been read.
pub(crate) struct Lease {
    connection: Option<Connection>,
    place: Place,
}

impl Lease {
    fn connection(&mut self) -> &mut Connection {
        self.connection.as_mut().expect("held until finished")
    }

    /// Make the connection available to the next request.
    fn finish(mut self) {
        let mut cx = Context::from_waker(Waker::noop());
        if let Some(mut connection) = self.connection.take()
            // TLS may hold more than the reply, which the socket cannot tell.
            && connection.poll_unusable(&mut cx).is_pending()
        {
            self.place.pool.add(connection);
        }
    }
}

/// Keep `target` connections open, and one of them free.
async fn maintain(
    venue: &'static str,
    pool: Arc<Pool>,
    dialer: Arc<Dialer>,
    target: usize,
    idle_limit: Duration,
) {
    let mut opening: JoinSet<Result<Connection, String>> = JoinSet::new();
    let mut retry_at: Option<Instant> = None;
    let mut failing = false;
    loop {
        let (missing, next_expiry) = pool.tidy(target, idle_limit, opening.len());
        let retry_later = retry_at.filter(|at| missing > 0 && *at > Instant::now());
        if retry_later.is_none() {
            for _ in 0..missing {
                let dialer = dialer.clone();
                opening.spawn(async move { dialer.open_ahead().await });
            }
        }
        let wake_at = [next_expiry, retry_later].into_iter().flatten().min();
        tokio::select! {
            closed = pool.closed() => {
                for (idle, used) in closed {
                    // A venue that is overloaded or down may accept connections
                    // only to close them.
                    if !used && idle < RETRY_DELAY {
                        retry_at = Some(Instant::now() + RETRY_DELAY);
                    }
                    eprintln!("{venue}: the venue closed an order connection idle for {idle:.1?}");
                }
            }
            () = pool.changed.notified() => {}
            Some(opened) = opening.join_next() => {
                match opened.unwrap_or_else(|e| Err(e.to_string())) {
                    Ok(connection) => {
                        failing = false;
                        pool.add(connection);
                    }
                    Err(error) => {
                        if !failing {
                            eprintln!("{venue}: cannot open an order connection, retrying: {error}");
                        }
                        failing = true;
                        retry_at = Some(Instant::now() + RETRY_DELAY);
                    }
                }
            }
            () = sleep_until(wake_at.unwrap_or_else(Instant::now)), if wake_at.is_some() => {}
        }
    }
}

// Replies.

struct Head {
    status: u16,
    /// Where the body starts.
    length: usize,
    framing: Framing,
    keep_alive: bool,
}

#[derive(Debug, PartialEq)]
enum Framing {
    Length(usize),
    Chunked,
    UntilClose,
}

/// Read more of the reply. Fails at its end, or once `buffer` holds `limit`.
async fn read_more(io: &mut Box<dyn Io>, buffer: &mut Vec<u8>, limit: usize) -> Result<(), String> {
    if buffer.len() >= limit {
        return Err(format!("the reply is longer than {limit} bytes"));
    }
    match io.read_buf(buffer).await {
        Ok(0) => Err("the venue closed the connection before its full reply".to_owned()),
        Ok(_) => Ok(()),
        Err(e) => Err(format!("reading the reply: {e}")),
    }
}

/// Read up to the end of the final reply's headers.
async fn read_head(io: &mut Box<dyn Io>, buffer: &mut Vec<u8>) -> Result<Head, String> {
    loop {
        match parse_head(buffer)? {
            None => read_more(io, buffer, MAX_HEAD_BYTES).await?,
            // One read can bring in more than the limit.
            Some(head) if head.length > MAX_HEAD_BYTES => {
                return Err(format!("the reply is longer than {MAX_HEAD_BYTES} bytes"));
            }
            Some(head) if head.status == 101 => {
                return Err("the venue switched protocols".to_owned());
            }
            // An interim reply, such as 100 Continue. The real one follows.
            Some(head) if head.status < 200 => drop(buffer.drain(..head.length)),
            Some(head) => return Ok(head),
        }
    }
}

fn parse_head(bytes: &[u8]) -> Result<Option<Head>, String> {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut reply = httparse::Response::new(&mut headers);
    let length = match reply.parse(bytes) {
        Ok(httparse::Status::Complete(length)) => length,
        Ok(httparse::Status::Partial) => return Ok(None),
        Err(e) => return Err(format!("malformed reply: {e}")),
    };
    let status = reply.code.ok_or("malformed reply: no status")?;
    let mut keep_alive = reply.version == Some(1);
    let mut content_length = None;
    let mut chunked = false;
    for header in reply.headers.iter() {
        let name = header.name;
        let value = || {
            std::str::from_utf8(header.value)
                .map(str::trim)
                .map_err(|_| format!("malformed reply: {name} is not text"))
        };
        if name.eq_ignore_ascii_case("content-length") {
            let value = value()?;
            // `parse` alone would accept a leading `+`.
            let length = value
                .parse::<usize>()
                .ok()
                .filter(|_| value.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(|| format!("malformed reply: content-length {value:?}"))?;
            if content_length.is_some_and(|other| other != length) {
                return Err("malformed reply: two different content-lengths".to_owned());
            }
            content_length = Some(length);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            let value = value()?;
            if chunked || !value.eq_ignore_ascii_case("chunked") {
                return Err(format!("cannot read transfer-encoding {value:?}"));
            }
            chunked = true;
        } else if name.eq_ignore_ascii_case("content-encoding") {
            let value = value()?;
            if !value.eq_ignore_ascii_case("identity") {
                return Err(format!("cannot read content-encoding {value:?}"));
            }
        } else if name.eq_ignore_ascii_case("connection") {
            let mut options = value()?.split(',').map(str::trim);
            if options.any(|option| option.eq_ignore_ascii_case("close")) {
                keep_alive = false;
            }
        }
    }
    let framing = if status < 200 || status == 204 || status == 304 {
        Framing::Length(0)
    } else if chunked {
        // Sending both is an error that could hide a second reply.
        keep_alive &= content_length.is_none();
        Framing::Chunked
    } else {
        content_length.map_or(Framing::UntilClose, Framing::Length)
    };
    if matches!(framing, Framing::Length(length) if length > MAX_BODY_BYTES) {
        return Err(format!("the reply is longer than {MAX_BODY_BYTES} bytes"));
    }
    Ok(Some(Head {
        status,
        length,
        framing,
        keep_alive,
    }))
}

/// Read the body, and say whether the connection is ready for another request:
/// it is not if anything follows the reply, or if closing it ended the body.
async fn read_body(
    io: &mut Box<dyn Io>,
    buffer: &mut Vec<u8>,
    head: &Head,
) -> Result<(Vec<u8>, bool), String> {
    let start = head.length;
    match head.framing {
        Framing::Length(length) => {
            let end = start + length;
            while buffer.len() < end {
                read_more(io, buffer, end).await?;
            }
            Ok((buffer[start..end].to_vec(), buffer.len() == end))
        }
        Framing::UntilClose => loop {
            if buffer.len() - start > MAX_BODY_BYTES {
                return Err(format!("the reply is longer than {MAX_BODY_BYTES} bytes"));
            }
            match io.read_buf(buffer).await {
                Ok(0) => return Ok((buffer[start..].to_vec(), false)),
                Ok(_) => {}
                Err(e) => return Err(format!("reading the reply: {e}")),
            }
        },
        Framing::Chunked => {
            // Chunk sizes take space too, so allow for more than the body.
            let limit = start + 2 * MAX_BODY_BYTES;
            let mut body = Vec::new();
            let mut at = start;
            loop {
                let (line, size) = loop {
                    match httparse::parse_chunk_size(&buffer[at..]) {
                        Ok(httparse::Status::Complete(chunk)) => break chunk,
                        Ok(httparse::Status::Partial) => read_more(io, buffer, limit).await?,
                        Err(_) => return Err("malformed reply: chunk size".to_owned()),
                    }
                };
                at += line;
                if size == 0 {
                    break;
                }
                let size = usize::try_from(size)
                    .ok()
                    .filter(|size| *size <= MAX_BODY_BYTES - body.len())
                    .ok_or_else(|| format!("the reply is longer than {MAX_BODY_BYTES} bytes"))?;
                let end = at + size;
                while buffer.len() < end + 2 {
                    read_more(io, buffer, limit).await?;
                }
                if &buffer[end..end + 2] != b"\r\n" {
                    return Err("malformed reply: chunk end".to_owned());
                }
                body.extend_from_slice(&buffer[at..end]);
                at = end + 2;
            }
            loop {
                match trailers_length(&buffer[at..])? {
                    Some(length) => return Ok((body, buffer.len() == at + length)),
                    None => read_more(io, buffer, limit).await?,
                }
            }
        }
    }
}

/// How much of `bytes` the headers after the last chunk take, once all there.
fn trailers_length(bytes: &[u8]) -> Result<Option<usize>, String> {
    let mut trailers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    match httparse::parse_headers(bytes, &mut trailers) {
        Ok(httparse::Status::Complete((length, _))) => Ok(Some(length)),
        Ok(httparse::Status::Partial) => Ok(None),
        Err(e) => Err(format!("malformed reply: {e}")),
    }
}
