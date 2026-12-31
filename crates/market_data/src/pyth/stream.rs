//! The Pyth Pro websocket: connecting with the key as a header, the
//! subscription, and reading the server's messages.
//!
//! Pyth asks clients to hold every endpoint at once, since each goes down
//! briefly while it is deployed, and closes every connection after 24 hours.
//! The recorder holds them all in one process and takes each tick from
//! whichever connection delivers it first ([`Dedupe`]), but exits with an
//! error as soon as any one of them ends, as every monte recorder does when a
//! connection it records from ends: the service manager restarts it, and the
//! restart shows in the segment names.

use crate::recorder_websocket::{ReceiveClock, RecorderWebSocket, connect_websocket};
use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, Stream};
use monte_venues::pyth::Channel;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    pin::Pin,
    task::{Context as TaskContext, Poll},
};
use tokio_tungstenite::tungstenite::{
    Error as WsError, Message, client::IntoClientRequest, http::HeaderValue,
};

use super::config::ApiKey;

/// The subscription every connection carries.
pub(super) const SUBSCRIPTION_ID: u64 = 1;

/// Every property the archive keeps. `formats` is empty: the recorder needs
/// no signed payloads.
pub(super) const PROPERTIES: &[&str] = &[
    "price",
    "bestBidPrice",
    "bestAskPrice",
    "exponent",
    "confidence",
    "publisherCount",
    "marketSession",
    "feedUpdateTimestamp",
    "updateMarketSession",
];

/// The subscribe request for `ids` on `channel`. Feeds are named by
/// `pyth_lazer_id`, which never changes, never by symbol. Pyth drops a feed
/// it will not serve (unknown, unstable, not entitled, or not on `channel`)
/// and subscribes the rest, so one refused feed does not stop the others
/// being recorded; the reply names what it dropped.
pub(super) fn subscribe_request(ids: &[u32], channel: Channel) -> Value {
    json!({
        "type": "subscribe",
        "subscriptionId": SUBSCRIPTION_ID,
        "priceFeedIds": ids,
        "properties": PROPERTIES,
        "formats": [],
        "channel": channel.as_str(),
        "deliveryFormat": "json",
        "parsed": true,
        "ignoreInvalidFeeds": true,
    })
}

/// One open connection.
pub(super) struct Connection {
    pub(super) url: String,
    pub(super) ws: RecorderWebSocket,
    pub(super) clock: ReceiveClock,
    /// The server confirmed the subscription.
    pub(super) subscribed: bool,
    /// When the connection last delivered a text frame (or opened).
    pub(super) last_text: tokio::time::Instant,
}

impl Connection {
    /// Send the subscription request and start the connection's liveness clock.
    pub(super) async fn subscribe(&mut self, subscribe: &Value) -> Result<()> {
        self.ws
            .send(Message::Text(subscribe.to_string().into()))
            .await
            .with_context(|| format!("failed to subscribe on {}", self.url))?;
        self.last_text = tokio::time::Instant::now();
        Ok(())
    }
}

/// Open `url` with the key in an `Authorization` header (never the URL, which
/// ends up in logs), without subscribing yet so healthy connections do not
/// stream unread ticks while a slow endpoint times out.
pub(super) async fn connect(url: &str, key: &ApiKey) -> Result<Connection> {
    let mut request = url
        .into_client_request()
        .with_context(|| format!("invalid Pyth Pro websocket URL {url}"))?;
    let mut bearer =
        HeaderValue::from_str(&key.bearer()).context("PYTH_PRO_API_KEY is not a valid header")?;
    bearer.set_sensitive(true);
    request.headers_mut().insert("Authorization", bearer);
    let (ws, clock) = connect_websocket(request)
        .await
        .map_err(|error| anyhow::anyhow!("failed to connect {url}: {}", describe(&error)))?;
    Ok(Connection {
        url: url.to_owned(),
        ws,
        clock,
        subscribed: false,
        last_text: tokio::time::Instant::now(),
    })
}

/// A connect error, without echoing request headers: an HTTP refusal
/// reports its status (401 for a bad key, 403 for one not entitled).
fn describe(error: &WsError) -> String {
    match error {
        WsError::Http(response) => format!("HTTP {}", response.status()),
        other => other.to_string(),
    }
}

/// The next message from any connection, and which connection it came from.
/// Starts at a different connection each time so none is starved.
pub(super) struct AnyConnection<'a> {
    pub(super) connections: &'a mut [Connection],
    pub(super) start: usize,
}

impl Future for AnyConnection<'_> {
    type Output = (usize, Option<Result<Message, WsError>>);

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let count = self.connections.len();
        let start = self.start;
        for offset in 0..count {
            let index = (start + offset) % count;
            if let Poll::Ready(message) = Pin::new(&mut self.connections[index].ws).poll_next(cx) {
                return Poll::Ready((index, message));
            }
        }
        Poll::Pending
    }
}

/// What a server text message says.
#[derive(Debug)]
pub(super) enum ServerMessage {
    /// The subscription is live. `ignored` names the feeds Pyth dropped, by
    /// reason, when it dropped any.
    Subscribed { ignored: Option<String> },
    /// A tick: `timestampUs` and each feed's properties.
    Update {
        timestamp_us: i64,
        feeds: Vec<super::events::StreamFeed>,
    },
    /// Anything else the server may send that carries no data.
    Ignored,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    subscription_id: Option<u64>,
    #[serde(default)]
    parsed: Option<Parsed>,
    #[serde(default)]
    subscribed_feed_ids: Option<Vec<u32>>,
    #[serde(default)]
    ignored_invalid_feed_ids: Option<serde_json::Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Parsed {
    timestamp_us: TimestampUs,
    #[serde(default)]
    price_feeds: Vec<super::events::StreamFeed>,
}

/// `timestampUs` is a decimal string on the wire; accept a number too.
#[derive(Deserialize)]
#[serde(untagged)]
enum TimestampUs {
    Text(String),
    Number(i64),
}

/// Read one server message. A subscription error, an `error` (after
/// `client too slow` the server closes the connection), or a subscription
/// that dropped every feed ends the recorder with the server's words.
pub(super) fn parse_server_message(text: &str) -> Result<ServerMessage> {
    let envelope: Envelope = serde_json::from_str(text)
        .with_context(|| format!("bad Pyth Pro message: {}", truncate(text)))?;
    if let Some(id) = envelope.subscription_id
        && id != SUBSCRIPTION_ID
    {
        bail!(
            "Pyth Pro message for unknown subscription {id}: {}",
            truncate(text)
        );
    }
    match envelope.kind.as_str() {
        "subscribed" => Ok(ServerMessage::Subscribed { ignored: None }),
        "subscribedWithInvalidFeedIdsIgnored" => {
            if envelope
                .subscribed_feed_ids
                .as_ref()
                .is_some_and(Vec::is_empty)
            {
                bail!("Pyth Pro refused every feed: {}", truncate(text));
            }
            let ignored = envelope
                .ignored_invalid_feed_ids
                .unwrap_or_default()
                .into_iter()
                .filter(|(_, ids)| ids.as_array().is_none_or(|ids| !ids.is_empty()))
                .map(|(reason, ids)| format!("{reason} {ids}"))
                .collect::<Vec<_>>()
                .join("; ");
            Ok(ServerMessage::Subscribed {
                ignored: (!ignored.is_empty()).then_some(ignored),
            })
        }
        "streamUpdated" => {
            let parsed = envelope.parsed.with_context(|| {
                format!("Pyth Pro update without parsed data: {}", truncate(text))
            })?;
            let timestamp_us = match parsed.timestamp_us {
                TimestampUs::Number(us) => us,
                TimestampUs::Text(text) => text
                    .parse()
                    .with_context(|| format!("bad Pyth Pro timestampUs {text:?}"))?,
            };
            Ok(ServerMessage::Update {
                timestamp_us,
                feeds: parsed.price_feeds,
            })
        }
        "subscriptionError" | "error" => {
            bail!("Pyth Pro refused the subscription: {}", truncate(text))
        }
        "unsubscribed" => bail!("Pyth Pro ended the subscription: {}", truncate(text)),
        _ => Ok(ServerMessage::Ignored),
    }
}

fn truncate(text: &str) -> &str {
    let end = text
        .char_indices()
        .nth(500)
        .map_or(text.len(), |(index, _)| index);
    &text[..end]
}

/// Takes each feed's tick from the first connection to deliver it. Each
/// connection delivers a feed's ticks in order, so a tick no later than the
/// newest taken for its feed has already been taken (from another
/// connection) and is dropped, which also keeps the archive's ticks in order.
/// One timestamp per feed: bounded however long the recorder runs.
#[derive(Default)]
pub(super) struct Dedupe {
    newest: std::collections::HashMap<u32, i64>,
    pub(super) duplicates: u64,
}

impl Dedupe {
    /// Whether the tick of `feed` at `ts_update_ns` is new.
    pub(super) fn take(&mut self, feed: u32, ts_update_ns: i64) -> bool {
        let newest = self.newest.entry(feed).or_insert(i64::MIN);
        if ts_update_ns > *newest {
            *newest = ts_update_ns;
            true
        } else {
            self.duplicates += 1;
            false
        }
    }
}
