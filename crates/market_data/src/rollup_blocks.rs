//! A rollup's block lifecycle as [`BlockEvent`]s: blocks from `receivedBlocks`
//! (before execution, where the node serves it) or `newHeads` are proposed,
//! and the `finalized` head is polled.
use crate::evm_rpc::{EvmRpcClient, NewHeadsWebSocket, parse_hex_u64};
use crate::monad_blocks::{BlockEvent, CommitState, MonadHead};
use anyhow::{Context, Result, anyhow};
use futures_util::{FutureExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};
use std::collections::VecDeque;
use std::time::Duration;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

const FINALIZED_POLL_INTERVAL: Duration = Duration::from_millis(500);
const MAX_RECONNECT_DELAY: Duration = Duration::from_secs(30);
/// Some RPCs accept `receivedBlocks` but never serve a block on it.
const RECEIVED_BLOCKS_SILENCE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockSubscription {
    ReceivedBlocks,
    NewHeads,
}

impl BlockSubscription {
    fn params(self) -> JsonValue {
        match self {
            Self::ReceivedBlocks => json!(["receivedBlocks"]),
            Self::NewHeads => json!(["newHeads"]),
        }
    }
}

/// One `eth_subscription` frame, parsed without a `serde_json::Value` tree.
#[derive(Deserialize)]
pub(crate) struct Frame<'a, R> {
    #[serde(borrow)]
    params: Option<FrameParams<'a, R>>,
}

#[derive(Deserialize)]
struct FrameParams<'a, R> {
    subscription: &'a str,
    result: R,
}

impl<'a, R: Deserialize<'a>> Frame<'a, R> {
    /// The result of a frame for `subscription`; `None` for any other frame.
    pub(crate) fn parse(text: &'a str, subscription: &str) -> Result<Option<R>> {
        let frame: Self = serde_json::from_str(text)
            .with_context(|| format!("invalid websocket message: {text}"))?;
        Ok(frame
            .params
            .filter(|params| params.subscription == subscription)
            .map(|params| params.result))
    }
}

/// A `receivedBlocks` item, or a notice such as `lagged` (with `type`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReceivedItem<'a> {
    #[serde(rename = "type", borrow)]
    pub kind: Option<&'a str>,
    #[serde(borrow)]
    pub execution_payload: Option<Payload<'a>>,
}

/// Some payload versions nest the block fields (`payloadInner`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Payload<'a> {
    #[serde(borrow)]
    payload_inner: Option<Box<Payload<'a>>>,
    pub block_number: Option<&'a str>,
    pub block_hash: Option<&'a str>,
    pub parent_hash: Option<&'a str>,
    pub timestamp: Option<&'a str>,
    pub logs_bloom: Option<&'a str>,
    #[serde(borrow)]
    pub transactions: Option<Vec<&'a str>>,
}

impl Payload<'_> {
    pub(crate) fn block(&self) -> Option<&Self> {
        match (&self.block_number, &self.payload_inner) {
            (Some(_), _) => Some(self),
            (None, Some(inner)) => inner.block(),
            (None, None) => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewHead<'a> {
    number: &'a str,
    hash: &'a str,
    parent_hash: &'a str,
    timestamp: &'a str,
    logs_bloom: Option<&'a str>,
}

/// `None` for other frames, including `lagged` notices.
fn parse_head(
    text: &str,
    subscription: &str,
    blocks_from: BlockSubscription,
) -> Result<Option<MonadHead>> {
    let missing = |name: &str| anyhow!("block without {name}: {text}");
    let head = match blocks_from {
        BlockSubscription::NewHeads => {
            let Some(head) = Frame::<NewHead>::parse(text, subscription)? else {
                return Ok(None);
            };
            head
        }
        BlockSubscription::ReceivedBlocks => {
            let Some(item) = Frame::<ReceivedItem>::parse(text, subscription)? else {
                return Ok(None);
            };
            if item.kind.is_some() {
                return Ok(None);
            }
            let block = item
                .execution_payload
                .as_ref()
                .and_then(Payload::block)
                .with_context(|| format!("receivedBlocks item without a payload: {text}"))?;
            NewHead {
                number: block.block_number.ok_or_else(|| missing("blockNumber"))?,
                hash: block.block_hash.ok_or_else(|| missing("blockHash"))?,
                parent_hash: block.parent_hash.ok_or_else(|| missing("parentHash"))?,
                timestamp: block.timestamp.ok_or_else(|| missing("timestamp"))?,
                logs_bloom: block.logs_bloom,
            }
        }
    };
    Ok(Some(MonadHead {
        number: parse_hex_u64(head.number)?,
        block_id: head.hash.to_owned(),
        hash: head.hash.to_owned(),
        parent_hash: head.parent_hash.to_owned(),
        timestamp_s: parse_hex_u64(head.timestamp)?,
        state: CommitState::Proposed,
        logs_bloom: head.logs_bloom.map(str::to_owned),
    }))
}

#[derive(Default)]
struct Lifecycle {
    finalized: Option<MonadHead>,
}

impl Lifecycle {
    /// The speculator drops repeats and competing blocks; only proposals the
    /// finalized head has passed are dropped here.
    fn observe_proposed(&self, head: MonadHead) -> Option<BlockEvent> {
        let passed = self.finalized.as_ref().is_some_and(|finalized| head.number <= finalized.number);
        (!passed).then_some(BlockEvent::Proposed(head))
    }

    fn observe_finalized(&mut self, number: u64, hash: String) -> Option<BlockEvent> {
        if self.finalized.as_ref().is_some_and(|finalized| number <= finalized.number) {
            return None;
        }
        let head = MonadHead {
            number,
            block_id: String::new(),
            hash,
            parent_hash: String::new(),
            timestamp_s: 0,
            state: CommitState::Finalized,
            logs_bloom: None,
        };
        self.finalized = Some(head.clone());
        Some(BlockEvent::Finalized(head))
    }
}

enum Source {
    Disconnected,
    Subscribed {
        socket: Box<NewHeadsWebSocket>,
        subscription: String,
    },
    Polling,
}

pub struct RollupBlockTracker {
    rpc: EvmRpcClient,
    label: &'static str,
    blocks_from: BlockSubscription,
    source: Source,
    lifecycle: Lifecycle,
    pending: VecDeque<BlockEvent>,
    next_poll: Instant,
    reconnect_delay: Duration,
    subscribed_at: Instant,
    /// Whether `receivedBlocks` has delivered a block since startup.
    delivered: bool,
}

impl RollupBlockTracker {
    pub fn new(rpc: EvmRpcClient, label: &'static str) -> Self {
        let source = match rpc.has_websocket() {
            true => Source::Disconnected,
            false => Source::Polling,
        };
        Self {
            rpc,
            label,
            blocks_from: BlockSubscription::ReceivedBlocks,
            source,
            lifecycle: Lifecycle::default(),
            pending: VecDeque::new(),
            next_poll: Instant::now(),
            reconnect_delay: Duration::from_secs(1),
            subscribed_at: Instant::now(),
            delivered: false,
        }
    }

    pub fn finalized(&self) -> Option<&MonadHead> {
        self.lifecycle.finalized.as_ref()
    }

    pub async fn finalized_after(&mut self, after: u64) -> Result<u64> {
        loop {
            if let Some(head) = self.finalized()
                && head.number > after
            {
                while self.take_ready_event()?.is_some() {}
                return Ok(self.finalized().expect("finalized above").number);
            }
            self.next_event().await?;
        }
    }

    /// Cancel-safe.
    pub async fn next_event(&mut self) -> Result<BlockEvent> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Ok(event);
            }
            if matches!(self.source, Source::Disconnected) {
                self.connect().await?;
                continue;
            }
            let poll_at = self.next_poll;
            let message = match &mut self.source {
                Source::Subscribed { socket, .. } => {
                    tokio::select! {
                        message = socket.next() => Some(message),
                        () = tokio::time::sleep_until(poll_at) => None,
                    }
                }
                _ => {
                    tokio::time::sleep_until(poll_at).await;
                    None
                }
            };
            match message {
                Some(message) => self.apply_message(message)?,
                None => self.poll_finalized().await?,
            }
        }
    }

    pub fn ready_events(&mut self) -> Result<Vec<BlockEvent>> {
        let mut events = Vec::new();
        while let Some(event) = self.take_ready_event()? {
            events.push(event);
        }
        Ok(events)
    }

    fn take_ready_event(&mut self) -> Result<Option<BlockEvent>> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Ok(Some(event));
            }
            let Source::Subscribed { socket, .. } = &mut self.source else {
                return Ok(None);
            };
            let Some(message) = socket.next().now_or_never() else {
                return Ok(None);
            };
            self.apply_message(message)?;
        }
    }

    async fn poll_finalized(&mut self) -> Result<()> {
        // Drain queued blocks before calling the subscription silent.
        while let Source::Subscribed { socket, .. } = &mut self.source
            && let Some(message) = socket.next().now_or_never()
        {
            self.apply_message(message)?;
        }
        if self.blocks_from == BlockSubscription::ReceivedBlocks
            && matches!(self.source, Source::Subscribed { .. })
            && !self.delivered
            && self.subscribed_at.elapsed() > RECEIVED_BLOCKS_SILENCE
        {
            eprintln!(
                "{}: receivedBlocks sent nothing for {RECEIVED_BLOCKS_SILENCE:?}; using newHeads",
                self.label
            );
            self.blocks_from = BlockSubscription::NewHeads;
            self.source = Source::Disconnected;
        }
        let (number, hash) = self.rpc.finalized_head().await?;
        self.next_poll = Instant::now() + FINALIZED_POLL_INTERVAL;
        self.pending.extend(self.lifecycle.observe_finalized(number, hash));
        Ok(())
    }

    fn apply_message(
        &mut self,
        message: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
    ) -> Result<()> {
        let Source::Subscribed { subscription, .. } = &self.source else {
            return Ok(());
        };
        let lost = match message {
            Some(Ok(Message::Text(text))) => {
                if let Some(head) = parse_head(&text, subscription, self.blocks_from)? {
                    self.reconnect_delay = Duration::from_secs(1);
                    self.delivered = true;
                    self.pending.extend(self.lifecycle.observe_proposed(head));
                }
                None
            }
            Some(Ok(Message::Close(frame))) => Some(anyhow!("closed: {frame:?}")),
            Some(Ok(_)) => None,
            Some(Err(error)) => Some(error.into()),
            None => Some(anyhow!("stream ended")),
        };
        if let Some(error) = lost {
            eprintln!("{}: {:?} websocket lost: {error:#}", self.label, self.blocks_from);
            self.source = Source::Disconnected;
        }
        Ok(())
    }

    async fn connect(&mut self) -> Result<()> {
        match self.rpc.subscribe(self.blocks_from.params()).await {
            Ok((socket, subscription)) => {
                eprintln!("{}: subscribed to {:?}", self.label, self.blocks_from);
                self.subscribed_at = Instant::now();
                self.source = Source::Subscribed {
                    socket: Box::new(socket),
                    subscription,
                };
            }
            Err(error)
                if self.blocks_from == BlockSubscription::ReceivedBlocks
                    && format!("{error:#}").contains("eth_subscribe failed") =>
            {
                eprintln!(
                    "{}: receivedBlocks unavailable ({error:#}); using newHeads",
                    self.label
                );
                self.blocks_from = BlockSubscription::NewHeads;
            }
            Err(error) if format!("{error:#}").contains("eth_subscribe failed") => {
                eprintln!(
                    "{}: newHeads unavailable ({error:#}); polling the finalized block",
                    self.label
                );
                self.source = Source::Polling;
            }
            Err(error) => {
                eprintln!(
                    "{}: websocket connect failed: {error:#}; retrying in {:?}",
                    self.label, self.reconnect_delay
                );
                tokio::time::sleep(self.reconnect_delay).await;
                self.reconnect_delay = (self.reconnect_delay * 2).min(MAX_RECONNECT_DELAY);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "rollup_blocks_tests.rs"]
mod tests;
