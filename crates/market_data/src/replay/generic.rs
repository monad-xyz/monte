//! Generic historical replay reader for canonical live envelopes archived by
//! `envelope_archiver` under
//! `MARKET_DATA_ROOT/external/<exchange_lower>/<instrument_lower>/<channel>/`.

use super::collect_packets;
use super::continuation::ReplayContinuation;
use super::recorded_markets::newest_definition_json;
use super::segments::Segments;
use crate::avro_files::{discover_avro_files, ensure_partition_covers_end};
use crate::generic_archive::EXTERNAL_ARCHIVE_DIR;
use crate::generic_archive::writer::sanitize_path_component;
use anyhow::{Context, Result, anyhow, bail, ensure};
use monte_core::{InstrumentId, Timestamp};
use monte_engine::{MarketDataPacket, MarketDataUpdate};
use serde::Deserialize;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[cfg(feature = "profiling")]
use super::{HistoricalReplayProfile, record_replay_avro_read, replay_profile_start};

#[derive(Deserialize)]
struct ArchivedCanonicalEvent {
    #[serde(rename = "receivedTimestampNs")]
    received_timestamp_ns: i64,
    #[serde(rename = "eventTimestampNs")]
    #[allow(dead_code)]
    event_timestamp_ns: i64,
    #[serde(rename = "normalizedTimestampNs")]
    #[allow(dead_code)]
    normalized_timestamp_ns: Option<i64>,
    #[allow(dead_code)]
    exchange: String,
    instrument: String,
    #[allow(dead_code)]
    channel: String,
    #[serde(rename = "marketType")]
    #[allow(dead_code)]
    market_type: Option<String>,
    #[serde(rename = "publisherSequence")]
    #[allow(dead_code)]
    publisher_sequence: Option<i64>,
    #[serde(rename = "updatesJson")]
    updates_json: String,
}

#[derive(Clone)]
struct DecodedRow {
    received_timestamp_ns: i64,
    packet_timestamp_ns: i64,
    instrument: String,
    updates: Vec<MarketDataUpdate>,
}

pub(crate) struct GenericHistoricalSource;

impl GenericHistoricalSource {
    /// Whether `market_data_root/external/` contains an archived partition for
    /// `instrument`.
    pub(crate) fn has_archive(market_data_root: &Path, instrument: &InstrumentId) -> bool {
        resolve_partition_dir(market_data_root, instrument).is_ok()
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load_packets(
        &self,
        market_data_root: &Path,
        instrument: &InstrumentId,
        start_ns: Timestamp,
        end_ns: Timestamp,
        require_end_coverage: bool,
        continuation: Option<&mut ReplayContinuation>,
        #[cfg(feature = "profiling")] mut profile: Option<&mut HistoricalReplayProfile>,
    ) -> Result<Vec<MarketDataPacket>> {
        let partition_dir = resolve_partition_dir(market_data_root, instrument)?;
        let start_ns = i64::try_from(start_ns).context("start_ts exceeds i64")?;
        let end_ns = i64::try_from(end_ns).context("end_ts exceeds i64")?;
        #[cfg(feature = "profiling")]
        let avro_start = replay_profile_start(profile.as_deref());
        let mut transient = Segments::transient();
        let segments = match continuation {
            Some(state) => state.segments(),
            None => &mut transient,
        };
        let paths = discover_avro_files(&partition_dir, start_ns, end_ns)?;
        if require_end_coverage {
            ensure_partition_covers_end(&partition_dir, &paths, end_ns, instrument.as_str())?;
        }
        segments.retain(&paths);

        let canonical_target = monte_core::canonical_id(instrument.as_str());
        let mut events = Vec::new();
        for path in &paths {
            let rows = segments.rows_as(path, decode_row)?;
            for row in rows {
                if row.received_timestamp_ns < start_ns || row.received_timestamp_ns >= end_ns {
                    continue;
                }
                ensure!(
                    monte_core::canonical_id(&row.instrument) == canonical_target,
                    "external archive {} contains row for {}, expected {instrument}",
                    path.display(),
                    row.instrument
                );
                if !row.updates.is_empty() {
                    events.push(row.clone());
                }
            }
        }
        #[cfg(feature = "profiling")]
        record_replay_avro_read(profile.as_deref_mut(), avro_start, events.len());

        collect_packets(
            events,
            |row| row.packet_timestamp_ns,
            end_ns,
            |row| Ok(row.updates),
            #[cfg(feature = "profiling")]
            profile.as_deref_mut(),
        )
    }
}

fn decode_row(row: ArchivedCanonicalEvent) -> Result<DecodedRow> {
    let updates: Vec<MarketDataUpdate> = serde_json::from_str(&row.updates_json).with_context(
        || format!("invalid updatesJson for external instrument {}", row.instrument),
    )?;
    let packet_timestamp_ns = if let Some(first) = updates.first() {
        let first_ts = first.timestamp();
        ensure!(
            updates.iter().all(|update| update.timestamp() == first_ts),
            "archived external row for {} mixes update timestamps",
            row.instrument
        );
        i64::try_from(first_ts).context("update timestamp exceeds i64")?
    } else {
        row.received_timestamp_ns
    };
    Ok(DecodedRow {
        received_timestamp_ns: row.received_timestamp_ns,
        packet_timestamp_ns,
        instrument: row.instrument,
        updates,
    })
}

/// Locate the channel partition directory under
/// `MARKET_DATA_ROOT/external/<exchange_lower>/<instrument_lower>/<channel>/`.
/// Prefers `default` when present, falls back to the unique channel directory
/// under `<exchange_lower>/<instrument_lower>/`, and finally checks
/// `market_definition` headers under `<exchange_lower>/*/*`.
pub(crate) fn resolve_partition_dir(
    market_data_root: &Path,
    instrument: &InstrumentId,
) -> Result<PathBuf> {
    let (exchange, symbol) = instrument
        .as_str()
        .split_once('.')
        .ok_or_else(|| anyhow!("instrument must have exchange prefix: {instrument}"))?;
    let exchange_dir_name = sanitize_path_component(exchange, "exchange")?;
    let symbol_dir_name = sanitize_path_component(symbol, "instrument")?;
    let exchange_root = market_data_root
        .join(EXTERNAL_ARCHIVE_DIR)
        .join(&exchange_dir_name);
    let direct_instrument_dir = exchange_root.join(&symbol_dir_name);
    if direct_instrument_dir.is_dir() {
        return pick_channel_dir(&direct_instrument_dir, instrument);
    }

    let canonical_target = monte_core::canonical_id(instrument.as_str());
    let mut matches = Vec::new();
    if let Ok(entries) = fs::read_dir(&exchange_root) {
        let mut inst_dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        inst_dirs.sort();
        for inst_dir in inst_dirs {
            let Ok(channels) = fs::read_dir(&inst_dir) else {
                continue;
            };
            let mut channel_dirs: Vec<PathBuf> = channels
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect();
            channel_dirs.sort();
            for channel_dir in channel_dirs {
                let Some(raw) = newest_definition_json(&channel_dir) else {
                    continue;
                };
                if definition_names(&raw, canonical_target.as_ref()) {
                    matches.push(channel_dir);
                }
            }
        }
    }
    if let Some(default_match) = matches
        .iter()
        .find(|dir| dir.file_name().and_then(|name| name.to_str()) == Some("default"))
    {
        return Ok(default_match.clone());
    }
    match matches.len() {
        1 => Ok(matches.remove(0)),
        0 => bail!(
            "no external market archive found under {} for instrument {instrument}",
            exchange_root.display()
        ),
        _ => bail!(
            "multiple external channels found under {} for {instrument} without a default channel",
            exchange_root.display()
        ),
    }
}

fn pick_channel_dir(instrument_dir: &Path, instrument: &InstrumentId) -> Result<PathBuf> {
    let default_dir = instrument_dir.join("default");
    if default_dir.is_dir() {
        return Ok(default_dir);
    }
    let mut channels: Vec<PathBuf> = fs::read_dir(instrument_dir)
        .with_context(|| format!("failed to read {}", instrument_dir.display()))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir()
                && !path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with('.'))
        })
        .collect();
    channels.sort();
    match channels.len() {
        1 => Ok(channels.remove(0)),
        0 => bail!(
            "no channel directory found under {} for instrument {instrument}",
            instrument_dir.display()
        ),
        _ => {
            let names = channels
                .iter()
                .filter_map(|path| path.file_name().and_then(|name| name.to_str()))
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "multiple channels ({names}) under {} for {instrument} and no default channel",
                instrument_dir.display()
            )
        }
    }
}

fn definition_names(raw: &[u8], canonical_target: &str) -> bool {
    serde_json::from_slice::<serde_json::Value>(raw)
        .ok()
        .and_then(|value| {
            value
                .get("instrument")
                .and_then(serde_json::Value::as_str)
                .map(|name| monte_core::canonical_id(name) == canonical_target)
        })
        .unwrap_or(false)
}
