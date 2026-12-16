//! The shared recorder for venues whose events arrive in Sui checkpoints.
//!
//! The Sui sibling of the EVM on-chain recorder in `crate::onchain`. The
//! [`engine`] owns what is the same for every venue: reading every checkpoint
//! in order, one immutable file per market per UTC window (`SEGMENT_SECONDS`),
//! a book snapshot every minute, a restart that re-records the open window
//! into its single segment, the segment spool, and the live stream. A venue
//! plugs in through [`SuiVenue`]: which events it reads, how a checkpoint's
//! events change its book, and how to snapshot or seed that book.
//!
//! What differs from the EVM recorder follows from the chain. A checkpoint is
//! final when a full node serves it, so there is no reorg handling and no
//! proposed channel. A node cannot filter events by type on its side, so the
//! recorder reads every checkpoint and keeps the events a venue's
//! [`EventFilter`] names. And one Move event can carry several of a venue's
//! rows, so a row is named by where it sits inside its event as well as by the
//! event (see [`RowKey`]).
//!
//! The window files, their writer, the spool, the live sink, and the seed
//! types are the EVM recorder's own, used from here rather than copied.

pub(crate) mod engine;
#[cfg(test)]
mod live_tests;
pub(crate) mod run;
pub mod source;
#[cfg(test)]
pub(crate) mod test_chain;
pub(crate) mod windows;

pub(crate) use crate::onchain::{
    DatasetSpec, Datasets, HeldMarkets, MarketKey, RECEIVED_TIMESTAMP_FIELD, Seed, SeedBlock,
};
use anyhow::{Result, bail, ensure};
use apache_avro::types::Value as AvroValue;
use monte_engine::MarketDataUpdate;
use monte_venues::sui::chain::{ChainEvent, CheckpointEvents};
use std::path::Path;

/// The incremental row field holding the sequence number of the row's
/// checkpoint. With [`EVENT_INDEX_FIELD`] and [`EVENT_SUB_INDEX_FIELD`] it is
/// the row's [`RowKey`]; the engine sets all three on every row.
pub(crate) const CHECKPOINT_FIELD: &str = "checkpoint";
/// The incremental row field holding the position of the row's event in its
/// checkpoint, across transactions ([`ChainEvent::event_index`]).
pub(crate) const EVENT_INDEX_FIELD: &str = "eventIndex";
/// The incremental row field holding the row's position among the rows its
/// event unpacked into: 0 for an event that is one row.
pub(crate) const EVENT_SUB_INDEX_FIELD: &str = "eventSubIndex";

/// A checkpoint's sequence number, digest, and timestamp: what a block's
/// number, hash, and timestamp are to the EVM recorder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CheckpointRef {
    pub sequence: u64,
    /// The checkpoint's digest as the node reports it, never a placeholder.
    pub digest: String,
    /// The checkpoint's own time, in nanoseconds: the only venue clock a Sui
    /// event has. The chain reports it in milliseconds, and consecutive
    /// checkpoints may share one.
    pub timestamp_ns: i64,
}

impl CheckpointRef {
    pub(crate) fn of(checkpoint: &CheckpointEvents) -> Result<Self> {
        let timestamp_ns = i64::try_from(checkpoint.timestamp_ms)
            .ok()
            .and_then(|ms| ms.checked_mul(1_000_000));
        let Some(timestamp_ns) = timestamp_ns else {
            bail!(
                "checkpoint {} has a timestamp past the nanosecond range: {} ms",
                checkpoint.sequence,
                checkpoint.timestamp_ms
            );
        };
        Ok(Self {
            sequence: checkpoint.sequence,
            digest: checkpoint.digest.clone(),
            timestamp_ns,
        })
    }
}

/// Which events a venue reads, by Move type.
///
/// A Move event's type keeps the package that first defined it, whichever
/// upgrade emitted it, so a prefix such as `0x…::events::` names every event
/// of a module for good. A type an upgrade adds carries that upgrade's
/// package, and needs a prefix of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EventFilter {
    prefixes: Vec<String>,
}

impl EventFilter {
    /// Events whose type starts with any of `prefixes`.
    pub(crate) fn prefixes(prefixes: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            prefixes: prefixes.into_iter().map(Into::into).collect(),
        }
    }

    pub(crate) fn matches(&self, event_type: &str) -> bool {
        self.prefixes
            .iter()
            .any(|prefix| event_type.starts_with(prefix.as_str()))
    }

    /// Drop the events this filter does not name. Each one kept keeps its
    /// `event_index`, its position in the whole checkpoint.
    pub(crate) fn retain(&self, events: &mut Vec<ChainEvent>) {
        events.retain(|event| self.matches(&event.event_type));
    }
}

/// Where a row sits on the chain, and so in the archive: rows order by it,
/// and no two rows of a venue share one.
///
/// The event index alone does not name a row. One taker order that sweeps
/// several resting orders emits a single event listing every maker fill, and
/// each fill is its own row, so the rows of one event are told apart by
/// `sub_index`, their position inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct RowKey {
    pub checkpoint: u64,
    pub event_index: u64,
    pub sub_index: u32,
}

#[cfg(test)]
impl RowKey {
    /// The key the engine wrote on an archived incremental row. `None` for a
    /// value that is not such a row.
    pub(crate) fn of(row: &AvroValue) -> Option<Self> {
        let AvroValue::Record(fields) = row else {
            return None;
        };
        let long = |wanted: &str| {
            fields.iter().find_map(|(name, value)| match value {
                AvroValue::Long(value) if name == wanted => u64::try_from(*value).ok(),
                _ => None,
            })
        };
        Some(Self {
            checkpoint: long(CHECKPOINT_FIELD)?,
            event_index: long(EVENT_INDEX_FIELD)?,
            sub_index: u32::try_from(long(EVENT_SUB_INDEX_FIELD)?).ok()?,
        })
    }
}

/// One incremental row, with the event it came from.
pub(crate) struct EventRow {
    /// Index into [`SuiVenue::markets`].
    pub market: usize,
    /// The source event's [`ChainEvent::event_index`].
    pub event_index: u64,
    /// The row's position among the rows its event unpacked into, from 0.
    pub sub_index: u32,
    pub row: AvroValue,
}

/// What applying one checkpoint produced.
#[derive(Default)]
pub(crate) struct CheckpointOutput {
    /// Incremental Avro rows in chain order: by event, then by position
    /// inside the event. See [`Self::row`].
    pub rows: Vec<EventRow>,
    /// Auxiliary Avro rows for venue-defined extra streams (e.g. funding),
    /// keyed by `(market_index, dataset_name, row)`. Written into the same
    /// UTC-aligned 15-minute windows as incremental and snapshot streams.
    pub extra_rows: Vec<(usize, &'static str, AvroValue)>,
    /// Normalized updates for the live stream, by market index, in the same
    /// order.
    pub live: Vec<(usize, MarketDataUpdate)>,
}

impl CheckpointOutput {
    /// Add `market`'s row number `sub_index` of those `event` unpacks into.
    ///
    /// An event that is one row passes 0. An event that lists several things,
    /// each a row, passes each one's position in the list, counting across
    /// markets: the third maker fill of a sweep is 2 whichever market's row it
    /// is. The engine refuses a checkpoint whose rows are out of order or
    /// share a key, since a second row under one key would be
    /// indistinguishable from a duplicate of the first.
    pub(crate) fn row(
        &mut self,
        market: usize,
        event: &ChainEvent,
        sub_index: u32,
        row: AvroValue,
    ) {
        self.rows.push(EventRow {
            market,
            event_index: event.event_index,
            sub_index,
            row,
        });
    }

    /// Fail unless the rows are in strictly increasing key order.
    pub(crate) fn check_order(&self, checkpoint: u64) -> Result<()> {
        for pair in self.rows.windows(2) {
            let (earlier, later) = (&pair[0], &pair[1]);
            ensure!(
                (earlier.event_index, earlier.sub_index) < (later.event_index, later.sub_index),
                "checkpoint {checkpoint}: a row of event {} at position {} follows one of event \
                 {} at position {}. Rows must come in chain order, each with its own position \
                 inside its event.",
                later.event_index,
                later.sub_index,
                earlier.event_index,
                earlier.sub_index,
            );
        }
        Ok(())
    }
}

/// The venue-specific half of the pipeline.
pub(crate) trait SuiVenue {
    /// Every market's book at a checkpoint boundary.
    type State;

    /// Exchange name for the live stream and every segment's header.
    fn exchange(&self) -> &'static str;
    fn market_type(&self) -> &'static str;
    /// The incremental schema must declare, as `long`s, [`CHECKPOINT_FIELD`],
    /// [`EVENT_INDEX_FIELD`], and [`EVENT_SUB_INDEX_FIELD`], and a nullable
    /// `long` [`RECEIVED_TIMESTAMP_FIELD`]. The engine sets all four on every
    /// row, so a venue leaves them out of the rows it builds.
    fn datasets(&self) -> Datasets;
    /// Additional market-scoped windowed streams (e.g. funding) written in the
    /// same UTC-aligned windows and announced to the segment spool.
    fn extra_datasets(&self) -> Vec<DatasetSpec> {
        Vec::new()
    }
    /// The recorded markets, fixed for the run.
    fn markets(&self) -> &[MarketKey];
    /// The events [`Self::apply_checkpoint`] is given.
    fn event_filter(&self) -> EventFilter;

    /// A book with no resting orders, used when there is nothing to recover.
    fn empty_state(&self) -> Self::State;

    /// Recover the book, and say which checkpoint it is valid as of: a
    /// [`SeedBlock::At`] holds a checkpoint sequence number here.
    ///
    /// `at` is the checkpoint to recover as of, for a bounded backfill; `None`
    /// asks for the latest the venue can reach, which is how live recording
    /// resumes. A venue recovers from the chain if it can read its book
    /// there as of a checkpoint, else from its own archive under `root`: the
    /// newest snapshot at or before the target. `None` when there is nothing
    /// to recover, and recording starts empty.
    async fn seed(
        &self,
        root: &Path,
        at: Option<&CheckpointRef>,
    ) -> Result<Option<Seed<Self::State>>>;

    /// Apply one checkpoint's events, in chain order, to the book.
    ///
    /// Called for every checkpoint in sequence, including one with none of
    /// the venue's events (`events` is then empty), so a venue that acts on
    /// time alone needs no schedule. A market in `held` must be left as it
    /// is, with no rows or live updates: its book already holds this
    /// checkpoint. Every other market's events apply as usual.
    fn apply_checkpoint(
        &mut self,
        state: &mut Self::State,
        checkpoint: &CheckpointRef,
        events: &[ChainEvent],
        held: &HeldMarkets,
    ) -> Result<CheckpointOutput>;

    /// Archive snapshot row of `market`'s book after checkpoint `at`, stamped
    /// `timestamp_ns`. The row should record `at`'s sequence number and
    /// digest, which is what [`Self::seed`] resumes from. `None` declines the
    /// snapshot.
    fn snapshot(
        &self,
        state: &Self::State,
        market: usize,
        at: &CheckpointRef,
        timestamp_ns: i64,
    ) -> Result<Option<AvroValue>>;

    /// Live-feed snapshot of `market`'s book, if the venue publishes one.
    fn live_snapshot(
        &self,
        state: &Self::State,
        market: usize,
        timestamp_ns: i64,
    ) -> Option<MarketDataUpdate>;

    /// Compare the book with the chain after checkpoint `at` and repair
    /// drift. Called once per window, but not while any market is held (see
    /// [`HeldMarkets`]), whose book is ahead of `at`; the default does
    /// nothing.
    async fn verify(&self, _state: &mut Self::State, _at: &CheckpointRef) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(event_type: &str, event_index: u64) -> ChainEvent {
        ChainEvent {
            transaction_digest: "tx".into(),
            transaction_index: 0,
            event_index,
            event_type: event_type.into(),
            contents: Vec::new(),
        }
    }

    #[test]
    fn a_filter_keeps_the_named_events_with_their_checkpoint_positions() {
        let filter = EventFilter::prefixes(["0xa::events::", "0xb::perps::Filled"]);
        let mut events = vec![
            event("0xa::events::Posted", 0),
            event("0x2::coin::CoinCreated<0x2::sui::SUI>", 1),
            event("0xb::perps::Filled<0xc::usdc::USDC>", 2),
            event("0xb::perps::Canceled", 3),
            event("0xa::events_v2::Posted", 4),
        ];
        filter.retain(&mut events);
        let kept: Vec<_> = events.iter().map(|event| event.event_index).collect();
        assert_eq!(kept, [0, 2]);
        assert!(!EventFilter::default().matches("0xa::events::Posted"));
    }

    fn output(keys: &[(u64, u32)]) -> CheckpointOutput {
        let mut output = CheckpointOutput::default();
        for (event_index, sub_index) in keys {
            output.row(
                0,
                &event("0xa::events::Filled", *event_index),
                *sub_index,
                AvroValue::Null,
            );
        }
        output
    }

    #[test]
    fn rows_must_come_in_chain_order_without_sharing_a_key() {
        output(&[(3, 0), (3, 1), (3, 2), (7, 0)])
            .check_order(9)
            .unwrap();
        for bad in [
            &[(3, 0), (3, 0)][..],
            &[(3, 1), (3, 0)][..],
            &[(7, 0), (3, 0)][..],
        ] {
            let error = output(bad).check_order(9).unwrap_err().to_string();
            assert!(error.contains("checkpoint 9"), "{error}");
        }
    }

    #[test]
    fn a_row_key_orders_by_checkpoint_then_event_then_position() {
        let row = |checkpoint: i64, event_index: i64, sub_index: i64| {
            AvroValue::Record(vec![
                ("price".into(), AvroValue::Long(1)),
                (CHECKPOINT_FIELD.into(), AvroValue::Long(checkpoint)),
                (EVENT_INDEX_FIELD.into(), AvroValue::Long(event_index)),
                (EVENT_SUB_INDEX_FIELD.into(), AvroValue::Long(sub_index)),
            ])
        };
        let mut keys: Vec<_> = [row(5, 0, 0), row(4, 9, 1), row(4, 9, 0), row(4, 2, 7)]
            .iter()
            .map(|row| RowKey::of(row).unwrap())
            .collect();
        keys.sort();
        let ordered: Vec<_> = keys
            .iter()
            .map(|key| (key.checkpoint, key.event_index, key.sub_index))
            .collect();
        assert_eq!(ordered, [(4, 2, 7), (4, 9, 0), (4, 9, 1), (5, 0, 0)]);
        assert_eq!(RowKey::of(&AvroValue::Long(1)), None);
        assert_eq!(
            RowKey::of(&AvroValue::Record(vec![(
                CHECKPOINT_FIELD.into(),
                AvroValue::Long(4)
            )])),
            None
        );
    }
}
