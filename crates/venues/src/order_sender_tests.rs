//! `order_sender` against a local TLS server that misbehaves in every way a
//! venue might. Each failure must say correctly whether the order may have been
//! sent, and the server must see no order twice.

use crate::order_sender::{
    Connection, Dialer, Io as SenderIo, OrderReply, OrderRequest, OrderSender, OrderSenderConfig,
    Pool, SendFailure, Sent, write_request,
};
use crate::worker::now_timestamp_ns;
use reqwest::Method;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Context;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::sleep;
use tokio_rustls::{TlsAcceptor, TlsConnector};

const OK: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";
/// Long enough that only a hang reaches it.
const PATIENT: Duration = Duration::from_secs(20);
const SHORT: Duration = Duration::from_millis(200);
/// Lets everything already under way on this machine finish.
const SETTLE: Duration = Duration::from_millis(100);
/// More than the sockets between client and server can hold.
const HUGE: usize = 32 * 1024 * 1024;

trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

#[derive(Default)]
struct Seen {
    /// Every request received in full.
    requests: Mutex<Vec<String>>,
    connections: AtomicUsize,
    open: AtomicUsize,
}

/// The server's end of one connection.
struct Peer {
    io: Box<dyn Io>,
    /// Which connection this is, from 0.
    index: usize,
    seen: Arc<Seen>,
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.seen.open.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Peer {
    /// The next whole request, or `None` once the client has closed.
    async fn request(&mut self) -> Option<String> {
        let mut bytes = Vec::new();
        loop {
            if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8(bytes[..end].to_vec()).unwrap();
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .map_or(0, |length| length.parse::<usize>().unwrap());
                if bytes.len() >= end + 4 + length {
                    let request = String::from_utf8(bytes).unwrap();
                    self.seen.requests.lock().unwrap().push(request.clone());
                    return Some(request);
                }
            }
            match self.io.read_buf(&mut bytes).await {
                Ok(1..) => {}
                Ok(0) | Err(_) => return None,
            }
        }
    }

    async fn reply(&mut self, bytes: &[u8]) {
        // The client may have given up already.
        let _ = self.io.write_all(bytes).await;
        let _ = self.io.flush().await;
    }

    async fn answer_all(mut self) {
        while self.request().await.is_some() {
            self.reply(OK).await;
        }
    }
}

/// The server's TLS settings, and the authority a client should trust.
fn tls_configs(issued: &rcgen::CertifiedKey<rcgen::KeyPair>) -> (Arc<ServerConfig>, RootCertStore) {
    let mut roots = RootCertStore::empty();
    roots.add(issued.cert.der().clone()).unwrap();
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(issued.signing_key.serialize_der()));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![issued.cert.der().clone()], key)
        .unwrap();
    // Refuses a client that offers other protocols only.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    (Arc::new(config), roots)
}

fn client_tls(roots: RootCertStore) -> TlsConnector {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

struct Venue {
    url: String,
    roots: RootCertStore,
    seen: Arc<Seen>,
    server: JoinHandle<()>,
}

impl Drop for Venue {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Venue {
    /// Run `handle` on every TLS connection. From connection `stall_from` on,
    /// never answer the TLS handshake.
    async fn start<F>(stall_from: usize, handle: impl Fn(Peer) -> F + Send + 'static) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let issued = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let (config, roots) = tls_configs(&issued);
        let tls = TlsAcceptor::from(config);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "https://localhost:{}",
            listener.local_addr().unwrap().port()
        );
        let seen = Arc::new(Seen::default());
        let server = tokio::spawn({
            let seen = seen.clone();
            async move {
                let mut connections = JoinSet::new();
                let mut stalled: Vec<TcpStream> = Vec::new();
                loop {
                    let (socket, _) = listener.accept().await.unwrap();
                    let index = seen.connections.fetch_add(1, Ordering::SeqCst);
                    if index >= stall_from {
                        stalled.push(socket);
                        continue;
                    }
                    let Ok(io) = tls.accept(socket).await else {
                        continue;
                    };
                    seen.open.fetch_add(1, Ordering::SeqCst);
                    connections.spawn(handle(Peer {
                        io: Box::new(io),
                        index,
                        seen: seen.clone(),
                    }));
                }
            }
        });
        Self {
            url,
            roots,
            seen,
            server,
        }
    }

    async fn new<F>(handle: impl Fn(Peer) -> F + Send + 'static) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        Self::start(usize::MAX, handle).await
    }

    /// Give every request this reply, in pieces of `piece` bytes, and then close
    /// the connection if `close`.
    async fn replying(reply: Vec<u8>, piece: usize, close: bool) -> Self {
        Self::new(move |mut peer| {
            let reply = reply.clone();
            async move {
                while peer.request().await.is_some() {
                    for piece in reply.chunks(piece) {
                        peer.reply(piece).await;
                        tokio::task::yield_now().await;
                    }
                    if close {
                        let _ = peer.io.shutdown().await;
                        return;
                    }
                }
            }
        })
        .await
    }

    fn config(&self, connections: usize, timeout: Duration) -> OrderSenderConfig {
        OrderSenderConfig {
            venue: "Test",
            base_url: self.url.clone(),
            headers: vec![("content-type", "application/json".to_owned())],
            timeout,
            connections,
            idle_limit: PATIENT,
            warm_up_path: None,
        }
    }

    async fn sender(&self, connections: usize, timeout: Duration) -> OrderSender {
        self.connect(self.config(connections, timeout))
            .await
            .unwrap()
    }

    async fn connect(&self, config: OrderSenderConfig) -> Result<OrderSender, String> {
        OrderSender::connect_trusting(config, self.roots.clone()).await
    }

    fn received(&self) -> usize {
        self.seen.requests.lock().unwrap().len()
    }

    fn connections(&self) -> usize {
        self.seen.connections.load(Ordering::SeqCst)
    }
}

async fn post(sender: &OrderSender, path: &str, body: &[u8]) -> Result<OrderReply, SendFailure> {
    sender
        .send(&OrderRequest {
            method: Method::POST,
            path,
            headers: &[("authorization", &["Bearer ", "secret"])],
            body,
        })
        .await
}

/// Check a failure that may have reached the venue: that no second copy goes
/// out, and whether the write had finished.
async fn assert_maybe_sent(venue: &Venue, failure: SendFailure, written: bool, received: usize) {
    sleep(SETTLE).await;
    assert_eq!(failure.sent, Sent::Maybe, "{}", failure.message);
    assert_eq!(
        failure.timing.send_done_ts.is_some(),
        written,
        "{}",
        failure.message
    );
    assert_eq!(venue.received(), received, "{}", failure.message);
}

// Requests.

#[tokio::test]
async fn writes_the_request_a_venue_expects_and_reuses_the_connection() {
    let venue = Venue::new(Peer::answer_all).await;
    let mut config = venue.config(1, PATIENT);
    config.base_url += "/api/";
    let sender = venue.connect(config).await.unwrap();
    let before = now_timestamp_ns();
    let reply = post(&sender, "/orders?a=b", b"{}").await.unwrap();
    let after = now_timestamp_ns();
    assert_eq!((reply.status, &*reply.body), (200, &b"ok"[..]));
    let timing = reply.timing;
    let (done, response) = (timing.send_done_ts.unwrap(), timing.response_ts.unwrap());
    assert!(before <= done && done <= response && response <= after);
    assert_eq!(timing.connection_wait, None);

    sender
        .send(&OrderRequest {
            method: Method::GET,
            path: "/",
            headers: &[],
            body: b"",
        })
        .await
        .unwrap();
    let host = venue.url.strip_prefix("https://").unwrap();
    assert_eq!(
        *venue.seen.requests.lock().unwrap(),
        [
            format!(
                "POST /api/orders?a=b HTTP/1.1\r\nhost: {host}\r\naccept: */*\r\n\
                 content-type: application/json\r\nauthorization: Bearer secret\r\n\
                 content-length: 2\r\n\r\n{{}}"
            ),
            format!(
                "GET /api/ HTTP/1.1\r\nhost: {host}\r\naccept: */*\r\n\
                 content-type: application/json\r\n\r\n"
            ),
        ]
    );
    // The one it started with, and a spare for while that was busy.
    assert!(venue.connections() <= 2, "{}", venue.connections());
}

#[tokio::test]
async fn refuses_a_request_that_could_be_read_as_two() {
    let venue = Venue::new(Peer::answer_all).await;
    let sender = venue.sender(1, PATIENT).await;
    let headers = [
        ("x-key", &["ok", "a\r\nx-other: b"][..]),
        ("x-key", &["ok", "a\nb"][..]),
        ("x-key", &["ok", "a\rb"][..]),
        ("x-key", &["ok", "a\0b"][..]),
        ("x key", &["ok", "a"][..]),
        ("x-key:", &["ok", "a"][..]),
        ("", &["ok", "a"][..]),
        ("Content-Length", &["ok", "1"][..]),
        ("transfer-encoding", &["ok", "chunked"][..]),
        ("host", &["ok", "elsewhere"][..]),
    ];
    let refused = headers
        .iter()
        .map(|header| ("/", std::slice::from_ref(header)))
        .chain(["", "orders", "/a b", "/a\r\nb", "/a#b", "/\u{e9}"].map(|path| (path, &[][..])));
    for (path, headers) in refused {
        let failure = sender
            .send(&OrderRequest {
                method: Method::POST,
                path,
                headers,
                body: b"{}",
            })
            .await
            .unwrap_err();
        assert_eq!(failure.sent, Sent::No, "{path:?} {headers:?}");
        assert_eq!(failure.timing.send_done_ts, None);
        // The value may be a credential.
        assert!(!failure.message.contains("x-other"), "{}", failure.message);
    }
    let head = OrderRequest {
        method: Method::HEAD,
        path: "/",
        headers: &[],
        body: b"",
    };
    assert_eq!(sender.send(&head).await.unwrap_err().sent, Sent::No);
    // The connection is still good.
    post(&sender, "/", b"").await.unwrap();
    assert_eq!(venue.received(), 1);

    let mut config = venue.config(1, PATIENT);
    config.headers = vec![("x-key", "a\r\nb".to_owned())];
    assert!(venue.connect(config).await.is_err());
}

// Replies.

#[tokio::test]
async fn reads_every_kind_of_reply() {
    let long = "x".repeat(100_000);
    let cases: Vec<(&str, String, bool, u16, &str)> = vec![
        ("length", format!("HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n\r\n{long}"), false, 200, &long),
        ("no reason phrase", "HTTP/1.1 200\r\ncontent-length: 2\r\n\r\nok".into(), false, 200, "ok"),
        ("zero length", "HTTP/1.1 400 Bad\r\ncontent-length: 0\r\n\r\n".into(), false, 400, ""),
        ("no content", "HTTP/1.1 204 No Content\r\n\r\n".into(), false, 204, ""),
        (
            "chunked",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: Chunked\r\n\r\n2;a=b\r\nok\r\nA\r\n0123456789\r\n0\r\nx-trailer: 1\r\n\r\n".into(),
            false,
            200,
            "ok0123456789",
        ),
        ("empty chunked", "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n0\r\n\r\n".into(), false, 200, ""),
        (
            "interim replies first",
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nlink: a\r\n\r\nHTTP/1.1 201 Created\r\ncontent-length: 2\r\n\r\nok".into(),
            false,
            201,
            "ok",
        ),
        ("a redirect, not followed", "HTTP/1.1 307 Moved\r\nlocation: /b\r\ncontent-length: 0\r\n\r\n".into(), false, 307, ""),
        ("server error", "HTTP/1.1 503 Busy\r\ncontent-length: 4\r\n\r\nbusy".into(), false, 503, "busy"),
        ("connection: close", "HTTP/1.1 200 OK\r\nConnection: Foo, Close\r\ncontent-length: 2\r\n\r\nok".into(), true, 200, "ok"),
        ("until close", "HTTP/1.1 200 OK\r\n\r\nok".into(), true, 200, "ok"),
        ("HTTP/1.0", "HTTP/1.0 200 OK\r\ncontent-length: 2\r\n\r\nok".into(), true, 200, "ok"),
    ];
    for (name, reply, close, status, body) in cases {
        for piece in [usize::MAX, 7, 1] {
            if piece == 1 && reply.len() > 1000 {
                continue;
            }
            let venue = Venue::replying(reply.clone().into_bytes(), piece, close).await;
            let sender = venue.sender(1, PATIENT).await;
            // Twice, so that nothing left from the first can spoil the second.
            for sent in 1..=2 {
                let got = post(&sender, "/", b"{}").await;
                let got = got.unwrap_or_else(|e| panic!("{name}, {piece}: {}", e.message));
                assert_eq!(got.status, status, "{name}, {piece}");
                assert!(got.body == body.as_bytes(), "{name}, {piece}");
                assert_eq!(venue.received(), sent, "{name}, {piece}");
            }
        }
    }
}

#[tokio::test]
async fn a_reply_it_cannot_read_may_have_been_an_order() {
    let head = "HTTP/1.1 200 OK\r\n";
    let cases = [
        ("not HTTP", "hello\r\n\r\n".to_owned(), None),
        ("bad status", "HTTP/1.1 2x0 OK\r\n\r\n".into(), None),
        ("bad header", format!("{head}a b\r\n\r\n"), None),
        (
            "bad length",
            format!("{head}content-length: +2\r\n\r\nok"),
            None,
        ),
        (
            "two lengths",
            format!("{head}content-length: 2\r\ncontent-length: 3\r\n\r\nokk"),
            None,
        ),
        (
            "huge length",
            format!("{head}content-length: 99999999999\r\n\r\n"),
            None,
        ),
        (
            "overflowing length",
            format!("{head}content-length: 99999999999999999999999\r\n\r\n"),
            None,
        ),
        (
            "endless headers",
            format!("{head}a: {}", "x".repeat(100_000)),
            None,
        ),
        (
            "compressed",
            format!("{head}content-encoding: gzip\r\ncontent-length: 2\r\n\r\nok"),
            None,
        ),
        (
            "unknown framing",
            format!("{head}transfer-encoding: gzip, chunked\r\n\r\n"),
            None,
        ),
        (
            "other protocol",
            "HTTP/1.1 101 Switching\r\n\r\n".into(),
            None,
        ),
        (
            "bad chunk size",
            format!("{head}transfer-encoding: chunked\r\n\r\nzz\r\n"),
            Some(200),
        ),
        (
            "bad chunk end",
            format!("{head}transfer-encoding: chunked\r\n\r\n2\r\nokno"),
            Some(200),
        ),
        (
            "huge chunk",
            format!("{head}transfer-encoding: chunked\r\n\r\nffffffffffffffff\r\n"),
            Some(200),
        ),
        (
            "closed in headers",
            "HTTP/1.1 200 OK\r\ncontent-le".into(),
            None,
        ),
        (
            "closed in body",
            format!("{head}content-length: 10\r\n\r\nok"),
            Some(200),
        ),
        (
            "closed in chunk",
            format!("{head}transfer-encoding: chunked\r\n\r\n9\r\nok"),
            Some(200),
        ),
        (
            "closed before last chunk",
            format!("{head}transfer-encoding: chunked\r\n\r\n2\r\nok\r\n"),
            Some(200),
        ),
    ];
    for (name, reply, status) in cases {
        let venue = Venue::replying(reply.into_bytes(), usize::MAX, true).await;
        let sender = venue.sender(1, PATIENT).await;
        let failure = post(&sender, "/", b"{}").await.expect_err(name);
        assert_eq!(failure.status, status, "{name}: {}", failure.message);
        assert_eq!(
            failure.timing.response_ts.is_some(),
            status.is_some(),
            "{name}"
        );
        assert_eq!(failure.sent, Sent::Maybe, "{name}");
        assert!(failure.timing.send_done_ts.is_some(), "{name}");
        assert_eq!(venue.received(), 1, "{name}");
    }
}

#[tokio::test]
async fn bytes_after_a_reply_are_never_the_next_orders_reply() {
    // Part of a second reply nobody asked for, with the first one or a moment
    // later. The rest comes ahead of the next order's own reply.
    for gap in [Duration::ZERO, Duration::from_millis(30)] {
        let venue = Venue::new(move |mut peer| async move {
            let mut stray_end = &b""[..];
            while peer.request().await.is_some() {
                let stray = b"HTTP/1.1 418 St";
                if gap.is_zero() {
                    peer.reply(&[stray_end, OK, stray].concat()).await;
                } else {
                    peer.reply(&[stray_end, OK].concat()).await;
                    sleep(gap).await;
                    peer.reply(stray).await;
                }
                stray_end = b"ray\r\ncontent-length: 0\r\n\r\n";
            }
        })
        .await;
        let sender = venue.sender(1, PATIENT).await;
        for _ in 0..3 {
            assert_eq!(post(&sender, "/", b"{}").await.unwrap().status, 200);
            sleep(SETTLE).await;
        }
    }
}

#[tokio::test]
async fn headers_have_a_limit_even_if_one_read_brings_them_all() {
    // The first reply grows the buffer that the second is read into.
    let venue = Venue::new(|mut peer| async move {
        peer.request().await;
        let large = "x".repeat(4 * 1024 * 1024);
        let reply = format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{large}",
            large.len()
        );
        peer.reply(reply.as_bytes()).await;
        peer.request().await;
        let reply = format!(
            "HTTP/1.1 200 OK\r\na: {}\r\ncontent-length: 0\r\n\r\n",
            "x".repeat(66_000)
        );
        peer.reply(reply.as_bytes()).await;
        peer.request().await;
    })
    .await;
    let sender = venue.sender(1, PATIENT).await;
    post(&sender, "/", b"{}").await.unwrap();
    let failure = post(&sender, "/", b"{}").await.unwrap_err();
    assert!(
        failure.message.contains("longer than"),
        "{}",
        failure.message
    );
    assert_eq!(failure.sent, Sent::Maybe);
}

#[tokio::test]
async fn rejects_a_zero_idle_limit_before_connecting() {
    let venue = Venue::new(Peer::answer_all).await;
    let mut config = venue.config(1, PATIENT);
    config.idle_limit = Duration::ZERO;
    assert!(
        venue
            .connect(config)
            .await
            .is_err_and(|e| e.contains("idle_limit"))
    );
    assert_eq!(venue.connections(), 0);
}

// Failures, in the order a send goes.

#[tokio::test]
async fn an_order_that_resumes_after_its_deadline_stays_unsent() {
    // Only the first connection completes its handshake.
    let venue = Venue::start(1, Peer::answer_all).await;
    let mut config = venue.config(1, PATIENT);
    config.idle_limit = PATIENT * 2;
    let sender = venue.connect(config).await.unwrap();
    let mut first = std::pin::pin!(post(&sender, "/first", b"{}"));
    assert!(futures_util::poll!(&mut first).is_pending());
    let mut waiting = std::pin::pin!(post(&sender, "/waiting", b"{}"));
    assert!(futures_util::poll!(&mut waiting).is_pending());

    // Both the connection and the timer are ready on the next poll.
    first.await.unwrap();
    tokio::time::pause();
    tokio::time::advance(PATIENT + SETTLE).await;
    let failure = waiting.await.unwrap_err();
    assert_eq!(failure.sent, Sent::No);
    assert!(failure.message.contains("timed out"));
    assert_eq!(failure.timing.send_done_ts, None);
    assert!(failure.timing.connection_wait.unwrap() >= PATIENT);
    assert_eq!(venue.received(), 1);

    tokio::time::resume();
    let next = post(&sender, "/next", b"{}").await.unwrap();
    assert_eq!(next.timing.connection_wait, None);
    assert_eq!(venue.received(), 2);
}

#[tokio::test]
async fn an_order_with_no_connection_to_go_on_was_not_sent() {
    // The only connection closes, and new ones never get past TLS.
    let venue = Venue::start(1, |peer| async move { drop(peer) }).await;
    let sender = venue.sender(1, SHORT).await;
    sleep(SETTLE).await;
    let failure = post(&sender, "/", b"{}").await.unwrap_err();
    assert_eq!(failure.sent, Sent::No, "{}", failure.message);
    assert!(failure.message.contains("timed out"), "{}", failure.message);
    assert_eq!(failure.timing.send_done_ts, None);
    assert!(failure.timing.connection_wait.unwrap() >= SHORT);

    // The venue refuses connections. This fails at once.
    let venue = Venue::new(Peer::answer_all).await;
    let sender = venue.sender(1, PATIENT).await;
    venue.server.abort();
    sleep(SETTLE).await;
    let failure = post(&sender, "/", b"{}").await.unwrap_err();
    assert_eq!(failure.sent, Sent::No, "{}", failure.message);
    assert_eq!(failure.timing.send_done_ts, None);
    assert!(failure.timing.connection_wait.is_some());
}

#[tokio::test]
async fn an_order_cut_off_while_being_written_may_have_been_sent() {
    // The venue reads some of it, then closes.
    let venue = Venue::new(|mut peer| async move {
        let _ = peer.io.read(&mut [0; 1024]).await;
    })
    .await;
    let sender = venue.sender(1, PATIENT).await;
    let failure = post(&sender, "/", &vec![b'x'; HUGE]).await.unwrap_err();
    assert_maybe_sent(&venue, failure, false, 0).await;

    // The venue stops reading, and the order times out.
    let venue = Venue::new(|peer| async move {
        sleep(PATIENT).await;
        drop(peer);
    })
    .await;
    let sender = venue.sender(1, SHORT).await;
    let failure = post(&sender, "/", &vec![b'x'; HUGE]).await.unwrap_err();
    assert!(failure.message.contains("timed out"), "{}", failure.message);
    assert_maybe_sent(&venue, failure, false, 0).await;
}

#[tokio::test]
async fn a_large_order_written_in_parts_arrives_whole() {
    let venue = Venue::new(Peer::answer_all).await;
    let sender = venue.sender(1, PATIENT).await;
    let body = vec![b'x'; HUGE / 8];
    let reply = post(&sender, "/", &body).await.unwrap();
    assert!(reply.timing.send_done_ts.is_some());
    let requests = venue.seen.requests.lock().unwrap();
    assert!(requests[0].as_bytes().ends_with(&body));
}

#[tokio::test]
async fn an_order_with_no_reply_may_have_been_sent() {
    // The venue takes the order, then closes.
    let venue = Venue::new(|mut peer| async move {
        peer.request().await;
    })
    .await;
    let sender = venue.sender(1, PATIENT).await;
    let failure = post(&sender, "/", b"{}").await.unwrap_err();
    assert_eq!(failure.timing.response_ts, None);
    assert_maybe_sent(&venue, failure, true, 1).await;

    // The venue never answers, or stops partway through its answer.
    for partial in [&b""[..], b"HTTP/1.1 200 OK\r\ncontent-length: 9\r\n\r\nok"] {
        let venue = Venue::new(move |mut peer| async move {
            peer.request().await;
            peer.reply(partial).await;
            sleep(PATIENT).await;
        })
        .await;
        let sender = venue.sender(1, SHORT).await;
        let failure = post(&sender, "/", b"{}").await.unwrap_err();
        assert!(failure.message.contains("timed out"), "{}", failure.message);
        assert_eq!(failure.status, (!partial.is_empty()).then_some(200));
        assert_maybe_sent(&venue, failure, true, 1).await;
    }
}

// Times.

#[tokio::test]
async fn send_done_ts_is_the_write_and_not_the_reply() {
    let delay = Duration::from_millis(300);
    let venue = Venue::new(move |mut peer| async move {
        while peer.request().await.is_some() {
            sleep(delay).await;
            peer.reply(OK).await;
        }
    })
    .await;
    let sender = venue.sender(1, PATIENT).await;
    let start = now_timestamp_ns();
    let timing = post(&sender, "/", b"{}").await.unwrap().timing;
    let done = timing.send_done_ts.unwrap();
    assert!(Duration::from_nanos(done - start) < delay / 2);
    assert!(Duration::from_nanos(timing.response_ts.unwrap() - done) > delay / 2);
}

#[tokio::test]
async fn the_write_is_not_done_while_tls_holds_some_of_it() {
    let issued = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let (server, roots) = tls_configs(&issued);
    // A connection with less room than the request, which TLS has room for.
    let (near, far) = tokio::io::duplex(4096);
    let (near, far) = tokio::join!(
        client_tls(roots).connect("localhost".try_into().unwrap(), near),
        TlsAcceptor::from(server).accept(far),
    );
    let (mut near, mut far) = (near.unwrap(), far.unwrap());
    let request = [b'x'; 20_000];
    let (done, started_reading) = tokio::join!(write_request(&mut near, &request), async {
        sleep(SETTLE).await;
        let started_reading = now_timestamp_ns();
        let mut received = [0; 20_000];
        let all = tokio::time::timeout(Duration::from_secs(2), far.read_exact(&mut received));
        all.await.expect("some of it was never sent").unwrap();
        started_reading
    });
    assert!(done.unwrap() > started_reading);
}

// Connections.

impl SenderIo for tokio::io::DuplexStream {
    fn has_unread(&self, _: &mut Context<'_>) -> bool {
        true
    }
}

#[tokio::test]
async fn an_order_skips_a_connection_the_venue_has_closed_or_written_to() {
    // With no background task to remove them first.
    let pool = Arc::new(Pool::default());
    let (open, _open_end) = tokio::io::duplex(64);
    let (written_to, mut written_to_end) = tokio::io::duplex(64);
    let (closed, closed_end) = tokio::io::duplex(64);
    written_to_end.write_all(b"HTTP/1.1 408").await.unwrap();
    drop(closed_end);
    for io in [open, written_to, closed] {
        pool.add(Connection::new(Box::new(io)));
    }
    let lease = pool.take().expect("the open one");
    assert!(pool.take().is_none());
    drop(lease);
}

/// Every order moves the future, whose caches have gone cold.
#[tokio::test]
async fn a_send_takes_little_memory() {
    let venue = Venue::new(Peer::answer_all).await;
    let sender = venue.sender(1, PATIENT).await;
    let send = post(&sender, "/", b"{}");
    let size = std::mem::size_of_val(&send);
    assert!(size < 1536, "{size} bytes");
    send.await.unwrap();
}

#[tokio::test]
async fn a_stuck_submit_does_not_delay_a_cancel() {
    for connections in [1, 2] {
        let venue = Venue::new(|mut peer| async move {
            while let Some(request) = peer.request().await {
                if request.starts_with("POST /submit") {
                    sleep(PATIENT).await;
                }
                peer.reply(OK).await;
            }
        })
        .await;
        let sender = venue.sender(connections, PATIENT).await;
        let submit = tokio::spawn({
            let sender = sender.clone();
            async move { post(&sender, "/submit", b"{}").await }
        });
        while venue.received() == 0 {
            sleep(Duration::from_millis(1)).await;
        }
        let cancel = tokio::time::timeout(Duration::from_secs(2), post(&sender, "/cancel", b"{}"));
        let cancel = cancel.await.expect("the cancel waited").unwrap();
        if connections == 2 {
            assert_eq!(cancel.timing.connection_wait, None);
        }
        // By now a spare is ready, however many submits are stuck.
        sleep(SETTLE).await;
        let cancel = post(&sender, "/cancel", b"{}").await.unwrap();
        assert_eq!(cancel.timing.connection_wait, None);
        assert!(!submit.is_finished());
        submit.abort();
    }
}

#[tokio::test]
async fn a_burst_larger_than_the_pool_goes_out_together() {
    const BURST: usize = 12;
    let delay = Duration::from_millis(300);
    let venue = Venue::new(move |mut peer| async move {
        while peer.request().await.is_some() {
            sleep(delay).await;
            peer.reply(OK).await;
        }
    })
    .await;
    let sender = venue.sender(2, PATIENT).await;
    let started = std::time::Instant::now();
    let mut orders = JoinSet::new();
    for order in 0..BURST {
        let sender = sender.clone();
        orders.spawn(async move { post(&sender, &format!("/{order}"), b"{}").await.unwrap() });
    }
    let replies = orders.join_all().await;
    // One at a time on two connections would take six delays.
    assert!(started.elapsed() < delay * 3, "{:?}", started.elapsed());
    let waited = replies
        .iter()
        .filter(|r| r.timing.connection_wait.is_some());
    assert_eq!(waited.count(), BURST - 2);
    // Each order arrived once.
    let mut requests = venue.seen.requests.lock().unwrap().clone();
    requests.sort();
    requests.dedup();
    assert_eq!((requests.len(), venue.received()), (BURST, BURST));
}

#[tokio::test]
async fn a_connection_closed_while_idle_is_replaced_before_the_next_order() {
    // Each connection serves one order, then closes without saying so.
    let venue = Venue::new(|mut peer| async move {
        peer.request().await;
        peer.reply(OK).await;
    })
    .await;
    let sender = venue.sender(1, PATIENT).await;
    for sent in 1..=5 {
        let reply = post(&sender, "/", b"{}").await.unwrap();
        assert_eq!(reply.timing.connection_wait, None);
        sleep(SETTLE).await;
        assert_eq!(venue.received(), sent);
    }
}

#[tokio::test]
async fn a_warmed_up_connection_outlives_one_the_venue_drops_unused() {
    // As Coinbase does, though it waits 15 seconds.
    let venue = Venue::new(|mut peer| async move {
        if let Ok(Some(_)) = tokio::time::timeout(SHORT, peer.request()).await {
            peer.reply(OK).await;
            peer.answer_all().await;
        }
    })
    .await;
    let mut config = venue.config(2, PATIENT);
    config.warm_up_path = Some("/time");
    let sender = venue.connect(config).await.unwrap();
    assert_eq!(venue.received(), 2);
    sleep(SHORT * 3).await;
    assert_eq!((venue.connections(), venue.received()), (2, 2));
    let reply = post(&sender, "/", b"{}").await.unwrap();
    assert_eq!(reply.timing.connection_wait, None);
    let requests = venue.seen.requests.lock().unwrap();
    assert!(requests[0].starts_with("GET /time HTTP/1.1\r\nhost: localhost:"));
    assert!(requests[2].starts_with("POST / "));
}

#[tokio::test]
async fn a_venue_that_closes_every_new_connection_is_not_flooded() {
    let venue = Venue::new(|peer| async move { drop(peer) }).await;
    let _sender = venue.sender(2, PATIENT).await;
    sleep(Duration::from_millis(1500)).await;
    // Two at the start, and two or so a second later.
    let opened = venue.connections();
    assert!((3..=6).contains(&opened), "{opened} opened");
}

#[tokio::test]
async fn idle_connections_are_replaced_before_the_venue_closes_them() {
    let venue = Venue::new(Peer::answer_all).await;
    let mut config = venue.config(2, PATIENT);
    config.idle_limit = Duration::from_millis(150);
    let sender = venue.connect(config).await.unwrap();
    for _ in 0..40 {
        sleep(Duration::from_millis(25)).await;
        // The two it keeps, and two replacing them.
        let open = venue.seen.open.load(Ordering::SeqCst);
        assert!((2..=4).contains(&open), "{open} open");
    }
    assert!(venue.connections() >= 6, "{}", venue.connections());
    let reply = post(&sender, "/", b"{}").await.unwrap();
    assert_eq!(reply.timing.connection_wait, None);
}

#[tokio::test]
async fn connections_opened_for_a_burst_close_again() {
    let venue = Venue::new(|mut peer| async move {
        while peer.request().await.is_some() {
            sleep(Duration::from_millis(50)).await;
            peer.reply(OK).await;
        }
    })
    .await;
    let mut config = venue.config(2, PATIENT);
    config.idle_limit = Duration::from_millis(400);
    let sender = venue.connect(config).await.unwrap();
    let mut orders = JoinSet::new();
    for _ in 0..10 {
        let sender = sender.clone();
        orders.spawn(async move { post(&sender, "/", b"{}").await.unwrap() });
    }
    orders.join_all().await;
    assert!(venue.seen.open.load(Ordering::SeqCst) >= 10);
    sleep(Duration::from_millis(700)).await;
    assert!(venue.seen.open.load(Ordering::SeqCst) <= 4);

    // Dropping the last sender closes the rest.
    drop(sender);
    sleep(SETTLE).await;
    assert_eq!(venue.seen.open.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_abandoned_order_closes_its_connection() {
    let venue = Venue::new(|mut peer| async move {
        while peer.request().await.is_some() {
            sleep(SHORT).await;
            let reply = format!("HTTP/1.1 200 OK\r\ncontent-length: 1\r\n\r\n{}", peer.index);
            peer.reply(reply.as_bytes()).await;
        }
    })
    .await;
    let sender = venue.sender(1, PATIENT).await;
    let abandoned = tokio::time::timeout(SHORT / 2, post(&sender, "/", b"{}"));
    assert!(abandoned.await.is_err());
    // The first order's reply must not answer this one.
    let reply = post(&sender, "/", b"{}").await.unwrap();
    assert_ne!(reply.body, b"0");
}

#[tokio::test]
async fn starts_only_with_a_connection_it_can_trust() {
    let venue = Venue::new(Peer::answer_all).await;
    // Our test certificate is not from a public authority.
    let error = OrderSender::connect(venue.config(1, PATIENT))
        .await
        .err()
        .unwrap();
    assert!(error.contains("certificate"), "{error}");

    // Nor is it for this name.
    let mut config = venue.config(1, PATIENT);
    config.base_url = config.base_url.replace("localhost", "127.0.0.1");
    let error = venue.connect(config).await.err().unwrap();
    assert!(error.contains("certificate"), "{error}");

    for (base_url, connections) in [("ftp://localhost", 1), ("nonsense", 1), (&*venue.url, 0)] {
        let mut config = venue.config(connections, PATIENT);
        config.base_url = base_url.to_owned();
        assert!(venue.connect(config).await.is_err(), "{base_url}");
    }
    assert_eq!(venue.received(), 0);

    // One connection is enough to start.
    let venue = Venue::start(1, Peer::answer_all).await;
    let mut config = venue.config(1, PATIENT);
    config.headers.clear();
    post(&venue.connect(config).await.unwrap(), "/", b"{}")
        .await
        .unwrap();
}

#[tokio::test]
async fn an_address_that_fails_tls_does_not_hide_one_that_works() {
    let venue = Venue::new(Peer::answer_all).await;
    let broken = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let broken_address = broken.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            drop(broken.accept().await);
        }
    });
    let port = venue.url.rsplit(':').next().unwrap().parse().unwrap();
    let dialer = Dialer {
        host: "localhost".to_owned(),
        port,
        tls: Some((
            client_tls(venue.roots.clone()),
            "localhost".try_into().unwrap(),
        )),
        warm_up: None,
    };
    assert!(dialer.open_any(vec![broken_address]).await.is_err());
    let addresses = vec![broken_address, ([127, 0, 0, 1], port).into()];
    assert!(dialer.open_any(addresses).await.is_ok());

    // If none works, the error says why for each.
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let refusing_address = unused.local_addr().unwrap();
    drop(unused);
    let addresses = vec![broken_address, refusing_address];
    let error = dialer.open_any(addresses).await.err().unwrap();
    for address in [broken_address, refusing_address] {
        assert!(error.contains(&address.to_string()), "{error}");
    }
    server.abort();
}

#[tokio::test]
async fn plain_http_works_for_venue_tests() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let seen = Arc::new(Seen::default());
        let (socket, _) = listener.accept().await.unwrap();
        seen.open.fetch_add(1, Ordering::SeqCst);
        let peer = Peer {
            io: Box::new(socket),
            index: 0,
            seen,
        };
        peer.answer_all().await;
    });
    let sender = OrderSender::connect(OrderSenderConfig {
        venue: "Test",
        base_url,
        headers: Vec::new(),
        timeout: PATIENT,
        connections: 1,
        idle_limit: PATIENT,
        warm_up_path: None,
    })
    .await
    .unwrap();
    assert_eq!(post(&sender, "/", b"{}").await.unwrap().body, b"ok");
    server.abort();
}
