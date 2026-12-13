//! Order-by-order KURU2 replay, on the shared on-chain replay skeleton.
use super::book::Kuru2Book;
use super::store::ROOT_DIR;
use super::store::{
    StoredEvent, StoredSnapshot, from_stored_event, incremental_partition_root,
    newest_snapshot_at_or_before,
};
use crate::replay::continuation::ReplayContinuation;
use crate::replay::onchain::{OnchainReplay, Seeded, load_packets};
use crate::replay::recorded_markets::{RecordedMarket, recorded_market};
use crate::replay::segments::Segments;
use monte_core::{InstrumentId, Timestamp};
use monte_engine::{MarketDataPacket, MarketDataUpdate};
use monte_venues::kuru2::definition::MarketDefinition;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

#[cfg(feature = "profiling")]
use crate::replay::HistoricalReplayProfile;

/// One configured market, ready to replay.
struct Kuru2Replay {
    market: super::Kuru2Market,
    address: String,
}

impl OnchainReplay for Kuru2Replay {
    type Row = StoredEvent;
    type Snapshot = StoredSnapshot;
    type Book = Kuru2Book;
    /// Block, transaction, log, then the record's index within its log.
    type Position = (u64, u64, u64, u32);
    type Log = (i64, i64, i64);

    const VENUE: &'static str = "KURU2";

    fn incremental_root(&self, root: &Path) -> PathBuf {
        incremental_partition_root(root, &self.address)
    }

    fn read_rows<'s>(&self, segments: &'s mut Segments, path: &Path) -> Result<&'s [StoredEvent]> {
        segments.rows(path).context("invalid Kuru2MarketEvent")
    }

    fn newest_snapshot(&self, root: &Path, target_ns: i64) -> Result<Option<StoredSnapshot>> {
        newest_snapshot_at_or_before(root, &self.address, target_ns)
    }

    fn seed(&self, snapshot: StoredSnapshot) -> Result<Seeded<Kuru2Book, Self::Position>> {
        let book = Kuru2Book::from_snapshot(self.market.clone(), &snapshot)?;
        let update = MarketDataUpdate::kuru2_order_book_snapshot(
            book.book_snapshot(snapshot.snapshot_timestamp_ns as u64),
        );
        Ok(Seeded {
            book,
            snapshot: update,
            timestamp_ns: snapshot.snapshot_timestamp_ns,
            // The snapshot reflects every record through its block.
            position: (
                u64::try_from(snapshot.block_number)?,
                u64::MAX,
                u64::MAX,
                u32::MAX,
            ),
        })
    }

    fn empty_book(&self) -> Kuru2Book {
        Kuru2Book::new(self.market.clone())
    }

    fn row_timestamp_ns(row: &StoredEvent) -> i64 {
        row.timestamp_ns
    }

    fn row_received_timestamp_ns(row: &StoredEvent) -> Option<i64> {
        row.received_timestamp_ns
    }

    fn row_position(row: &StoredEvent) -> Self::Position {
        (
            row.block_number as u64,
            row.transaction_index as u64,
            row.log_index as u64,
            row.record_index as u32,
        )
    }

    fn row_log(row: &StoredEvent) -> Self::Log {
        (row.block_number, row.transaction_index, row.log_index)
    }

    fn apply(book: &mut Kuru2Book, row: StoredEvent) -> Result<Vec<MarketDataUpdate>> {
        Ok(book.apply(&from_stored_event(&row)?))
    }
}

pub(crate) struct Kuru2HistoricalSource;

impl Kuru2HistoricalSource {
    /// The market `instrument` names, from its market directory's newest
    /// segment header or, for segments recorded before definitions were
    /// written, its sidecar, which holds the market's entry in the retired
    /// config.
    fn market(&self, root: &Path, instrument: &InstrumentId) -> Result<super::Kuru2Market> {
        let stream = root.join(ROOT_DIR).join("incremental");
        let (_, recorded) =
            recorded_market::<MarketDefinition, super::Kuru2Market>(&stream, instrument.as_str())?
                .with_context(|| {
                    format!(
                        "no KURU2 market recorded under {} for instrument {instrument}",
                        stream.display()
                    )
                })?;
        match recorded {
            RecordedMarket::Definition(definition) => {
                super::Kuru2Market::from_definition(&definition)
            }
            RecordedMarket::Legacy(legacy) => {
                legacy.market.validate()?;
                Ok(legacy.market)
            }
        }
    }

    pub(crate) fn load_packets(
        &self,
        root: &Path,
        instrument: &InstrumentId,
        start_ns: Timestamp,
        end_ns: Timestamp,
        require_end_coverage: bool,
        continuation: Option<&mut ReplayContinuation>,
        #[cfg(feature = "profiling")] profile: Option<&mut HistoricalReplayProfile>,
    ) -> Result<Vec<MarketDataPacket>> {
        let market = self.market(root, instrument)?;
        let venue = Kuru2Replay {
            address: market.address.to_ascii_lowercase(),
            market,
        };
        load_packets(
            &venue,
            root,
            instrument,
            start_ns,
            end_ns,
            require_end_coverage,
            continuation,
            #[cfg(feature = "profiling")]
            profile,
        )
    }
}
