use super::continuation::ReplayContinuation;
use super::level_archive::{
    ArchivedLevel, ArchivedPayload, ArchivedRecord, LevelArchive, load_venue_events_packets,
};
use super::segments::Segments;
use super::{ArchivedSide, recorded_markets::MARKET_DEFINITION_KEY};
use crate::level_events::{ArchivedTradeSide, Level};
use crate::pendle_lob::yield_book::{FillAmounts, YieldBook};
use anyhow::{Context, Result};
use monte_core::{InstrumentId, Side, Timestamp};
use monte_engine::MarketDataPacket;
use monte_venues::pendle_lob::{MarketDefinition, parse_instrument_expiry_and_kind};
use num_bigint::BigUint;
use serde::Deserialize;
use std::path::Path;

#[cfg(feature = "profiling")]
use super::HistoricalReplayProfile;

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

/// Whether `instrument` is a market's own yield book. Recordings from before
/// the recorder kept it hold level events instead: one normalized price book
/// each for the market's PT and YT.
pub(super) fn is_yield_book(instrument: &InstrumentId) -> bool {
    instrument.as_str().starts_with("PENDLELOB.")
        && parse_instrument_expiry_and_kind(instrument.as_str()).is_none()
}

/// A yield book segment's rows as the level events its live stream carried.
pub(super) fn yield_book_rows<'a>(
    segments: &'a mut Segments,
    path: &Path,
) -> Result<&'a [ArchivedRecord]> {
    let mut book = None;
    segments.rows_as(path, |row: Row| {
        let book = match &mut book {
            Some(book) => book,
            None => book.insert(segment_book(path)?),
        };
        row.into_record(book)
            .with_context(|| format!("invalid PENDLELOB row in {}", path.display()))
    })
}

fn segment_book(path: &Path) -> Result<YieldBook> {
    let raw = crate::avro_decode::read_header_metadata(path, MARKET_DEFINITION_KEY)?
        .with_context(|| format!("missing PENDLELOB market definition in {}", path.display()))?;
    let definition: MarketDefinition = serde_json::from_slice(&raw)
        .with_context(|| format!("invalid PENDLELOB market definition in {}", path.display()))?;
    Ok(YieldBook::new(&definition))
}

/// A row of `schemas/pendle_lob_event.avsc`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    timestamp_ns: i64,
    received_timestamp_ns: i64,
    payload: RowPayload,
}

/// The payload union, read by branch index.
#[derive(Deserialize)]
enum RowPayload {
    #[serde(rename_all = "camelCase")]
    Book {
        long_yield_entries: Option<Vec<Entry>>,
        short_yield_entries: Option<Vec<Entry>>,
    },
    #[serde(rename_all = "camelCase")]
    Fill {
        order_type: i32,
        token: String,
        net_input_from_maker: String,
        net_output_to_maker: String,
        notional_volume: String,
        py_index: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    implied_apy: Option<f64>,
    py_size: String,
}

impl Row {
    fn into_record(self, book: &YieldBook) -> Result<ArchivedRecord> {
        let payload = match self.payload {
            RowPayload::Book {
                long_yield_entries,
                short_yield_entries,
            } => {
                fn entry(entry: &Entry) -> (Option<f64>, &str) {
                    (entry.implied_apy, &entry.py_size)
                }
                ArchivedPayload::Snapshot {
                    bids: archived(book.bids(long_yield_entries.iter().flatten().map(entry))),
                    asks: archived(book.asks(short_yield_entries.iter().flatten().map(entry))),
                }
            }
            RowPayload::Fill {
                order_type,
                token,
                net_input_from_maker,
                net_output_to_maker,
                notional_volume,
                py_index,
            } => {
                let trade = book.trade(
                    &FillAmounts {
                        order_type: u8::try_from(order_type).context("orderType")?,
                        token: &token,
                        net_input_from_maker: &amount(&net_input_from_maker)?,
                        net_output_to_maker: &amount(&net_output_to_maker)?,
                        notional_volume: &amount(&notional_volume)?,
                        py_index: &amount(&py_index)?,
                    },
                    self.timestamp_ns,
                );
                // A trade with no price or size replays as nothing.
                let (side, price, size) = trade.map_or((Side::Buy, 0.0, 0.0), |trade| {
                    (trade.side, trade.implied_yield, trade.size)
                });
                ArchivedPayload::trade(
                    match side {
                        Side::Buy => ArchivedSide::Buy,
                        Side::Sell => ArchivedSide::Sell,
                    },
                    price,
                    size,
                )
            }
        };
        Ok(ArchivedRecord::new(
            self.timestamp_ns,
            self.received_timestamp_ns,
            payload,
        ))
    }
}

fn amount(raw: &str) -> Result<BigUint> {
    raw.parse()
        .with_context(|| format!("{raw:?} is not a raw token amount"))
}

fn archived(levels: Vec<Level>) -> Vec<ArchivedLevel> {
    levels
        .into_iter()
        .map(|Level { price, size }| ArchivedLevel { price, size })
        .collect()
}
