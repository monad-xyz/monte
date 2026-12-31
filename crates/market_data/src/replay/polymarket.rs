use super::continuation::ReplayContinuation;
use super::level_archive::{LevelArchive, load_venue_events_packets};
use crate::level_events::ArchivedTradeSide;
use anyhow::Result;
use monte_core::{InstrumentId, Timestamp};
use monte_engine::MarketDataPacket;
use std::path::Path;

#[cfg(feature = "profiling")]
use super::HistoricalReplayProfile;

const ARCHIVE: LevelArchive = LevelArchive {
    trade_side: ArchivedTradeSide::Aggressor,
    // Polymarket's public last_trade_price prints CLOB trades directly.
    book_trade_type: None,
    // The Polymarket recorder writes a full book snapshot on subscribe, after
    // trade matches, and every minute.
    seeds_from_snapshot: true,
};

pub(crate) struct PolymarketHistoricalSource;

impl PolymarketHistoricalSource {
    #[allow(clippy::too_many_arguments)]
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
        load_venue_events_packets(
            &ARCHIVE,
            market_data_root,
            "polymarket",
            "Polymarket",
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
