use crate::onchain::source::{STATE_LAG_DELAYS, retry_state_lag};
use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::time::Duration;
use tokio_tungstenite::tungstenite::Message;

pub(crate) type NewHeadsWebSocket = crate::recorder_websocket::RecorderWebSocket;

#[derive(Clone)]
pub struct EvmRpcClient {
    http: Client,
    http_url: String,
    ws_url: Option<String>,
}

/// Attempts for one RPC call, counting the first.
const RPC_ATTEMPTS: u32 = 9;
/// First backoff, doubled each attempt.
const RPC_RETRY_BASE: Duration = Duration::from_millis(250);
/// Ceiling for a single backoff, so a real outage still fails in about a
/// minute rather than hanging a writer indefinitely.
const RPC_RETRY_MAX: Duration = Duration::from_secs(32);

/// Whether the provider is likely to answer the same request later.
///
/// Rate limits and gateway errors are the provider's own weather. Any other
/// 4xx is the request's own fault and would fail identically forever, and a
/// JSON-RPC error (`block range too large`, bad params) is handled by the
/// caller rather than retried.
fn is_transient(status: StatusCode) -> bool {
    status.as_u16() == 429 || status.is_server_error()
}

/// Jitter across the upper half of the delay, so writers sharing a provider do
/// not resynchronise their retries after a common failure.
fn jittered(delay: Duration) -> Duration {
    let millis = delay.as_millis() as u64;
    let floor = millis / 2;
    Duration::from_millis(floor + rand::random::<u64>() % (millis - floor + 1))
}

impl EvmRpcClient {
    pub fn new(http_url: String, ws_url: Option<String>, timeout_secs: u64) -> Result<Self> {
        let http = Client::builder()
            .timeout(Duration::from_secs(timeout_secs))
            .build()
            .context("failed to build reqwest client")?;
        Ok(Self {
            http,
            http_url,
            ws_url,
        })
    }

    pub async fn rpc<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        params: JsonValue,
    ) -> Result<T> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });

        let (status, body) = self.post_with_retry(method, &payload).await?;
        if !status.is_success() {
            bail!("rpc {method} failed with HTTP {status}: {body}");
        }

        let envelope: RpcEnvelope<T> = serde_json::from_str(&body)
            .with_context(|| format!("rpc response decode failed for {method}: {body}"))?;
        if let Some(error) = envelope.error {
            // A revert is the contract answering, not the transport failing,
            // and a caller may legitimately expect one. Carry it as its own
            // type so that case can be told apart from an RPC that is down.
            if error.code == CONTRACT_REVERT_CODE {
                return Err(anyhow::Error::new(ContractRevert {
                    method: method.to_string(),
                    message: error.message,
                }));
            }
            bail!(
                "rpc {method} returned error {}: {}",
                error.code,
                error.message
            );
        }

        envelope
            .result
            .ok_or_else(|| anyhow!("rpc {method} returned no result"))
    }

    /// Several calls to one method in a single request.
    ///
    /// A JSON-RPC batch is one round trip, so a backfill that needs a header
    /// for every block pays per batch rather than per block. Providers may
    /// answer in any order, so replies are paired back by `id`. A call the
    /// provider simply omitted comes back as `None` rather than shifting every
    /// later result onto the wrong block.
    pub async fn rpc_batch<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        params: &[JsonValue],
    ) -> Result<Vec<Option<T>>> {
        if params.is_empty() {
            return Ok(Vec::new());
        }
        let payload = JsonValue::Array(
            params
                .iter()
                .enumerate()
                .map(|(index, params)| {
                    json!({
                        "jsonrpc": "2.0",
                        "id": index,
                        "method": method,
                        "params": params,
                    })
                })
                .collect(),
        );
        let (status, body) = self.post_with_retry(method, &payload).await?;
        if !status.is_success() {
            bail!("rpc {method} batch failed with HTTP {status}: {body}");
        }
        let envelopes: Vec<RpcEnvelope<T>> = serde_json::from_str(&body)
            .with_context(|| format!("rpc batch decode failed for {method}: {body}"))?;
        let mut results = Vec::new();
        results.resize_with(params.len(), || None);
        for envelope in envelopes {
            if let Some(error) = envelope.error {
                bail!(
                    "rpc {method} batch returned error {}: {}",
                    error.code,
                    error.message
                );
            }
            let Some(slot) = envelope
                .id
                .and_then(|id| usize::try_from(id).ok())
                .and_then(|index| results.get_mut(index))
            else {
                continue;
            };
            *slot = envelope.result;
        }
        Ok(results)
    }

    /// POST the call, retrying only what the provider recovers from by itself.
    ///
    /// A shared endpoint behind a CDN answers 429, 502, 503 and 504 under load
    /// and during deploys. Giving up on the first one loses whatever the caller
    /// was partway through, and for a bounded backfill that is the whole run,
    /// because a restart re-seeds from `START_BLOCK` rather than resuming.
    async fn post_with_retry(
        &self,
        method: &str,
        payload: &JsonValue,
    ) -> Result<(StatusCode, String)> {
        let mut delay = RPC_RETRY_BASE;
        let mut attempt = 1;
        loop {
            let outcome = self.post_once(method, payload).await;
            let retryable = match &outcome {
                Ok((status, _)) => is_transient(*status),
                // A transport fault: refused, reset, timed out, DNS.
                Err(_) => true,
            };
            if !retryable || attempt == RPC_ATTEMPTS {
                return outcome;
            }
            let reason = match &outcome {
                Ok((status, _)) => format!("HTTP {status}"),
                Err(error) => format!("{error:#}"),
            };
            eprintln!(
                "rpc {method}: {reason}; retrying in {delay:?} (attempt {attempt}/{RPC_ATTEMPTS})"
            );
            tokio::time::sleep(jittered(delay)).await;
            delay = (delay * 2).min(RPC_RETRY_MAX);
            attempt += 1;
        }
    }

    async fn post_once(&self, method: &str, payload: &JsonValue) -> Result<(StatusCode, String)> {
        let response = self
            .http
            .post(&self.http_url)
            .json(payload)
            .send()
            .await
            .with_context(|| format!("rpc send failed for {method}"))?;
        let status = response.status();
        let body = response
            .text()
            .await
            .with_context(|| format!("rpc body read failed for {method}"))?;
        Ok((status, body))
    }

    /// `eth_call` to `to` at `block`, as the raw return data. `block` is
    /// whatever the second parameter takes: a tag, a block number, or a
    /// `{"blockHash": ...}` object.
    pub async fn eth_call(&self, to: &str, data: &str, block: JsonValue) -> Result<Vec<u8>> {
        let raw: String = self
            .rpc("eth_call", json!([{"to": to, "data": data}, block]))
            .await?;
        monte_venues::evm::hex::decode_hex_data(&raw).context("invalid eth_call result")
    }

    pub async fn block_number(&self) -> Result<u64> {
        let result: String = self.rpc("eth_blockNumber", json!([])).await?;
        Ok(parse_hex_u64(&result)?)
    }

    pub async fn logs(
        &self,
        address_hex: &str,
        topics0: &[&str],
        from_block: u64,
        to_block: u64,
    ) -> Result<Vec<RpcLog>> {
        let mut logs: Vec<RpcLog> = self
            .rpc(
                "eth_getLogs",
                json!([{
                    "address": address_hex,
                    "fromBlock": to_hex_quantity(from_block),
                    "toBlock": to_hex_quantity(to_block),
                    "topics": [topics0],
                }]),
            )
            .await?;
        stamp_received_timestamp(&mut logs);
        Ok(logs)
    }

    pub async fn logs_for_address(
        &self,
        address_hex: &str,
        from_block: u64,
        to_block: u64,
    ) -> Result<Vec<RpcLog>> {
        let mut logs: Vec<RpcLog> = self
            .rpc(
                "eth_getLogs",
                json!([{
                    "address": address_hex,
                    "fromBlock": to_hex_quantity(from_block),
                    "toBlock": to_hex_quantity(to_block),
                }]),
            )
            .await?;
        stamp_received_timestamp(&mut logs);
        Ok(logs)
    }

    pub async fn block_info(&self, block_number: u64) -> Result<RpcBlockInfo> {
        let block: RpcBlock = self
            .rpc(
                "eth_getBlockByNumber",
                json!([to_hex_quantity(block_number), false]),
            )
            .await?;
        Ok(RpcBlockInfo {
            timestamp_ns: hex_seconds_to_ns(&block.timestamp)?,
        })
    }

    /// Refuse an RPC that answers for past block `number` with its newest
    /// state. HyperEVM's public RPC does, without an error.
    pub(crate) async fn ensure_past_state(&self, number: u64) -> Result<()> {
        // Init code that returns the block time the call runs at.
        let call = json!([{"data": "0x4260005260206000f3"}, to_hex_quantity(number)]);
        let request = || self.rpc::<String>("eth_call", call.clone());
        let ran_at = hex_seconds_to_ns(&retry_state_lag(request, &STATE_LAG_DELAYS).await?)?;
        if ran_at > self.block_info(number).await?.timestamp_ns {
            bail!(
                "the RPC answers for past block {number} with its newest state; \
                 set one that serves state at past blocks"
            );
        }
        Ok(())
    }

    pub fn has_websocket(&self) -> bool {
        self.ws_url.is_some()
    }

    /// Number and hash of the chain's latest finalized block.
    pub async fn finalized_head(&self) -> Result<(u64, String)> {
        let block: RpcHead = self
            .rpc("eth_getBlockByNumber", json!(["finalized", false]))
            .await?;
        Ok((parse_hex_u64(&block.number)?, block.hash))
    }

    /// Open a websocket and `eth_subscribe` with `params`, returning the
    /// socket and subscription id.
    pub(crate) async fn subscribe(&self, params: JsonValue) -> Result<(NewHeadsWebSocket, String)> {
        let ws_url = self
            .ws_url
            .as_ref()
            .ok_or_else(|| anyhow!("websocket RPC URL is not configured"))?;
        let (mut ws, _) = crate::recorder_websocket::connect_websocket(ws_url.clone())
            .await
            .context("failed to connect websocket")?;

        ws.send(Message::Text(
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "eth_subscribe",
                "params": params,
            })
            .to_string()
            .into(),
        ))
        .await
        .context("failed to send eth_subscribe")?;

        while let Some(message) = ws.next().await {
            let message = message.context("websocket read error during subscribe")?;
            if let Message::Text(text) = message {
                let response: WsSubscribeResponse = serde_json::from_str(&text)
                    .with_context(|| format!("failed to decode subscribe response: {text}"))?;
                if let Some(error) = response.error {
                    bail!("eth_subscribe failed: {} {}", error.code, error.message);
                }
                if let Some(result) = response.result {
                    return Ok((ws, result));
                }
            }
        }

        bail!("websocket closed before subscription completed")
    }
}

fn stamp_received_timestamp(logs: &mut [RpcLog]) {
    let received_timestamp_ns = now_timestamp_ns();
    for log in logs {
        log.received_timestamp_ns = Some(received_timestamp_ns);
    }
}

fn now_timestamp_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

#[derive(Clone)]
pub struct RpcBlockInfo {
    pub timestamp_ns: i64,
}

/// JSON-RPC error code for a call the contract reverted.
const CONTRACT_REVERT_CODE: i64 = 3;

/// An `eth_call` the contract reverted.
///
/// Reverting is how the contract says "no such thing" for a view, so a caller
/// asking about something that may not exist yet needs to tell that apart
/// from an RPC that failed. Anything else stays an opaque error, because
/// treating a transport failure as an answer is how a book silently empties.
#[derive(Debug)]
pub struct ContractRevert {
    pub method: String,
    pub message: String,
}

impl std::fmt::Display for ContractRevert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "rpc {} returned error {CONTRACT_REVERT_CODE}: {}",
            self.method, self.message
        )
    }
}

impl std::error::Error for ContractRevert {}

/// Whether `error` is a contract revert rather than a failure to reach it.
pub fn is_contract_revert(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<ContractRevert>())
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RpcLog {
    #[serde(default)]
    pub address: Option<String>,
    pub topics: Vec<String>,
    pub data: String,
    pub block_number: String,
    pub transaction_index: String,
    pub log_index: String,
    pub transaction_hash: String,
    pub block_hash: Option<String>,
    pub block_timestamp: Option<String>,
    pub removed: Option<bool>,
    #[serde(skip)]
    pub received_timestamp_ns: Option<i64>,
}

pub fn parse_new_head_message(message: Message, subscription_id: &str) -> Result<Option<u64>> {
    match message {
        Message::Text(text) => {
            let value: JsonValue = serde_json::from_str(&text)
                .with_context(|| format!("failed to decode websocket message: {text}"))?;

            if value.get("result").is_some() && value.get("id").is_some() {
                return Ok(None);
            }
            if value.get("method").and_then(JsonValue::as_str) != Some("eth_subscription") {
                return Ok(None);
            }

            let notification: WsNotification =
                serde_json::from_value(value).context("failed to decode head notification")?;
            if notification.params.subscription != subscription_id {
                return Ok(None);
            }
            let number = notification
                .params
                .result
                .number
                .ok_or_else(|| anyhow!("newHeads notification missing block number"))?;
            Ok(Some(parse_hex_u64(&number)?))
        }
        Message::Ping(_) | Message::Pong(_) => Ok(None),
        Message::Binary(_) => Ok(None),
        Message::Frame(_) => Ok(None),
        Message::Close(frame) => bail!("websocket closed: {frame:?}"),
    }
}

pub use monte_venues::evm::hex::parse_hex_u64;

pub fn to_hex_quantity(value: u64) -> String {
    format!("0x{value:x}")
}

pub fn hex_seconds_to_ns(value: &str) -> Result<i64> {
    let seconds = parse_hex_u64(value)?;
    seconds
        .checked_mul(1_000_000_000)
        .and_then(|value| i64::try_from(value).ok())
        .ok_or_else(|| anyhow!("timestamp seconds overflow: {seconds}"))
}

#[derive(Deserialize)]
struct RpcEnvelope<T> {
    /// Only read for batches, where replies may come back in any order.
    #[serde(default)]
    id: Option<i64>,
    result: Option<T>,
    error: Option<RpcError>,
}

#[derive(Deserialize)]
struct RpcError {
    code: i64,
    message: String,
}

#[derive(Deserialize)]
struct RpcBlock {
    timestamp: String,
}

#[derive(Deserialize)]
struct RpcHead {
    number: String,
    hash: String,
}

#[derive(Deserialize)]
struct WsSubscribeResponse {
    result: Option<String>,
    error: Option<RpcError>,
}

#[derive(Deserialize)]
struct WsNotification {
    params: WsNotificationParams,
}

#[derive(Deserialize)]
struct WsNotificationParams {
    subscription: String,
    result: WsHeadResult,
}

#[derive(Deserialize)]
struct WsHeadResult {
    number: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// RPC responses are mostly JSON that compresses about 6x (a mainnet
    /// block's receipts: 300 KB plain, 52 KB gzipped), so the client must ask
    /// for gzip and read it back.
    #[tokio::test]
    async fn rpc_asks_for_gzip_and_decodes_it() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            while !String::from_utf8_lossy(&request).contains("\r\n\r\n") {
                let read = socket.read(&mut buffer).await.expect("read");
                request.extend_from_slice(&buffer[..read]);
            }
            let asked = String::from_utf8_lossy(&request)
                .to_ascii_lowercase()
                .contains("accept-encoding: gzip");
            let body = br#"{"jsonrpc":"2.0","id":1,"result":"0x2a"}"#;
            let reply = match asked {
                true => {
                    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
                    encoder.write_all(body).expect("gzip");
                    let gzipped = encoder.finish().expect("gzip");
                    let mut reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                         Content-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
                        gzipped.len()
                    )
                    .into_bytes();
                    reply.extend(gzipped);
                    reply
                }
                false => b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n".to_vec(),
            };
            socket.write_all(&reply).await.expect("write");
        });
        let client = EvmRpcClient::new(url, None, 5).expect("client");

        let result: String = client.rpc("eth_blockNumber", json!([])).await.unwrap();

        assert_eq!(result, "0x2a");
    }

    /// Serve `statuses` in order, counting what it actually handed out.
    ///
    /// Hand-rolled rather than pulling in a test server: the client only needs
    /// a status line and a body, and the point is what it does with a 502. The
    /// task is abandoned rather than awaited, because a test asserting "no
    /// retry" would otherwise leave it parked in `accept` forever.
    async fn serve(statuses: Vec<u16>) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let served = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&served);
        tokio::spawn(async move {
            for status in statuses {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buffer = [0_u8; 2048];
                let _ = socket.read(&mut buffer).await;
                let body = match status {
                    200 => r#"{"jsonrpc":"2.0","id":1,"result":"0x2a"}"#.to_string(),
                    _ => "<html>gateway</html>".to_string(),
                };
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
        (url, served)
    }

    /// The failure that lost a Crystal backfill: one 502 from the provider's
    /// CDN used to abort the whole run.
    #[tokio::test]
    async fn a_gateway_error_is_retried_rather_than_fatal() {
        let (url, served) = serve(vec![502, 503, 200]).await;
        let client = EvmRpcClient::new(url, None, 5).expect("client");

        let result: String = client
            .rpc("eth_blockNumber", json!([]))
            .await
            .expect("transient gateway errors must not fail the call");

        assert_eq!(result, "0x2a");
        assert_eq!(served.load(Ordering::SeqCst), 3, "both 5xx retried");
    }

    /// A 4xx is the request's own fault and would fail the same way forever.
    #[tokio::test]
    async fn a_client_error_is_not_retried() {
        let (url, served) = serve(vec![400, 200]).await;
        let client = EvmRpcClient::new(url, None, 5).expect("client");

        let error = client
            .rpc::<String>("eth_blockNumber", json!([]))
            .await
            .expect_err("a 400 must fail the call");

        assert!(format!("{error:#}").contains("HTTP 400"), "{error:#}");
        assert_eq!(served.load(Ordering::SeqCst), 1, "no retry for 4xx");
    }

    #[test]
    fn transient_covers_rate_limits_and_gateways_only() {
        for code in [429, 500, 502, 503, 504] {
            assert!(is_transient(StatusCode::from_u16(code).unwrap()), "{code}");
        }
        for code in [200, 400, 401, 403, 404] {
            assert!(!is_transient(StatusCode::from_u16(code).unwrap()), "{code}");
        }
    }

    #[test]
    fn jitter_stays_within_the_upper_half_of_the_delay() {
        let delay = Duration::from_millis(800);
        for _ in 0..200 {
            let jittered = jittered(delay);
            assert!(jittered >= delay / 2 && jittered <= delay, "{jittered:?}");
        }
    }
}
