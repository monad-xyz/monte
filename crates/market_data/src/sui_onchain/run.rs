//! Bounded and follow-mode runs of the engine, configured from the environment.
use super::SuiVenue;
use super::engine::{Engine, NoLive};
use super::source::{CheckpointSource, Follower};
use crate::onchain::engine::EngineSettings;
use crate::onchain::files::codec_from_env;
use crate::onchain::live::{LiveSink, NatsLiveSink};
use crate::recorder_common::ShutdownSignal;
use anyhow::{Context, Result, bail, ensure};
use apache_avro::Codec;
use std::{env, future::Future, path::PathBuf, time::Duration};

const SECOND_NS: i64 = 1_000_000_000;
const SNAPSHOT_SECONDS: i64 = 60;
/// How long a subscription may deliver nothing before it is taken to be
/// dead. The chain finalizes about four checkpoints a second.
const SUBSCRIPTION_STALL: Duration = Duration::from_secs(30);

/// Settings every Sui recorder reads the same way.
///
/// The EVM recorders' `RunConfig` reads the same settings under `START_BLOCK`,
/// `END_BLOCK`, and `BATCH_BLOCKS`, and keeps the rest to itself, so this is
/// its twin rather than a use of it.
pub(crate) struct RunConfig {
    pub root: PathBuf,
    /// `None` in follow mode means start at the newest checkpoint, for a
    /// recorder whose book comes from its archive or from the chain.
    pub start: Option<u64>,
    /// Inclusive; `None` follows the chain indefinitely.
    pub end: Option<u64>,
    segment_seconds: i64,
    batch: u64,
    codec: Codec,
    spool: Option<PathBuf>,
}

fn env_u64(name: &str) -> Result<Option<u64>> {
    env::var(name)
        .ok()
        .map(|value| {
            value
                .trim()
                .parse()
                .with_context(|| format!("invalid {name}"))
        })
        .transpose()
}

impl RunConfig {
    /// `MARKET_DATA_ROOT`, `START_CHECKPOINT`, `END_CHECKPOINT` / `FOLLOW`,
    /// `SEGMENT_SECONDS` (default 900), `BATCH_CHECKPOINTS` (default 100),
    /// `AVRO_CODEC`, and `MARKET_DATA_SEGMENT_SPOOL`.
    ///
    /// `END_CHECKPOINT` makes the run a bounded backfill; without it the
    /// recorder follows. `FOLLOW` is accepted for clarity but only has to
    /// agree.
    pub(crate) fn from_env() -> Result<Self> {
        let root =
            PathBuf::from(env::var("MARKET_DATA_ROOT").context("MARKET_DATA_ROOT is required")?);
        let start = env_u64("START_CHECKPOINT")?;
        let end = env_u64("END_CHECKPOINT")?;
        let follow = end.is_none();
        match env::var("FOLLOW").as_deref() {
            Err(_) => {}
            Ok("true") if follow => {}
            Ok("false") if !follow => {}
            Ok("true") | Ok("false") => bail!(
                "FOLLOW contradicts END_CHECKPOINT: END_CHECKPOINT makes the run a bounded \
                 backfill, omitting it follows"
            ),
            Ok(other) => bail!("FOLLOW must be true or false, got {other}"),
        }
        ensure!(
            end.is_none() || start.is_some(),
            "START_CHECKPOINT is required with END_CHECKPOINT"
        );
        ensure!(
            !matches!((start, end), (Some(start), Some(end)) if end < start),
            "END_CHECKPOINT precedes START_CHECKPOINT"
        );
        // A block range is an EVM recorder's. Set on a Sui one it is a
        // mistake that would otherwise quietly become a live run.
        for misplaced in ["START_BLOCK", "END_BLOCK"] {
            ensure!(
                env::var_os(misplaced).is_none(),
                "{misplaced} is set, but a Sui recorder reads START_CHECKPOINT and \
                 END_CHECKPOINT"
            );
        }
        let segment_seconds = env_u64("SEGMENT_SECONDS")?.unwrap_or(900);
        ensure!(
            segment_seconds > 0 && 86_400 % segment_seconds == 0 && segment_seconds % 60 == 0,
            "SEGMENT_SECONDS must be a whole number of minutes that divides a day"
        );
        let batch = env_u64("BATCH_CHECKPOINTS")?.unwrap_or(100);
        ensure!(
            (1..=10_000).contains(&batch),
            "BATCH_CHECKPOINTS must be 1..10000"
        );
        Ok(Self {
            root,
            start,
            end,
            segment_seconds: segment_seconds as i64,
            batch,
            codec: codec_from_env()?,
            spool: crate::avro_files::require_segment_spool()?,
        })
    }

    fn settings(&self, follow: bool) -> EngineSettings<'_> {
        EngineSettings {
            root: &self.root,
            segment_ns: self.segment_seconds * SECOND_NS,
            snapshot_ns: SNAPSHOT_SECONDS * SECOND_NS,
            batch: self.batch,
            codec: self.codec,
            spool: self.spool.as_deref(),
            follow,
            write_in_background: follow,
        }
    }
}

/// Run `venue` as configured: a bounded backfill, or follow-mode recording
/// that publishes to the live stream as `publisher`. Returns when asked to stop
/// (SIGINT or SIGTERM), and with an error when the checkpoint subscription
/// ends, so a service manager restarts the recorder.
pub(crate) async fn run<V: SuiVenue>(
    venue: V,
    source: &impl CheckpointSource,
    config: &RunConfig,
    publisher: &str,
) -> Result<()> {
    // Claim the tree before anything is written, so a second writer on the
    // same root stops here rather than halfway through a window.
    crate::archive_lock::claim(&config.root.join(venue.datasets().root_dir))?;
    // Register before the first request, so a signal that arrives while the
    // book is still being recovered is held until the run reads it.
    let mut shutdown = ShutdownSignal::new()?;
    let label = venue.exchange();
    // Report the mode the environment resolved to. A misspelled
    // END_CHECKPOINT silently becomes a live run, which no amount of
    // validation can catch, so say plainly which one is starting.
    match config.end {
        Some(end) => {
            eprintln!(
                "{label}: bounded backfill of checkpoints {:?}..={end}",
                config.start
            );
            let latest = source.latest_sequence().await?;
            ensure!(
                end <= latest,
                "END_CHECKPOINT {end} is not finalized yet (latest: {latest})"
            );
            let start = config
                .start
                .context("START_CHECKPOINT is required with END_CHECKPOINT")?;
            backfill(
                venue,
                source,
                &config.settings(false),
                start,
                end,
                shutdown.recv(),
            )
            .await
        }
        None => {
            eprintln!(
                "{label}: following checkpoints, from {}",
                match config.start {
                    Some(start) => format!("checkpoint {start} if there is nothing to recover"),
                    None => "what the venue recovers, else the newest checkpoint".to_string(),
                }
            );
            let mut sink =
                NatsLiveSink::from_env(publisher, &label.to_ascii_lowercase(), "default");
            let start = match config.start {
                Some(start) => start,
                None => {
                    let latest = source.latest_sequence().await?;
                    eprintln!("{label}: no START_CHECKPOINT; starting at checkpoint {latest}");
                    latest
                }
            };
            follow(
                venue,
                source,
                &config.settings(true),
                start,
                &mut sink,
                SUBSCRIPTION_STALL,
                shutdown.recv(),
            )
            .await
        }
    }
}

/// Record `start..=end` and stop. A run asked to stop early leaves the window
/// it was in unwritten, as one that ends partway through a window does.
pub(crate) async fn backfill<V: SuiVenue>(
    venue: V,
    source: &impl CheckpointSource,
    settings: &EngineSettings<'_>,
    start: u64,
    end: u64,
    shutdown: impl Future<Output = ()>,
) -> Result<()> {
    let label = venue.exchange();
    let mut engine = Engine::open(venue, source, settings, start).await?;
    let mut no_live = NoLive;
    let recorded = tokio::select! {
        biased;
        () = shutdown => None,
        recorded = engine.record_to(source, settings, &mut no_live, end) => Some(recorded),
    };
    match recorded {
        Some(recorded) => {
            recorded?;
            engine.finish(source, settings).await
        }
        None => {
            eprintln!(
                "{label}: asked to stop at checkpoint {}",
                engine.last().sequence
            );
            engine.wait_for_writes()
        }
    }
}

/// Subscribe, catch up underneath the subscription, then record each
/// checkpoint as the subscription delivers it, publishing it on the
/// `default` channel. Live publishing starts once the follower reaches the
/// subscription, so a restart's re-read of the open window stays silent.
///
/// Ends in one of two ways, and either way with every closed window on disk
/// and announced to the spool. `shutdown` resolving is a clean stop. The
/// subscription ending, stalling, or failing is an error, as is a catch-up
/// too slow for the follower's buffer: checkpoints can be re-read, so the
/// restart loses nothing, but the process must not sit on a dead
/// connection.
pub(crate) async fn follow<V: SuiVenue>(
    venue: V,
    source: &impl CheckpointSource,
    settings: &EngineSettings<'_>,
    start: u64,
    sink: &mut impl LiveSink,
    stall: Duration,
    shutdown: impl Future<Output = ()>,
) -> Result<()> {
    let label = venue.exchange();
    let mut engine = Engine::open(venue, source, settings, start).await?;
    eprintln!(
        "{label} recording starting at checkpoint {}",
        engine.next_sequence()
    );
    let failed = tokio::select! {
        biased;
        () = shutdown => None,
        failed = record_live(&mut engine, source, settings, sink, stall) => Some(failed),
    };
    // Finalize: nothing of the open window is on disk, so what there is to
    // finish is the closed windows still with the writer.
    let written = engine.wait_for_writes();
    match failed {
        Some(failed) => failed.and(written),
        None => {
            eprintln!(
                "{label}: asked to stop at checkpoint {}; the open window is recorded whole \
                 by the next run",
                engine.last().sequence
            );
            written
        }
    }
}

/// Follow the chain until something fails. Never returns `Ok`.
///
/// The subscription opens before anything is fetched. It starts at the
/// chain's tip, so the follower fetches the checkpoints between the book and
/// its first frame by number while holding the frames that arrive meanwhile:
/// the distance to close is fixed when the subscription opens. Fetching
/// first and subscribing after, as a catch-up loop does, never closes it on
/// a node that serves checkpoints by number no faster than the chain makes
/// them.
async fn record_live<V: SuiVenue>(
    engine: &mut Engine<V>,
    source: &impl CheckpointSource,
    settings: &EngineSettings<'_>,
    sink: &mut impl LiveSink,
    stall: Duration,
) -> Result<()> {
    let mut follower = Follower::start(source, engine.next_sequence(), stall).await?;
    loop {
        let checkpoint = follower.next().await?;
        // Live from the first checkpoint read from the subscription as it
        // arrived, starting with the book as of the one before.
        if !engine.is_live() && follower.caught_up() {
            engine.start_live(sink);
        }
        engine.ingest(settings, sink, checkpoint).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env::with_env;

    const BASE: [(&str, Option<&str>); 7] = [
        ("MARKET_DATA_ROOT", Some("/tmp/sui-onchain-run-tests")),
        ("START_CHECKPOINT", None),
        ("END_CHECKPOINT", None),
        ("START_BLOCK", None),
        ("END_BLOCK", None),
        ("FOLLOW", None),
        ("MARKET_DATA_SEGMENT_SPOOL", Some("none")),
    ];

    fn env_with(
        overrides: &[(&'static str, Option<&'static str>)],
    ) -> Vec<(&'static str, Option<&'static str>)> {
        let mut vars = BASE.to_vec();
        for (key, value) in overrides {
            vars.retain(|(existing, _)| existing != key);
            vars.push((key, *value));
        }
        vars
    }

    fn error_with(overrides: &[(&'static str, Option<&'static str>)]) -> String {
        let mut message = String::new();
        with_env(&env_with(overrides), || {
            let Err(error) = RunConfig::from_env() else {
                panic!("{overrides:?} must be refused");
            };
            message = format!("{error:#}");
        });
        message
    }

    #[test]
    fn end_checkpoint_alone_decides_the_mode() {
        with_env(&env_with(&[]), || {
            let config = RunConfig::from_env().unwrap();
            assert_eq!((config.start, config.end), (None, None));
            let settings = config.settings(true);
            assert_eq!(settings.segment_ns, 900 * SECOND_NS);
            assert_eq!(settings.snapshot_ns, 60 * SECOND_NS);
            assert!(settings.write_in_background);
        });
        with_env(&env_with(&[("START_CHECKPOINT", Some("10"))]), || {
            let config = RunConfig::from_env().unwrap();
            assert_eq!((config.start, config.end), (Some(10), None));
        });
        with_env(
            &env_with(&[
                ("START_CHECKPOINT", Some("10")),
                ("END_CHECKPOINT", Some("20")),
            ]),
            || {
                let config = RunConfig::from_env().unwrap();
                assert_eq!((config.start, config.end), (Some(10), Some(20)));
                assert!(!config.settings(false).write_in_background);
            },
        );
    }

    #[test]
    fn a_range_that_cannot_be_recorded_is_refused() {
        let error = error_with(&[("END_CHECKPOINT", Some("20"))]);
        assert!(error.contains("START_CHECKPOINT is required"), "{error}");
        let error = error_with(&[
            ("START_CHECKPOINT", Some("30")),
            ("END_CHECKPOINT", Some("20")),
        ]);
        assert!(error.contains("precedes START_CHECKPOINT"), "{error}");
        let error = error_with(&[("FOLLOW", Some("false"))]);
        assert!(error.contains("contradicts END_CHECKPOINT"), "{error}");
    }

    /// An EVM recorder's range on a Sui recorder would be ignored, and the
    /// run would follow the chain instead of backfilling.
    #[test]
    fn a_block_range_is_refused_rather_than_ignored() {
        let error = error_with(&[("START_BLOCK", Some("10")), ("END_BLOCK", Some("20"))]);
        assert!(error.contains("reads START_CHECKPOINT"), "{error}");
    }

    /// A recorder with no spool records into a tree nothing ever registers
    /// or uploads, which looks identical to working. Refuse it.
    #[test]
    fn an_unset_segment_spool_is_refused() {
        let error = error_with(&[("MARKET_DATA_SEGMENT_SPOOL", None)]);
        assert!(
            error.contains("MARKET_DATA_SEGMENT_SPOOL is required"),
            "{error}"
        );
    }
}
