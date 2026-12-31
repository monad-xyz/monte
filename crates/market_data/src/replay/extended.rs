use super::continuation::ReplayContinuation;
use super::level_archive::{LevelArchive, load_level_packets};
use super::recorded_markets::find_market_dir;
use crate::level_events::ArchivedTradeSide;
use anyhow::Result;
use monte_core::{InstrumentId, Timestamp};
use monte_engine::MarketDataPacket;
use std::path::{Path, PathBuf};

#[cfg(feature = "profiling")]
use super::HistoricalReplayProfile;

const ARCHIVE: LevelArchive = LevelArchive {
    trade_side: ArchivedTradeSide::Aggressor,
    // Extended tags public trades with `TRADE`, `LIQUIDATION`, or `DELEVERAGE`.
    // Only `TRADE` is a regular order-book trade.
    book_trade_type: Some("TRADE"),
    // Extended pushes a full book snapshot on connect and every minute.
    seeds_from_snapshot: true,
};

pub(crate) struct ExtendedHistoricalSource;

impl ExtendedHistoricalSource {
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
            &self.market_dir(market_data_root, instrument)?,
            instrument,
            start_ns,
            end_ns,
            require_end_coverage,
            continuation,
            #[cfg(feature = "profiling")]
            profile,
        )
    }

    fn market_dir(&self, market_data_root: &Path, instrument: &InstrumentId) -> Result<PathBuf> {
        find_market_dir(
            market_data_root,
            "extended",
            &["perp", "spot"],
            "Extended",
            instrument.as_str(),
        )
    }
}
