//! Whether `order_sender` is worth having: how long each HTTP client takes to send one order over HTTPS, from starting
//! the send to the request being written, and to the server having all of it.
//! Ignored; run in release with
//! `cargo test --release -p monte-venues --test order_send_latency -- --ignored --nocapture`.
//!
//! Every client sends the same Coinbase-sized order to a local TLS server over
//! its one open connection, on a current-thread tokio runtime as a live venue's
//! worker does. Clients take turns, so a noisy moment on the machine affects
//! all of them, and sleep between sends, as live orders do. One run takes about a
//! minute; compare several.

#![cfg(target_os = "linux")]

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use monte_core::Timestamp;
use order_sender::{OrderRequest, OrderSender, OrderSenderConfig};
use rand::seq::SliceRandom;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore, ServerConfig, ServerConnection, StreamOwned};
use std::cell::Cell;
use std::future::{Future, poll_fn};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::pin::{Pin, pin};
use std::sync::{Arc, mpsc};
use std::task::Poll;
use std::thread;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use worker::now_timestamp_ns;

// The sender is private to the crate, so build it into this test as well.
#[allow(dead_code)]
#[path = "../src/order_sender.rs"]
mod order_sender;

/// What `order_sender` uses from the crate.
mod worker {
    pub(crate) fn now_timestamp_ns() -> monte_core::Timestamp {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        now.unwrap().as_nanos() as u64
    }
}

const PATH: &str = "/api/v3/brokerage/orders";
const TIMEOUT: Duration = Duration::from_secs(15);
const WARM_UP: usize = 20;

// Socket writes, timed where they happen.
//
// `reqwest` and hyper do not say when they wrote a request, so this binary
// defines the two libc functions tokio writes a socket with. They make the same
// system call and note the time around it.

#[derive(Clone, Copy, Default)]
struct Writes {
    first_started: Option<Instant>,
    last_returned: Option<Instant>,
    count: u32,
}

thread_local! {
    static WRITES: Cell<Option<Writes>> = const { Cell::new(None) };
}

fn timed_write(write: impl FnOnce() -> isize) -> isize {
    let Some(mut writes) = WRITES.get() else {
        return write();
    };
    writes.first_started.get_or_insert_with(Instant::now);
    let result = write();
    writes.last_returned = Some(Instant::now());
    writes.count += 1;
    WRITES.set(Some(writes));
    result
}

#[unsafe(no_mangle)]
unsafe extern "C" fn send(fd: i32, buf: *const libc::c_void, len: usize, flags: i32) -> isize {
    timed_write(|| unsafe {
        let none = std::ptr::null::<libc::c_void>();
        libc::syscall(libc::SYS_sendto, fd, buf, len, flags, none, 0) as isize
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn writev(fd: i32, iov: *const libc::iovec, count: i32) -> isize {
    timed_write(|| unsafe { libc::syscall(libc::SYS_writev, fd, iov, count) as isize })
}

// The server.

fn content_length(headers: &[httparse::Header<'_>]) -> usize {
    headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case("content-length"))
        .map(|h| std::str::from_utf8(h.value).unwrap().parse().unwrap())
        .expect("content-length")
}

/// The whole request's length, once `bytes` holds all of it.
fn whole_request(bytes: &[u8]) -> Option<usize> {
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut request = httparse::Request::new(&mut headers);
    let httparse::Status::Complete(head) = request.parse(bytes).unwrap() else {
        return None;
    };
    assert_eq!(request.path, Some(PATH));
    let length = head + content_length(request.headers);
    (bytes.len() >= length).then_some(length)
}

fn response() -> Vec<u8> {
    let body = format!(
        r#"{{"success":true,"success_response":{{"order_id":"{0}","product_id":"BTC-USD","side":"BUY","client_order_id":"{0}"}}}}"#,
        "11111111-2222-3333-4444-555555555555"
    );
    format!(
        "HTTP/1.1 200 OK\r\nDate: Thu, 31 Dec 2026 00:00:00 GMT\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: keep-alive\r\nCache-Control: no-store\r\n\
         X-Request-Id: 0123456789abcdef0123456789abcdef\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

/// Answer every request, one thread per connection, and report when each had
/// arrived in full.
fn serve(config: Arc<ServerConfig>) -> (SocketAddr, mpsc::Receiver<Instant>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (arrived_tx, arrived_rx) = mpsc::channel();
    thread::spawn(move || {
        for socket in listener.incoming() {
            let (config, arrived_tx) = (config.clone(), arrived_tx.clone());
            thread::spawn(move || answer(config, socket.unwrap(), &arrived_tx));
        }
    });
    (address, arrived_rx)
}

fn answer(
    config: Arc<ServerConfig>,
    socket: std::net::TcpStream,
    arrived_tx: &mpsc::Sender<Instant>,
) {
    socket.set_nodelay(true).unwrap();
    let mut stream = StreamOwned::new(ServerConnection::new(config).unwrap(), socket);
    let response = response();
    let mut buffer = vec![0; 16 * 1024];
    let mut filled = 0;
    while let Ok(read @ 1..) = stream.read(&mut buffer[filled..]) {
        filled += read;
        if let Some(length) = whole_request(&buffer[..filled]) {
            let arrived = Instant::now();
            assert_eq!(filled, length);
            filled = 0;
            arrived_tx.send(arrived).unwrap();
            stream.write_all(&response).unwrap();
            stream.flush().unwrap();
        }
    }
}

// The clients.

/// What a venue hands over once it has signed: the token and the body.
struct Order {
    token: String,
    body: String,
}

fn order() -> Order {
    Order {
        // A Coinbase JWT is about this long.
        token: "e".repeat(480),
        body: format!(
            r#"{{"client_order_id":"{}","product_id":"BTC-USD","side":"BUY","order_configuration":{{"limit_limit_gtc":{{"base_size":"0.00012345","limit_price":"98765.43","post_only":true}}}}}}"#,
            "11111111-2222-3333-4444-555555555555"
        ),
    }
}

async fn connect_tls(config: &Arc<ClientConfig>, address: SocketAddr) -> TlsStream<TcpStream> {
    let socket = TcpStream::connect(address).await.unwrap();
    socket.set_nodelay(true).unwrap();
    TlsConnector::from(config.clone())
        .connect(ServerName::try_from("localhost").unwrap(), socket)
        .await
        .unwrap()
}

type HyperConnection = http1::Connection<TokioIo<TlsStream<TcpStream>>, Full<Bytes>>;

enum Client {
    Reqwest {
        client: reqwest::Client,
        base_url: String,
    },
    Hyper {
        sender: http1::SendRequest<Full<Bytes>>,
        host: hyper::header::HeaderValue,
        /// Set to drive the connection from the sending task. Otherwise it has
        /// a task of its own, which must be woken to write.
        inline: Option<Pin<Box<HyperConnection>>>,
    },
    OrderSender(OrderSender),
}

/// Run `request`, polling `connection` first so that it writes at once.
async fn drive<T>(
    connection: &mut Option<Pin<Box<HyperConnection>>>,
    request: impl Future<Output = T>,
) -> T {
    let mut request = pin!(request);
    poll_fn(|cx| {
        if let Some(connection) = connection {
            assert!(connection.as_mut().poll(cx).is_pending(), "closed");
        }
        match request.as_mut().poll(cx) {
            Poll::Pending => {
                // The request may have asked for more of the body.
                if let Some(connection) = connection {
                    assert!(connection.as_mut().poll(cx).is_pending(), "closed");
                }
                Poll::Pending
            }
            ready => ready,
        }
    })
    .await
}

impl Client {
    /// Send one order and read the whole reply. Returns `send_done_ts`, from the
    /// one client that has it.
    async fn send(&mut self, order: Order) -> Option<Timestamp> {
        match self {
            // As `post_timed` in coinbase/live/rest.rs sends.
            Self::Reqwest { client, base_url } => {
                let url = format!("{base_url}{PATH}");
                let response = client
                    .post(&url)
                    .bearer_auth(&order.token)
                    .header("content-type", "application/json")
                    .body(order.body)
                    .send()
                    .await
                    .unwrap();
                assert!(response.status().is_success());
                assert!(response.text().await.unwrap().contains("success"));
                None
            }
            Self::Hyper {
                sender,
                host,
                inline,
            } => {
                let request = hyper::Request::post(PATH)
                    .header(hyper::header::HOST, host.clone())
                    .header(
                        hyper::header::AUTHORIZATION,
                        format!("Bearer {}", order.token),
                    )
                    .header(
                        hyper::header::CONTENT_TYPE,
                        hyper::header::HeaderValue::from_static("application/json"),
                    )
                    .body(Full::new(Bytes::from(order.body)))
                    .unwrap();
                tokio::time::timeout(TIMEOUT, async {
                    let response = drive(inline, sender.send_request(request)).await.unwrap();
                    assert!(response.status().is_success());
                    let body = drive(inline, response.into_body().collect()).await.unwrap();
                    assert!(body.to_bytes().starts_with(b"{\"success\""));
                    // Return the connection to idle before the next order.
                    drive(inline, sender.ready()).await.unwrap();
                })
                .await
                .unwrap();
                None
            }
            Self::OrderSender(sender) => {
                let reply = sender
                    .send(&OrderRequest {
                        method: reqwest::Method::POST,
                        path: PATH,
                        headers: &[("authorization", &["Bearer ", &order.token])],
                        body: order.body.as_bytes(),
                    })
                    .await
                    .unwrap();
                assert_eq!(reply.status, 200);
                assert!(reply.body.starts_with(b"{\"success\""));
                assert_eq!(reply.timing.connection_wait, None);
                reply.timing.send_done_ts
            }
        }
    }
}

struct Contestant {
    name: &'static str,
    client: Client,
    arrivals: mpsc::Receiver<Instant>,
}

async fn contestants() -> Vec<Contestant> {
    let issued = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let certificate: CertificateDer<'static> = issued.cert.der().clone();
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(issued.signing_key.serialize_der()));
    let mut server =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.clone()], key)
            .unwrap();
    server.alpn_protocols = vec![b"http/1.1".to_vec()];
    let server = Arc::new(server);

    let mut roots = RootCertStore::empty();
    roots.add(certificate.clone()).unwrap();
    let sender_roots = roots.clone();
    let mut tls =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    let tls = Arc::new(tls);

    let mut all = Vec::new();

    let (address, arrivals) = serve(server.clone());
    all.push(Contestant {
        name: "reqwest",
        client: Client::Reqwest {
            client: reqwest::Client::builder()
                .timeout(TIMEOUT)
                .add_root_certificate(reqwest::Certificate::from_der(&certificate).unwrap())
                .resolve("localhost", address)
                .build()
                .unwrap(),
            base_url: format!("https://localhost:{}", address.port()),
        },
        arrivals,
    });

    for (name, inline) in [("hyper, own task", false), ("hyper, inline", true)] {
        let (address, arrivals) = serve(server.clone());
        let stream = TokioIo::new(connect_tls(&tls, address).await);
        let (sender, connection) = http1::handshake(stream).await.unwrap();
        let mut connection = Some(Box::pin(connection));
        if !inline {
            tokio::spawn(connection.take().unwrap());
        }
        all.push(Contestant {
            name,
            client: Client::Hyper {
                sender,
                host: format!("localhost:{}", address.port()).parse().unwrap(),
                inline: connection,
            },
            arrivals,
        });
    }

    let (address, arrivals) = serve(server);
    let sender = OrderSender::connect_trusting(
        OrderSenderConfig {
            venue: "Bench",
            base_url: format!("https://localhost:{}", address.port()),
            headers: vec![("content-type", "application/json".to_owned())],
            timeout: TIMEOUT,
            connections: 2,
            // Longer than a run, so that no handshake is taken for an order.
            idle_limit: Duration::from_secs(3600),
            warm_up_path: None,
        },
        sender_roots,
    );
    all.push(Contestant {
        name: "order_sender",
        client: Client::OrderSender(sender.await.unwrap()),
        arrivals,
    });
    all
}

#[derive(Default)]
struct Samples {
    write_started: Vec<f64>,
    write_done: Vec<f64>,
    arrived: Vec<f64>,
    /// How much later than the socket's write `send_done_ts` is.
    own_lag: Vec<f64>,
    writes: u32,
}

fn percentiles(mut micros: Vec<f64>) -> String {
    if micros.is_empty() {
        return String::new();
    }
    micros.sort_by(f64::total_cmp);
    let at = |p: f64| micros[((micros.len() - 1) as f64 * p) as usize];
    format!("{:>7.1} {:>7.1} {:>7.1}", at(0.5), at(0.9), at(0.99))
}

/// Time `rounds` orders from each client, sleeping `idle` before each one and
/// then, when `sign`, signing as Coinbase does, which wakes the core up.
async fn compare(all: &mut [Contestant], rounds: usize, idle: Duration, sign: bool) {
    let random = SystemRandom::new();
    let algorithm = &ECDSA_P256_SHA256_FIXED_SIGNING;
    let key = EcdsaKeyPair::generate_pkcs8(algorithm, &random).unwrap();
    let key = EcdsaKeyPair::from_pkcs8(algorithm, key.as_ref(), &random).unwrap();
    let mut samples: Vec<Samples> = all.iter().map(|_| Samples::default()).collect();
    let mut turns: Vec<usize> = (0..all.len()).collect();
    for round in 0..WARM_UP + rounds {
        // Shuffled, so that no client always runs on caches another one warmed.
        turns.shuffle(&mut rand::rng());
        for &index in &turns {
            let Contestant {
                client, arrivals, ..
            } = &mut all[index];
            let order = order();
            if !idle.is_zero() {
                tokio::time::sleep(idle).await;
            }
            if sign {
                std::hint::black_box(key.sign(&random, order.token.as_bytes()).unwrap());
            }
            WRITES.set(Some(Writes::default()));
            let start_ts = now_timestamp_ns();
            let start = Instant::now();
            let own = client.send(order).await;
            let writes = WRITES.take().unwrap();
            let arrived = arrivals.recv().unwrap();
            if round < WARM_UP {
                continue;
            }
            let since = |later: Instant| later.duration_since(start).as_secs_f64() * 1e6;
            let written = writes.last_returned.unwrap();
            let samples = &mut samples[index];
            samples
                .write_started
                .push(since(writes.first_started.unwrap()));
            samples.write_done.push(since(written));
            samples.arrived.push(since(arrived));
            samples.writes += writes.count;
            if let Some(own) = own {
                let lag = own.saturating_sub(start_ts) as f64 / 1e3 - since(written);
                samples.own_lag.push(lag);
            }
        }
    }
    println!("\nidle {idle:?}, sign first: {sign}, {rounds} orders per client (us: p50 p90 p99)");
    println!(
        "{:<16} {:^23} | {:^23} | {:^23} | writes | send_done_ts lag",
        "", "start -> write begins", "start -> write done", "start -> server has it"
    );
    for (contestant, samples) in all.iter().zip(samples) {
        println!(
            "{:<16} {} | {} | {} | {:>6.2} | {}",
            contestant.name,
            percentiles(samples.write_started),
            percentiles(samples.write_done),
            percentiles(samples.arrived),
            f64::from(samples.writes) / rounds as f64,
            percentiles(samples.own_lag),
        );
    }
}

#[test]
#[ignore = "benchmark"]
fn order_send_latency() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut all = contestants().await;
            compare(&mut all, 5_000, Duration::ZERO, false).await;
            compare(&mut all, 1_500, Duration::from_millis(2), false).await;
            compare(&mut all, 300, Duration::from_millis(20), false).await;
            compare(&mut all, 300, Duration::from_millis(20), true).await;
        });
}
