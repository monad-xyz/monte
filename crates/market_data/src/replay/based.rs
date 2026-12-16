use super::continuation::ReplayContinuation;
use super::level_archive::{LevelArchive, load_level_packets};
use crate::level_events::{ArchivedTradeSide, BOOK_TRADE_TYPE};
use anyhow::Result;
use monte_core::{InstrumentId, Timestamp};
use monte_engine::MarketDataPacket;
#[cfg(test)]
use monte_engine::MarketDataUpdate;
use std::path::{Path, PathBuf};

#[cfg(feature = "profiling")]
use super::HistoricalReplayProfile;
use super::recorded_markets::find_market_dir;

const ARCHIVE: LevelArchive = LevelArchive {
    trade_side: ArchivedTradeSide::Aggressor,
    // Based perp `X` (`MARKET`), archived as `tradeType`.
    book_trade_type: Some(BOOK_TRADE_TYPE),
    // Diff-depth recorder archives a full book snapshot on sync and every minute.
    seeds_from_snapshot: true,
};

#[cfg(test)]
pub(crate) fn replay_archive_file(
    path: &Path,
    instrument: &InstrumentId,
) -> Result<Vec<MarketDataUpdate>> {
    super::level_archive::replay_archive_file(&ARCHIVE, path, instrument)
}

#[cfg(test)]
pub(crate) fn load_test_packets(
    market_data_root: &Path,
    instrument: &InstrumentId,
    start_ns: Timestamp,
    end_ns: Timestamp,
    continuing: bool,
) -> Result<Vec<MarketDataPacket>> {
    let mut continuation = ReplayContinuation::default();
    continuation.initialized = continuing;
    BasedHistoricalSource.load_packets(
        market_data_root,
        instrument,
        start_ns,
        end_ns,
        false,
        Some(&mut continuation),
        #[cfg(feature = "profiling")]
        None,
    )
}

pub(crate) struct BasedHistoricalSource;

impl BasedHistoricalSource {
    pub(crate) fn load_packets(
        &self,
        market_data_root: &Path,
        instrument: &InstrumentId,
        start_ns: Timestamp,
        end_ns: Timestamp,
        require_end_coverage: bool,
        continuation: Option<&mut ReplayContinuation>,
        #[cfg(feature = "profiling")] profile: Option<&mut HistoricalReplayProfile>,
    ) -> Result<Vec<MarketDataPacket>> {
        load_level_packets(
            &ARCHIVE,
            &market_dir(market_data_root, instrument)?,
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

fn market_dir(market_data_root: &Path, instrument: &InstrumentId) -> Result<PathBuf> {
    find_market_dir(
        market_data_root,
        "based",
        &["spot", "perp"],
        "Based",
        instrument.as_str(),
    )
}
