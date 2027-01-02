use super::continuation::ReplayContinuation;
use super::level_archive::{LevelArchive, load_venue_events_packets};
use crate::level_events::ArchivedTradeSide;
use anyhow::{Result, ensure};
use monte_core::{InstrumentId, Timestamp};
use monte_engine::MarketDataPacket;
use monte_venues::pendle_lob::parse_instrument_expiry_and_kind;
use std::path::Path;

#[cfg(feature = "profiling")]
use super::HistoricalReplayProfile;

/// Recordings from before the recorder kept Pendle's own book and fills: one
/// normalized book each for a market's PT and YT.
const ARCHIVE: LevelArchive = LevelArchive {
    trade_side: ArchivedTradeSide::Aggressor,
    book_trade_type: None,
    // Pendle Socket.IO pushes a full order-book snapshot every few seconds.
    seeds_from_snapshot: true,
};

pub(crate) struct PendleLobHistoricalSource;

impl PendleLobHistoricalSource {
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
        ensure!(
            parse_instrument_expiry_and_kind(instrument.as_str()).is_some(),
            "{instrument} cannot be replayed yet: only the PT and YT books in older PENDLELOB \
             recordings can"
        );
        load_venue_events_packets(
            &ARCHIVE,
            market_data_root,
            "pendlelob",
            "PENDLELOB",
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
