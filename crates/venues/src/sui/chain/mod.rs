//! Read-only access to finalized Sui data over sui.rpc.v2.
pub mod objects;
pub mod retry;

use sui_rpc::{Client, proto::sui::rpc::v2::*};
use sui_sdk_types::Address;
use tonic::{Status, Streaming};

pub type Checkpoints = Streaming<SubscribeCheckpointsResponse>;

#[derive(Debug)]
pub enum FeedError {
    NotYetAvailable,
    Rpc(Status),
    /// The node answered without a field the read mask asked for.
    Missing(&'static str),
    /// The endpoint URL could not be used.
    Endpoint(String),
}

impl std::fmt::Display for FeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotYetAvailable => f.write_str("executed-finality feed is not yet available"),
            Self::Rpc(status) => write!(f, "Sui gRPC error: {status}"),
            Self::Missing(field) => write!(f, "Sui gRPC response is missing {field}"),
            Self::Endpoint(reason) => write!(f, "invalid Sui gRPC endpoint: {reason}"),
        }
    }
}

impl std::error::Error for FeedError {}

impl From<Status> for FeedError {
    fn from(status: Status) -> Self {
        Self::Rpc(status)
    }
}

impl FeedError {
    /// Whether the same request can succeed moments later: the node is
    /// throttling (`ResourceExhausted`, or HTTP 429, which tonic reports as
    /// `Unavailable`) or briefly unreachable. Anything else, such as a
    /// checkpoint the node has pruned, fails the same way every time.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Rpc(status) => matches!(
                status.code(),
                tonic::Code::Unavailable | tonic::Code::ResourceExhausted
            ),
            Self::NotYetAvailable | Self::Missing(_) | Self::Endpoint(_) => false,
        }
    }
}

/// One Move event with its position in a checkpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainEvent {
    pub transaction_digest: String,
    /// The transaction's position within the checkpoint.
    pub transaction_index: u64,
    /// The event's position within the checkpoint, across all transactions.
    pub event_index: u64,
    /// The full Move type, such as `0x2::coin::CoinCreated<0x2::sui::SUI>`.
    pub event_type: String,
    /// The event's BCS bytes.
    pub contents: Vec<u8>,
}

/// A finalized checkpoint's events, in execution order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointEvents {
    pub sequence: u64,
    /// The checkpoint's digest, which names it as a block hash names a block.
    pub digest: String,
    /// The checkpoint's own time: every event in it shares this clock.
    pub timestamp_ms: u64,
    pub events: Vec<ChainEvent>,
}

/// The fields [`CheckpointEvents`] is built from, and nothing else: the JSON
/// rendering of each event is several times its BCS and is not read.
fn bcs_event_mask() -> prost_types::FieldMask {
    prost_types::FieldMask {
        paths: [
            "sequence_number",
            "digest",
            "summary.timestamp",
            "transactions.digest",
            "transactions.events.events.event_type",
            "transactions.events.events.contents",
        ]
        .map(str::to_owned)
        .to_vec(),
    }
}

impl TryFrom<Checkpoint> for CheckpointEvents {
    type Error = FeedError;

    fn try_from(checkpoint: Checkpoint) -> Result<Self, FeedError> {
        let sequence = checkpoint
            .sequence_number
            .ok_or(FeedError::Missing("sequence_number"))?;
        let digest = checkpoint.digest.ok_or(FeedError::Missing("digest"))?;
        let timestamp = checkpoint
            .summary
            .and_then(|summary| summary.timestamp)
            .ok_or(FeedError::Missing("summary.timestamp"))?;
        let seconds = u64::try_from(timestamp.seconds)
            .map_err(|_| FeedError::Missing("a timestamp after 1970"))?;
        let subsec_ms = u64::try_from(timestamp.nanos / 1_000_000).unwrap_or(0);
        let timestamp_ms = seconds
            .checked_mul(1_000)
            .and_then(|ms| ms.checked_add(subsec_ms))
            .ok_or(FeedError::Missing("a timestamp within u64 milliseconds"))?;
        let mut events = Vec::new();
        for (transaction_index, transaction) in checkpoint.transactions.into_iter().enumerate() {
            let Some(transaction_events) = transaction.events else {
                continue;
            };
            let digest = transaction
                .digest
                .ok_or(FeedError::Missing("transactions.digest"))?;
            for event in transaction_events.events {
                events.push(ChainEvent {
                    transaction_digest: digest.clone(),
                    transaction_index: transaction_index as u64,
                    event_index: events.len() as u64,
                    event_type: event.event_type.ok_or(FeedError::Missing("event_type"))?,
                    contents: event
                        .contents
                        .and_then(|bcs| bcs.value)
                        .ok_or(FeedError::Missing("event contents"))?
                        .into(),
                });
            }
        }
        Ok(Self {
            sequence,
            digest,
            timestamp_ms,
            events,
        })
    }
}

pub trait FeedSource {
    fn subscribe(&mut self) -> impl Future<Output = Result<Checkpoints, FeedError>> + Send;
}

#[derive(Clone)]
pub struct CheckpointFeed(Client);

impl FeedSource for CheckpointFeed {
    async fn subscribe(&mut self) -> Result<Checkpoints, FeedError> {
        let mut req = SubscribeCheckpointsRequest::default();
        req.read_mask = Some(bcs_event_mask());
        self.0
            .subscription_client()
            .subscribe_checkpoints(req)
            .await
            .map(tonic::Response::into_inner)
            .map_err(FeedError::Rpc)
    }
}

/// The largest checkpoint message a feed accepts. tonic's default of 4 MiB is
/// a size one busy checkpoint's events can pass, and a reader that refuses a
/// checkpoint can never get past it.
const MAX_CHECKPOINT_BYTES: usize = 64 * 1024 * 1024;

/// A subscription's checkpoints as [`CheckpointEvents`], in the order the
/// node sends them.
pub struct EventStream(Checkpoints);

impl EventStream {
    /// Read `checkpoints`, which must come from a subscription whose read
    /// mask covers every field of [`CheckpointEvents`], as
    /// [`CheckpointFeed`]'s does.
    pub fn new(checkpoints: Checkpoints) -> Self {
        Self(checkpoints)
    }

    /// The next checkpoint, or `None` once the node ends the stream. A frame
    /// that only advances the cursor carries no checkpoint and is skipped.
    pub async fn next(&mut self) -> Result<Option<CheckpointEvents>, FeedError> {
        while let Some(frame) = self.0.message().await? {
            if let Some(checkpoint) = frame.checkpoint {
                return checkpoint.try_into().map(Some);
            }
        }
        Ok(None)
    }
}

/// The fields `checkpoint` returns, for a caller that reads an event's type
/// or its JSON rendering. Several times the size of [`bcs_event_mask`]'s.
fn event_mask() -> prost_types::FieldMask {
    prost_types::FieldMask {
        paths: [
            "sequence_number",
            "digest",
            "summary.timestamp",
            "transactions.digest",
            "transactions.events",
        ]
        .map(str::to_owned)
        .to_vec(),
    }
}

impl CheckpointFeed {
    /// A feed over a Sui full node's gRPC endpoint, such as
    /// `https://fullnode.mainnet.sui.io:443`. Connects on first use; a clone
    /// shares the connection.
    pub fn connect(endpoint: &str) -> Result<Self, FeedError> {
        Client::new(endpoint)
            .map(|client| Self(client.with_max_decoding_message_size(MAX_CHECKPOINT_BYTES)))
            .map_err(|err| FeedError::Endpoint(err.to_string()))
    }

    pub async fn checkpoint(&mut self, sequence: u64) -> Result<Checkpoint, Status> {
        let mut req = GetCheckpointRequest::by_sequence_number(sequence);
        req.read_mask = Some(event_mask());
        self.0
            .ledger_client()
            .get_checkpoint(req)
            .await?
            .into_inner()
            .checkpoint
            .ok_or_else(|| Status::data_loss("missing checkpoint"))
    }

    /// Every event of one finalized checkpoint, as BCS.
    pub async fn events(&mut self, sequence: u64) -> Result<CheckpointEvents, FeedError> {
        let mut req = GetCheckpointRequest::by_sequence_number(sequence);
        req.read_mask = Some(bcs_event_mask());
        self.0
            .ledger_client()
            .get_checkpoint(req)
            .await?
            .into_inner()
            .checkpoint
            .ok_or(FeedError::Missing("checkpoint"))?
            .try_into()
    }

    /// The newest checkpoint the node has finalized.
    pub async fn latest_sequence(&mut self) -> Result<u64, FeedError> {
        let mut req = GetCheckpointRequest::latest();
        req.read_mask = Some(prost_types::FieldMask {
            paths: vec!["sequence_number".to_owned()],
        });
        self.0
            .ledger_client()
            .get_checkpoint(req)
            .await?
            .into_inner()
            .checkpoint
            .and_then(|checkpoint| checkpoint.sequence_number)
            .ok_or(FeedError::Missing("sequence_number"))
    }

    pub async fn object(&mut self, id: Address) -> Result<Object, Status> {
        let mut req = GetObjectRequest::new(&id);
        req.read_mask = Some(prost_types::FieldMask {
            paths: ["object_id", "version", "object_type", "contents"]
                .map(str::to_owned)
                .to_vec(),
        });
        self.0
            .ledger_client()
            .get_object(req)
            .await?
            .into_inner()
            .object
            .ok_or_else(|| Status::data_loss("missing object"))
    }
}

/// Connection settings for Aftermath's upcoming pre-checkpoint executed-finality
/// streaming API (wrapping Mysten executed-finality streaming, MystenLabs/sui#28794).
#[derive(Clone, PartialEq, Eq)]
pub struct AftermathStreamConfig {
    /// Aftermath executed-finality gRPC / stream endpoint URL.
    pub endpoint: String,
    /// Optional API key sent when authenticating to Aftermath's stream gateway.
    pub api_key: Option<String>,
}

impl std::fmt::Debug for AftermathStreamConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AftermathStreamConfig")
            .field("endpoint", &self.endpoint)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Which Sui event-stream transport a live consumer subscribes to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SuiFeedMode {
    /// Finalized checkpoints from a Sui full node (`sui.rpc.v2` `SubscribeCheckpoints`).
    #[default]
    Finalized,
    /// Pre-checkpoint executed-finality stream via Aftermath's upcoming streaming API.
    Executed,
}

/// Aftermath will expose an API wrapping Mysten executed-finality streaming
/// (MystenLabs/sui#28794). Never connect directly to validators.
///
/// Once Aftermath releases the streaming API, [`Self::subscribe`] will connect
/// to `config.endpoint` and yield executed frames through the same
/// [`FeedSource`] interface used by [`CheckpointFeed`] and
/// `GrpcCheckpointSource`.
#[derive(Clone, Debug, Default)]
pub struct AftermathExecutedFeed {
    config: Option<AftermathStreamConfig>,
}

impl AftermathExecutedFeed {
    /// Configure an executed-finality stream client targeting Aftermath's
    /// upcoming streaming gateway. Validates the endpoint URL immediately;
    /// [`FeedSource::subscribe`] returns [`FeedError::NotYetAvailable`] until
    /// the streaming API is released.
    pub fn connect(config: AftermathStreamConfig) -> Result<Self, FeedError> {
        let trimmed = config.endpoint.trim();
        if trimmed.is_empty()
            || !(trimmed.starts_with("http://")
                || trimmed.starts_with("https://")
                || trimmed.starts_with("ws://")
                || trimmed.starts_with("wss://"))
        {
            return Err(FeedError::Endpoint(format!(
                "AftermathExecutedFeed endpoint must be an http(s):// or ws(s):// URL, got {trimmed:?}"
            )));
        }
        Ok(Self {
            config: Some(AftermathStreamConfig {
                endpoint: trimmed.to_owned(),
                api_key: config.api_key,
            }),
        })
    }

    pub fn config(&self) -> Option<&AftermathStreamConfig> {
        self.config.as_ref()
    }
}

impl FeedSource for AftermathExecutedFeed {
    async fn subscribe(&mut self) -> Result<Checkpoints, FeedError> {
        Err(FeedError::NotYetAvailable)
    }
}

/// Unified Sui live event subscription supporting both finalized gRPC v2
/// checkpoints (active today) and Aftermath's executed-finality stream (coming
/// soon) behind one [`FeedSource`] abstraction.
#[derive(Clone)]
pub enum SuiLiveFeed {
    Finalized(CheckpointFeed),
    Executed(AftermathExecutedFeed),
}

impl SuiLiveFeed {
    pub fn mode(&self) -> SuiFeedMode {
        match self {
            Self::Finalized(_) => SuiFeedMode::Finalized,
            Self::Executed(_) => SuiFeedMode::Executed,
        }
    }
}

impl FeedSource for SuiLiveFeed {
    async fn subscribe(&mut self) -> Result<Checkpoints, FeedError> {
        match self {
            Self::Finalized(feed) => feed.subscribe().await,
            Self::Executed(feed) => feed.subscribe().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pending_transport_does_not_attempt_a_connection() {
        assert!(matches!(
            AftermathExecutedFeed::default().subscribe().await,
            Err(FeedError::NotYetAvailable)
        ));
        let configured = AftermathExecutedFeed::connect(AftermathStreamConfig {
            endpoint: "https://stream.aftermath.finance".to_owned(),
            api_key: Some("secret-key".to_owned()),
        })
        .unwrap();
        let debug = format!("{configured:?}");
        assert!(!debug.contains("secret-key"));
        assert!(debug.contains("<redacted>"));
        let mut live = SuiLiveFeed::Executed(configured);
        assert_eq!(live.mode(), SuiFeedMode::Executed);
        assert!(matches!(
            live.subscribe().await,
            Err(FeedError::NotYetAvailable)
        ));
    }

    fn event(event_type: &str, contents: &[u8]) -> Event {
        let mut bcs = Bcs::default();
        bcs.value = Some(contents.to_vec().into());
        let mut event = Event::default();
        event.event_type = Some(event_type.to_owned());
        event.contents = Some(bcs);
        event
    }

    fn transaction(digest: &str, events: Vec<Event>) -> ExecutedTransaction {
        let mut transaction_events = TransactionEvents::default();
        transaction_events.events = events;
        let mut transaction = ExecutedTransaction::default();
        transaction.digest = Some(digest.to_owned());
        transaction.events = Some(transaction_events);
        transaction
    }

    /// A checkpoint as the narrow mask returns it: two transactions with
    /// events around one with none.
    fn checkpoint() -> Checkpoint {
        let mut summary = CheckpointSummary::default();
        summary.timestamp = Some(prost_types::Timestamp {
            seconds: 1_700_000_000,
            nanos: 250_000_000,
        });
        let mut quiet = ExecutedTransaction::default();
        quiet.digest = Some("tx-quiet".to_owned());
        let mut checkpoint = Checkpoint::default();
        checkpoint.sequence_number = Some(42);
        checkpoint.digest = Some("checkpoint-digest".to_owned());
        checkpoint.summary = Some(summary);
        checkpoint.transactions = vec![
            transaction(
                "tx-a",
                vec![event("0x1::m::A", &[1]), event("0x1::m::B", &[2])],
            ),
            quiet,
            transaction("tx-c", vec![event("0x1::m::C", &[3])]),
        ];
        checkpoint
    }

    #[test]
    fn a_checkpoint_keeps_its_digest_and_numbers_events_across_transactions() {
        let events = CheckpointEvents::try_from(checkpoint()).unwrap();
        assert_eq!(events.sequence, 42);
        assert_eq!(events.digest, "checkpoint-digest");
        assert_eq!(events.timestamp_ms, 1_700_000_000_250);
        let positions: Vec<_> = events
            .events
            .iter()
            .map(|event| {
                (
                    event.transaction_digest.as_str(),
                    event.transaction_index,
                    event.event_index,
                    event.event_type.as_str(),
                    event.contents.as_slice(),
                )
            })
            .collect();
        assert_eq!(
            positions,
            [
                ("tx-a", 0, 0, "0x1::m::A", &[1u8][..]),
                ("tx-a", 0, 1, "0x1::m::B", &[2][..]),
                ("tx-c", 2, 2, "0x1::m::C", &[3][..]),
            ]
        );
    }

    #[test]
    fn a_checkpoint_without_its_digest_is_refused() {
        let mut checkpoint = checkpoint();
        checkpoint.digest = None;
        assert!(matches!(
            CheckpointEvents::try_from(checkpoint),
            Err(FeedError::Missing("digest"))
        ));
    }

    #[test]
    fn a_checkpoint_with_overflowing_timestamp_is_refused() {
        let mut checkpoint = checkpoint();
        checkpoint.summary.as_mut().unwrap().timestamp = Some(prost_types::Timestamp {
            seconds: i64::MAX,
            nanos: 0,
        });
        assert!(matches!(
            CheckpointEvents::try_from(checkpoint),
            Err(FeedError::Missing("a timestamp within u64 milliseconds"))
        ));
    }

    #[test]
    fn a_checkpoint_with_negative_timestamp_is_refused() {
        let mut checkpoint = checkpoint();
        checkpoint.summary.as_mut().unwrap().timestamp = Some(prost_types::Timestamp {
            seconds: -1,
            nanos: 0,
        });
        assert!(matches!(
            CheckpointEvents::try_from(checkpoint),
            Err(FeedError::Missing("a timestamp after 1970"))
        ));
    }

    /// The subscription and the backfill read the same narrow mask, which
    /// leaves out each event's JSON rendering.
    #[test]
    fn the_narrow_mask_asks_for_bcs_events_and_the_digest_only() {
        assert_eq!(
            bcs_event_mask().paths,
            [
                "sequence_number",
                "digest",
                "summary.timestamp",
                "transactions.digest",
                "transactions.events.events.event_type",
                "transactions.events.events.contents",
            ]
        );
    }
}
