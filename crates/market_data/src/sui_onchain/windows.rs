//! The open window's rows, and the files already on disk.
//!
//! Everything here is about the archive and nothing about a chain: one buffer
//! of rows and snapshots per market for the open window, how far each file
//! series was published before a restart, and handing a closed window to the
//! window writer. The files, their publishing, and the writer thread are the
//! EVM recorder's (`crate::onchain::files`, `crate::onchain::window_writer`).
//! The EVM engine keeps this same bookkeeping inline in its own `Engine`; it
//! is written apart here so both engines could come to share it.
use super::{DatasetSpec, Datasets, MarketKey};
use crate::onchain::engine::EngineSettings;
use crate::onchain::files::{announce_unspooled, published_through, window_on_disk};
use crate::onchain::window_writer::{ClosedWindowFile, WindowWriter, write_window};
use crate::replay::recorded_markets::MARKET_DEFINITION_KEY;
use anyhow::{Result, bail};
use apache_avro::types::Value as AvroValue;
use std::{collections::BTreeMap, path::Path};

/// One market's buffered rows for the open window.
struct MarketWindow {
    key: MarketKey,
    /// File name start: the window start, or where recording began when that
    /// was partway through the window.
    file_start_ns: i64,
    rows: Vec<AvroValue>,
    snapshots: Vec<AvroValue>,
    extra: BTreeMap<&'static str, Vec<AvroValue>>,
}

impl MarketWindow {
    fn new(key: MarketKey, file_start_ns: i64) -> Self {
        Self {
            key,
            file_start_ns,
            rows: Vec::new(),
            snapshots: Vec::new(),
            extra: BTreeMap::new(),
        }
    }
}

/// A venue's window files: the open window in memory, the rest on disk.
pub(crate) struct Windows {
    exchange: &'static str,
    datasets: Datasets,
    extra_datasets: Vec<DatasetSpec>,
    /// The open window's start.
    start_ns: i64,
    /// Buffers keyed by `MarketKey.dir`, the market's archive directory and
    /// so unique within a venue.
    markets: BTreeMap<String, MarketWindow>,
    /// How far each file series is already on disk, from before a restart:
    /// the end of its newest file, keyed by (dataset name, market dir). A
    /// restart replays earlier windows to rebuild the book, but must not
    /// write a series' window a second time. Tracked per series, not as one
    /// venue-wide mark: a run that stopped partway through publishing a
    /// window leaves some markets' files for it on disk and others missing,
    /// and only the missing ones may be written on the replay.
    published_through: BTreeMap<(&'static str, String), i64>,
    /// Writes closed windows when `write_in_background` is set.
    writer: Option<WindowWriter>,
}

impl Windows {
    /// Read how far `markets` were published under `settings.root`, first
    /// announcing any window file an earlier run published but could not
    /// announce, so it counts.
    pub(crate) fn open(
        exchange: &'static str,
        datasets: Datasets,
        extra_datasets: Vec<DatasetSpec>,
        markets: &[MarketKey],
        settings: &EngineSettings<'_>,
    ) -> Result<Self> {
        let root = settings.root.join(datasets.root_dir);
        let mut frontier = BTreeMap::new();
        for market in markets {
            for dataset in [datasets.incremental, datasets.snapshot]
                .into_iter()
                .chain(extra_datasets.iter().copied())
            {
                let dir = root.join(dataset.name).join(&market.dir);
                let restored = announce_unspooled(&dir, settings.spool)?;
                if restored > 0 {
                    eprintln!(
                        "{}: announced {restored} {} files an earlier run could not",
                        dir.display(),
                        dataset.name
                    );
                }
                if let Some(end) = published_through(&dir)? {
                    ensure_window_aligned(exchange, &root, settings.segment_ns, end)?;
                    frontier.insert((dataset.name, market.dir.clone()), end);
                }
            }
        }
        let writer = match settings.write_in_background {
            true => Some(WindowWriter::spawn(
                exchange,
                settings.codec,
                settings.spool.map(Path::to_path_buf),
            )?),
            false => None,
        };
        Ok(Self {
            exchange,
            datasets,
            extra_datasets,
            start_ns: 0,
            markets: BTreeMap::new(),
            published_through: frontier,
            writer,
        })
    }

    /// Open the window starting at `start_ns` with an empty buffer for each
    /// of `markets`, whose files will be named from `file_start_ns`.
    pub(crate) fn begin(&mut self, markets: &[MarketKey], start_ns: i64, file_start_ns: i64) {
        self.start_ns = start_ns;
        self.markets = markets
            .iter()
            .map(|key| {
                (
                    key.dir.clone(),
                    MarketWindow::new(key.clone(), file_start_ns),
                )
            })
            .collect();
    }

    /// The open window's start.
    pub(crate) fn start_ns(&self) -> i64 {
        self.start_ns
    }

    /// The end of the newest file on disk for `dataset` of `market_dir`, as
    /// it stood when recording started.
    pub(crate) fn published_through(&self, dataset: &'static str, market_dir: &str) -> Option<i64> {
        self.published_through
            .get(&(dataset, market_dir.to_owned()))
            .copied()
    }

    pub(crate) fn push_row(&mut self, key: &MarketKey, at_ns: i64, row: AvroValue) {
        self.buffer(key, at_ns).rows.push(row);
    }

    pub(crate) fn push_snapshot(&mut self, key: &MarketKey, at_ns: i64, row: AvroValue) {
        self.buffer(key, at_ns).snapshots.push(row);
    }

    pub(crate) fn push_extra(
        &mut self,
        key: &MarketKey,
        dataset: &'static str,
        at_ns: i64,
        row: AvroValue,
    ) {
        self.buffer(key, at_ns)
            .extra
            .entry(dataset)
            .or_default()
            .push(row);
    }

    fn buffer(&mut self, key: &MarketKey, at_ns: i64) -> &mut MarketWindow {
        // Look up before inserting: `entry` would clone the key on every row.
        if !self.markets.contains_key(&key.dir) {
            self.markets
                .insert(key.dir.clone(), MarketWindow::new(key.clone(), at_ns));
        }
        self.markets.get_mut(&key.dir).expect("just inserted")
    }

    /// Whether the open window has a file series not yet on disk.
    pub(crate) fn has_unwritten(&self) -> bool {
        self.markets.keys().any(|dir| {
            [self.datasets.incremental, self.datasets.snapshot]
                .iter()
                .chain(self.extra_datasets.iter())
                .any(|dataset| {
                    let key = (dataset.name, dir.clone());
                    !window_on_disk(&self.published_through, self.start_ns, &key)
                })
        })
    }

    /// Publish the open window's files, ending at `end_ns`, then what the
    /// venue persists for it: on the window writer's thread when there is
    /// one, inline otherwise. `header` joins the usual metadata in every
    /// file's header. The window is done with once published, so its rows are
    /// moved out rather than copied; the caller begins the next one.
    pub(crate) fn publish(
        &mut self,
        settings: &EngineSettings<'_>,
        end_ns: i64,
        header: &[(&'static str, String)],
    ) -> Result<()> {
        let root = settings.root.join(self.datasets.root_dir);
        let mut closed = Vec::new();
        for buffered in self.markets.values_mut() {
            let market = &buffered.key;
            let mut metadata = vec![
                ("exchange", self.exchange.to_string()),
                ("instrument", market.instrument.clone()),
                ("market", market.dir.clone()),
                ("schema_version", "v1".to_string()),
            ];
            if let Some(definition) = &market.definition {
                metadata.push((MARKET_DEFINITION_KEY, definition.clone()));
            }
            metadata.extend(header.iter().cloned());
            for (dataset, rows) in [
                (self.datasets.incremental, &mut buffered.rows),
                (self.datasets.snapshot, &mut buffered.snapshots),
            ] {
                let key = (dataset.name, market.dir.clone());
                if window_on_disk(&self.published_through, self.start_ns, &key) {
                    // Replayed to rebuild the book after a restart; this
                    // series already has the window on disk.
                    continue;
                }
                closed.push(ClosedWindowFile {
                    market_dir: root.join(dataset.name).join(&market.dir),
                    start_ns: buffered.file_start_ns,
                    end_ns,
                    schema: dataset.schema,
                    rows: std::mem::take(rows),
                    metadata: metadata.clone(),
                });
            }
            for dataset in &self.extra_datasets {
                let key = (dataset.name, market.dir.clone());
                let rows = buffered.extra.remove(dataset.name).unwrap_or_default();
                if window_on_disk(&self.published_through, self.start_ns, &key) {
                    continue;
                }
                closed.push(ClosedWindowFile {
                    market_dir: root.join(dataset.name).join(&market.dir),
                    start_ns: buffered.file_start_ns,
                    end_ns,
                    schema: dataset.schema,
                    rows,
                    metadata: metadata.clone(),
                });
            }
        }
        if closed.is_empty() {
            return Ok(());
        }
        match &mut self.writer {
            Some(writer) => writer.submit(closed),
            None => write_window(&closed, settings.codec, settings.spool),
        }
    }

    /// The error of any window the background writer failed to write since
    /// the last check.
    pub(crate) fn check(&mut self) -> Result<()> {
        match &mut self.writer {
            Some(writer) => writer.check(),
            None => Ok(()),
        }
    }

    /// Wait until every window handed to the background writer is on disk
    /// and announced.
    pub(crate) fn wait(&mut self) -> Result<()> {
        match &mut self.writer {
            Some(writer) => writer.wait(),
            None => Ok(()),
        }
    }
}

/// Refuse an archive whose newest files end partway through a window. That
/// window starts before the frontier, so it would be replayed and never
/// written, losing everything after the frontier up to the window end.
fn ensure_window_aligned(exchange: &str, root: &Path, segment_ns: i64, end: i64) -> Result<()> {
    if end.rem_euclid(segment_ns) == 0 {
        return Ok(());
    }
    let window_start = end.div_euclid(segment_ns) * segment_ns;
    bail!(
        "{exchange}: the newest files under {root} end at {end}, partway through the window \
         {window_start}..{window_end}. Recording would skip the rest of that window. Remove \
         the files named `*_{end}.avro` (and their segment index rows, if they are not \
         uploaded yet), then restart: the window is re-recorded as one file from the \
         snapshot before it.",
        root = root.display(),
        window_end = window_start + segment_ns,
    )
}
