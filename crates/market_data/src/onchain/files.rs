//! Immutable window files.
use crate::avro_files::{
    DAY_NS, dated_partition_dir, floor_to_utc_day_start, parse_avro_file_name,
    write_segment_spool_event,
};
use anyhow::{Context, Result, ensure};
use apache_avro::{Codec, Reader, Schema, Writer, types::Value as AvroValue};
use chrono::{Datelike, TimeZone, Utc};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

/// Avro OCF codec from `AVRO_CODEC`, matching the other writers (default
/// `zstandard`).
pub(crate) fn codec_from_env() -> Result<Codec> {
    Ok(crate::recorder_common::AvroCodecChoice::from_env()?.codec())
}

/// Which of an archived snapshot's times a search goes by.
#[derive(Clone, Copy)]
pub(crate) enum SnapshotTime {
    /// The minute of block time it is stamped on.
    Block,
    /// When the recorder had received every block in it, or its block time
    /// when it was not received live.
    Received,
}

impl SnapshotTime {
    pub(crate) fn of(self, block_ns: i64, received_ns: Option<i64>) -> i64 {
        match self {
            Self::Block => block_ns,
            Self::Received => received_ns.map_or(block_ns, |received| received.max(block_ns)),
        }
    }
}

/// The newest snapshot at or before `target_ns` in the snapshot stream at
/// `partition`, which is where both recording and replay resume a book
/// from. Files come back newest first, so the first one holding a snapshot
/// in range has the answer; of equal timestamps, the last stored wins.
pub(crate) fn newest_snapshot_at_or_before<S>(
    partition: &Path,
    target_ns: i64,
    read_file: impl Fn(&Path) -> Result<Vec<S>>,
    snapshot_timestamp_ns: impl Fn(&S) -> i64,
) -> Result<Option<S>> {
    for path in crate::avro_files::discover_avro_files_at_or_before(partition, target_ns)? {
        let newest = read_file(&path)?
            .into_iter()
            .filter(|snapshot| snapshot_timestamp_ns(snapshot) <= target_ns)
            .max_by_key(|snapshot| snapshot_timestamp_ns(snapshot));
        if newest.is_some() {
            return Ok(newest);
        }
    }
    Ok(None)
}

/// One file to publish: `<market_dir>/YYYY/MM/DD/<start_ns>_<end_ns>.avro`.
pub(crate) struct WindowFile<'a> {
    pub market_dir: PathBuf,
    pub start_ns: i64,
    pub end_ns: i64,
    pub schema: &'a Schema,
    pub rows: &'a [AvroValue],
    pub metadata: &'a [(&'static str, String)],
}

impl WindowFile<'_> {
    pub(crate) fn path(&self) -> PathBuf {
        let date = Utc.timestamp_nanos(self.start_ns);
        self.market_dir
            .join(format!("{:04}", date.year()))
            .join(format!("{:02}", date.month()))
            .join(format!("{:02}", date.day()))
            .join(format!("{}_{}.avro", self.start_ns, self.end_ns))
    }
}

/// Appended to a window file's name while its spool event is still owed. A
/// file under its own name has been announced; anything that reads the tree
/// by `.avro` (replay, `published_through`, the catalog) skips one that has
/// not, until [`announce_unspooled`] restores and announces it.
const UNSPOOLED_SUFFIX: &str = ".unspooled";

/// Publish `file` complete and immutable, then announce it to `spool`.
///
/// A file that already exists (a restart republishing the same window) is kept
/// only if it holds exactly the same rows; anything else stops recording rather
/// than silently dropping or replacing data. If the spool refuses the event,
/// the file is set aside under [`UNSPOOLED_SUFFIX`] and the error returned.
pub(crate) fn publish(
    file: &WindowFile<'_>,
    codec: Codec,
    spool: Option<&Path>,
) -> Result<PathBuf> {
    let path = file.path();
    if path.exists() {
        // Compare like for like: encode the candidate the same way, so both
        // sides have been through the writer and the reader.
        let candidate = encode(file, Codec::Null)?;
        let candidate = read_all(&mut candidate.as_slice(), &path)?;
        let existing = read_all(&mut File::open(&path)?, &path)?;
        ensure!(
            existing == candidate,
            "refusing to replace {}: the existing file has different rows",
            path.display()
        );
    } else {
        write_new(&path, file, codec)?;
    }
    if let Some(spool) = spool {
        announce(spool, &path, file.start_ns, file.end_ns)?;
    }
    Ok(path)
}

/// Announce the published window file at `path`, or set it aside as not yet
/// announced.
fn announce(spool: &Path, path: &Path, start_ns: i64, end_ns: i64) -> Result<()> {
    let Err(error) = write_segment_spool_event(spool, path, start_ns, end_ns) else {
        return Ok(());
    };
    let unspooled = unspooled_path(path);
    Err(match fs::rename(path, &unspooled) {
        Ok(()) => error.context(format!(
            "set {} aside as {} until it is announced",
            path.display(),
            unspooled.display()
        )),
        Err(rename) => error.context(format!(
            "and {} could not be set aside as {} ({rename}): register it by hand",
            path.display(),
            unspooled.display()
        )),
    })
}

fn unspooled_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(UNSPOOLED_SUFFIX);
    path.with_file_name(name)
}

/// Restore every window file under `market_dir` that an earlier run set
/// aside because the spool refused it, and announce it to `spool` (`None`:
/// restore only). Returns how many were restored. Run before reading how far
/// publishing got: the run that wrote them stopped there, so a restart would
/// otherwise rebuild those windows rather than announce the files it has.
pub(crate) fn announce_unspooled(market_dir: &Path, spool: Option<&Path>) -> Result<usize> {
    let mut restored = 0;
    let mut dirs = vec![market_dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let unspooled = entry?.path();
            if unspooled.is_dir() {
                dirs.push(unspooled);
                continue;
            }
            let Some(name) = unspooled
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix(UNSPOOLED_SUFFIX))
            else {
                continue;
            };
            let path = unspooled.with_file_name(name);
            let window = parse_avro_file_name(&path)
                .and_then(|window| Some((window.start_ns, window.stop_ns?)))
                .with_context(|| format!("{} is not a window file", unspooled.display()))?;
            ensure!(
                !path.exists(),
                "both {} and {} exist: keep the one that is right and register it by hand",
                path.display(),
                unspooled.display()
            );
            fs::rename(&unspooled, &path).with_context(|| {
                format!(
                    "failed to restore {} -> {}",
                    unspooled.display(),
                    path.display()
                )
            })?;
            if let Some(spool) = spool {
                announce(spool, &path, window.0, window.1)?;
            }
            restored += 1;
        }
    }
    Ok(restored)
}

fn read_all(source: &mut impl std::io::Read, path: &Path) -> Result<Vec<AvroValue>> {
    Reader::new(source)?
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("failed to read {}", path.display()))
}

/// Encode the window into memory, which is also how a row is validated: the
/// writer rejects one that does not fit the schema. `Value::resolve` is not
/// used for that, because it rejects decimals the writer accepts.
fn encode(file: &WindowFile<'_>, codec: Codec) -> Result<Vec<u8>> {
    let mut writer = Writer::builder()
        .schema(file.schema)
        .writer(Vec::new())
        .codec(codec)
        .block_size(crate::avro_files::AVRO_BLOCK_SIZE)
        .build();
    let window = [
        ("window_start_ns", file.start_ns.to_string()),
        ("window_end_ns", file.end_ns.to_string()),
    ];
    for (key, value) in file.metadata.iter().cloned().chain(window) {
        writer.add_user_metadata(key.to_string(), value)?;
    }
    for (index, row) in file.rows.iter().enumerate() {
        // Name the row: a schema mismatch is otherwise opaque.
        writer
            .append(row.clone())
            .with_context(|| format!("row {index} does not match its schema"))?;
    }
    writer.into_inner().map_err(anyhow::Error::from)
}

fn write_new(path: &Path, file: &WindowFile<'_>, codec: Codec) -> Result<()> {
    let dir = path.parent().context("window file has no directory")?;
    fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
    let name = path.file_name().context("window file has no name")?;
    let partial = dir.join(format!(".{}.partial", name.to_string_lossy()));
    let encoded =
        encode(file, codec).with_context(|| format!("failed to encode {}", path.display()))?;
    let mut output = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&partial)
        .with_context(|| format!("failed to create {}", partial.display()))?;
    output.write_all(&encoded)?;
    output.flush()?;
    output.sync_all()?;
    // Publish atomically: the final name appears only once the file is complete.
    fs::hard_link(&partial, path)
        .with_context(|| format!("failed to publish {}", path.display()))?;
    fs::remove_file(&partial)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::LazyLock;

    static ROW: LazyLock<Schema> = LazyLock::new(|| {
        Schema::parse_str(r#"{"type":"record","name":"Row","fields":[{"name":"n","type":"long"}]}"#)
            .unwrap()
    });

    fn row(n: i64) -> AvroValue {
        AvroValue::Record(vec![("n".into(), AvroValue::Long(n))])
    }

    static EVENT: LazyLock<Schema> = LazyLock::new(|| {
        Schema::parse_str(
            r#"{"type":"record","name":"Event","fields":[
                 {"name":"blockNumber","type":"long"},
                 {"name":"timestampNs","type":"long"}]}"#,
        )
        .unwrap()
    });

    fn event(block: i64, stamp: i64) -> AvroValue {
        AvroValue::Record(vec![
            ("blockNumber".into(), AvroValue::Long(block)),
            ("timestampNs".into(), AvroValue::Long(stamp)),
        ])
    }

    /// A quiet market's own last event lags, so the resume point has to come
    /// from the newest event across the venue. Market `b` here stopped
    /// trading a window earlier; the answer must still be `a`'s block.
    #[test]
    fn the_derived_block_is_the_newest_across_markets_before_the_target() {
        let root = std::env::temp_dir().join(format!("onchain_derive_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let window = 1_699_999_200_000_000_000_i64;
        let incremental = root.join("incremental");
        for (market, rows) in [
            ("a", vec![event(500, window + 1), event(900, window + 800)]),
            ("b", vec![event(100, window - 600)]),
        ] {
            let file = WindowFile {
                market_dir: incremental.join(market),
                start_ns: window - 900 * 1_000_000_000,
                end_ns: window + 900 * 1_000_000_000,
                schema: &EVENT,
                rows: &rows,
                metadata: &[],
            };
            publish(&file, Codec::Null, None).unwrap();
        }
        let markets = ["a".to_string(), "b".to_string()];

        let at = newest_event_block_before(&incremental, &markets, window + 900)
            .unwrap()
            .expect("an event precedes the target");
        assert_eq!(at, 900, "the venue's newest event, not the quiet market's");

        // Events at or after the target belong to the next snapshot.
        let earlier = newest_event_block_before(&incremental, &markets, window + 500)
            .unwrap()
            .expect("an earlier event still precedes it");
        assert_eq!(earlier, 500);

        assert_eq!(
            newest_event_block_before(&incremental, &markets, window - 1_000).unwrap(),
            None,
            "nothing before the first event"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// A window the spool refused is set aside under a name nothing reads as
    /// published, and the next run restores and announces it.
    #[test]
    fn a_window_the_spool_refuses_is_set_aside_until_announced() {
        let root = std::env::temp_dir().join(format!("onchain_unspooled_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let market_dir = root.join("incremental").join("m");
        let rows = [row(1)];
        let file = WindowFile {
            market_dir: market_dir.clone(),
            start_ns: 1_699_999_200_000_000_000,
            end_ns: 1_700_000_100_000_000_000,
            schema: &ROW,
            rows: &rows,
            metadata: &[],
        };
        // A regular file where the spool directory should be.
        fs::create_dir_all(&root).unwrap();
        let broken_spool = root.join("broken-spool");
        fs::write(&broken_spool, b"").unwrap();

        let error = publish(&file, Codec::Null, Some(&broken_spool)).unwrap_err();
        assert!(
            format!("{error:#}").contains("until it is announced"),
            "{error:#}"
        );
        let path = file.path();
        assert!(!path.exists());
        assert!(unspooled_path(&path).exists());
        assert_eq!(published_through(&market_dir).unwrap(), None);

        let spool = root.join("spool");
        assert_eq!(announce_unspooled(&market_dir, Some(&spool)).unwrap(), 1);
        assert!(path.exists());
        assert!(!unspooled_path(&path).exists());
        assert_eq!(fs::read_dir(&spool).unwrap().count(), 1);
        assert_eq!(published_through(&market_dir).unwrap(), Some(file.end_ns));
        assert_eq!(announce_unspooled(&market_dir, Some(&spool)).unwrap(), 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn republishing_keeps_identical_files_and_refuses_different_ones() {
        let root = std::env::temp_dir().join(format!("onchain_files_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let spool = root.join("spool");
        let rows = [row(1), row(2)];
        let file = WindowFile {
            market_dir: root.join("incremental").join("m"),
            start_ns: 1_699_999_200_000_000_000,
            end_ns: 1_700_000_100_000_000_000,
            schema: &ROW,
            rows: &rows,
            metadata: &[("exchange", "TEST".into())],
        };
        let path = publish(&file, Codec::Null, Some(&spool)).unwrap();
        assert!(path.ends_with("2023/11/14/1699999200000000000_1700000100000000000.avro"));
        // A restart republishing the same window: kept, announced again.
        publish(&file, Codec::Null, Some(&spool)).unwrap();
        assert_eq!(fs::read_dir(&spool).unwrap().count(), 2);

        let other = [row(1)];
        let conflicting = WindowFile {
            rows: &other,
            ..file
        };
        let error = publish(&conflicting, Codec::Null, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("different rows"), "{error}");
        let stored: Vec<_> = Reader::new(File::open(&path).unwrap())
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(stored, rows);
        let _ = fs::remove_dir_all(&root);
    }
}

/// How far publishing got under `market_dir`: the end of the newest window
/// file. The engine names every file `{start_ns}_{end_ns}.avro`, so this needs
/// no index. `None` when nothing has been published.
/// Whether the window starting at `window_start` is already on disk for the
/// series `key` (dataset name, market dir), given each series' published
/// frontier from before a restart.
pub(crate) fn window_on_disk(
    published_through: &BTreeMap<(&'static str, String), i64>,
    window_start: i64,
    key: &(&'static str, String),
) -> bool {
    published_through
        .get(key)
        .is_some_and(|end| window_start < *end)
}

pub(crate) fn published_through(market_dir: &Path) -> Result<Option<i64>> {
    let mut newest: Option<i64> = None;
    let mut dirs = vec![market_dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let path = entry?.path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "avro") {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some((_, end)) = name.split_once('_') else {
                continue;
            };
            let Ok(end) = end.parse::<i64>() else {
                continue;
            };
            newest = Some(newest.map_or(end, |seen: i64| seen.max(end)));
        }
    }
    Ok(newest)
}

/// How far back to look for an event when the target day holds none. A
/// snapshot is taken by a running engine, so events are normally in the same
/// day; this only covers a venue that went quiet across a boundary.
const DERIVE_LOOKBACK_DAYS: i64 = 7;

/// The newest block any market saw an event in before `target_ns`.
///
/// Snapshots written before `snapshotBlockNumber` existed do not say which
/// block they are valid as of, and each market's own `lastBlockNumber` is the
/// last event *that market* saw, which lags arbitrarily when it is quiet. The
/// engine's cursor is venue-wide, so recover it the same way: the newest event
/// across every market, which is what the engine had applied when it took the
/// snapshot.
///
/// Blocks between that event and the boundary carried nothing, so resuming
/// there re-scans them and finds nothing. An incomplete archive only pushes
/// the answer earlier, which costs replay rather than correctness.
///
/// The archive path encodes the date, so the day holding `target_ns` is
/// addressed directly and only that day's files are read. Enumerating the
/// partition instead sorts thousands of names to pick one.
pub(crate) fn newest_event_block_before(
    incremental_root: &Path,
    market_dirs: &[String],
    target_ns: i64,
) -> Result<Option<u64>> {
    let mut newest: Option<u64> = None;
    for dir in market_dirs {
        let partition = incremental_root.join(dir);
        let mut day_ns = floor_to_utc_day_start(target_ns);
        for _ in 0..=DERIVE_LOOKBACK_DAYS {
            if let Some(block) = newest_event_block_in_day(&partition, day_ns, target_ns)? {
                newest = Some(newest.map_or(block, |seen: u64| seen.max(block)));
                break;
            }
            day_ns -= DAY_NS;
        }
    }
    Ok(newest)
}

/// The newest qualifying block in one day directory, newest window first.
fn newest_event_block_in_day(partition: &Path, day_ns: i64, target_ns: i64) -> Result<Option<u64>> {
    let day_dir = dated_partition_dir(partition, day_ns)?;
    if !day_dir.exists() {
        return Ok(None);
    }
    // One file per window, so this is bounded by the windows in a day.
    let mut candidates = Vec::new();
    for entry in fs::read_dir(&day_dir)
        .with_context(|| format!("failed to read directory {}", day_dir.display()))?
    {
        let path = entry
            .with_context(|| format!("failed to read entry in {}", day_dir.display()))?
            .path();
        match window_start_of(&path) {
            Some(start_ns) if start_ns <= target_ns => candidates.push((start_ns, path)),
            _ => {}
        }
    }
    candidates.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    for (_, path) in candidates {
        if let Some(block) = newest_event_block_in_file(&path, target_ns)? {
            return Ok(Some(block));
        }
    }
    Ok(None)
}

fn window_start_of(path: &Path) -> Option<i64> {
    if path.extension()? != "avro" {
        return None;
    }
    path.file_stem()?.to_str()?.split('_').next()?.parse().ok()
}

fn newest_event_block_in_file(path: &Path, target_ns: i64) -> Result<Option<u64>> {
    let mut newest: Option<u64> = None;
    for value in Reader::new(File::open(path)?)? {
        let AvroValue::Record(fields) = value? else {
            continue;
        };
        let (mut block, mut stamp) = (None, None);
        for (name, value) in &fields {
            match (name.as_str(), value) {
                ("blockNumber", AvroValue::Long(value)) => block = Some(*value),
                ("timestampNs", AvroValue::Long(value)) => stamp = Some(*value),
                _ => {}
            }
        }
        let (Some(block), Some(stamp)) = (block, stamp) else {
            continue;
        };
        if stamp < target_ns && block >= 0 {
            let block = block as u64;
            newest = Some(newest.map_or(block, |seen: u64| seen.max(block)));
        }
    }
    Ok(newest)
}
