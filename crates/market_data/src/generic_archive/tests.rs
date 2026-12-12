use super::config::{
    ArchiverConfig, parse_subjects, subjects_overlap, validate_non_overlapping_subjects,
};
use super::writer::{
    EnvelopeArchiveWriters, SequenceGap, SequenceTracker, sanitize_path_component,
};
use crate::live_consume::EnvelopeMeta;
use crate::recorder_common::AvroCodecChoice;
use monte_core::InstrumentId;
use monte_engine::MarketDataPacket;
use monte_feed::ScalarUpdate;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "monte-generic-archive-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn parse_subjects_dedupes_and_rejects_invalid_entries() {
    assert_eq!(
        parse_subjects(" md.ext.>, md.binance.*.bbo, md.ext.> , ").unwrap(),
        vec!["md.ext.>", "md.binance.*.bbo"]
    );
    for invalid in [
        "",
        "   ,  ",
        "md.ext.> bad",
        "md.>.bbo",
        ">.a",
        "a..b",
        ".a",
        "a.",
    ] {
        assert!(
            parse_subjects(invalid).is_err(),
            "expected invalid pattern {invalid:?} to fail"
        );
    }
}

#[test]
fn subjects_overlap_matches_nats_wildcard_semantics() {
    for (a, b) in [
        ("md.>", "md.binance.*.bbo"),
        ("md.a.*", "md.*.b"),
        (">", "md.a"),
        ("md.ext.>", "md.*.*.bbo"),
        ("md.>", "md.a.>"),
        ("*", ">"),
        ("md.a.b", "md.a.b"),
    ] {
        assert!(
            subjects_overlap(a, b),
            "expected {a:?} and {b:?} to overlap"
        );
        assert!(
            subjects_overlap(b, a),
            "expected {b:?} and {a:?} to overlap"
        );
    }

    for (a, b) in [
        ("md.>", "md"),
        ("md.ext.>", "md.*"),
        ("md.*.>", "md.a"),
        ("md.binance.*.default", "md.binance.*.bbo"),
        ("md.binance.>", "md.okx.>"),
        ("md.a.b", "md.a"),
    ] {
        assert!(
            !subjects_overlap(a, b),
            "expected {a:?} and {b:?} to be disjoint"
        );
        assert!(
            !subjects_overlap(b, a),
            "expected {b:?} and {a:?} to be disjoint"
        );
    }
}

#[test]
fn parse_subjects_rejects_overlapping_wildcards_and_accepts_disjoint_sets() {
    for overlapping in [
        "md.>,md.binance.*.bbo",
        "md.a.*,md.*.b",
        "md.ext.>,md.*.*.bbo",
        ">,md.a",
    ] {
        let err = parse_subjects(overlapping).unwrap_err();
        assert!(
            format!("{err:#}").contains("overlapping"),
            "expected overlap error for {overlapping:?}, got: {err:#}"
        );
    }

    assert_eq!(
        parse_subjects("md.binance.*.default,md.binance.*.bbo").unwrap(),
        vec!["md.binance.*.default", "md.binance.*.bbo"]
    );
    assert_eq!(
        parse_subjects("md.binance.>,md.okx.>").unwrap(),
        vec!["md.binance.>", "md.okx.>"]
    );
    assert_eq!(parse_subjects("md.>,md").unwrap(), vec!["md.>", "md"]);

    // Direct validation rejects exact repeats too (parse_subjects deduplicates them first).
    let dup_err =
        validate_non_overlapping_subjects(&["md.ext.>".to_owned(), "md.ext.>".to_owned()])
            .unwrap_err();
    assert!(format!("{dup_err:#}").contains("overlapping"));
}

#[test]
fn sanitize_path_component_blocks_traversal_and_lowercases() {
    assert_eq!(
        sanitize_path_component("EXT_MODEL", "exchange").unwrap(),
        "ext_model"
    );
    assert_eq!(
        sanitize_path_component("Equity.US.SPYUSD", "instrument").unwrap(),
        "equity.us.spyusd"
    );
    assert!(sanitize_path_component("", "channel").is_err());
    assert!(sanitize_path_component(".", "channel").is_err());
    assert!(sanitize_path_component("..", "channel").is_err());
}

#[test]
fn env_config_requires_spool_nats_url_and_subjects() {
    let root = temp_dir("env-config");
    crate::test_env::with_env(
        &[
            ("MARKET_DATA_ROOT", Some(root.to_str().unwrap())),
            ("MARKET_DATA_SEGMENT_SPOOL", None),
            ("MARKET_DATA_NATS_URL", Some("nats://127.0.0.1:4222")),
            ("NATS_URL", None),
            ("NATS_ADDR", None),
            ("ARCHIVE_NATS_SUBJECTS", Some("md.ext.>")),
        ],
        || {
            assert!(ArchiverConfig::from_env().is_err());
        },
    );
    crate::test_env::with_env(
        &[
            ("MARKET_DATA_ROOT", Some(root.to_str().unwrap())),
            ("MARKET_DATA_SEGMENT_SPOOL", Some("none")),
            ("MARKET_DATA_NATS_URL", None),
            ("NATS_URL", None),
            ("NATS_ADDR", None),
            ("ARCHIVE_NATS_SUBJECTS", Some("md.ext.>")),
        ],
        || {
            assert!(ArchiverConfig::from_env().is_err());
        },
    );
    crate::test_env::with_env(
        &[
            ("MARKET_DATA_ROOT", Some(root.to_str().unwrap())),
            ("MARKET_DATA_SEGMENT_SPOOL", Some("none")),
            ("MARKET_DATA_NATS_URL", None),
            ("NATS_URL", Some("nats://127.0.0.1:4222")),
            ("ARCHIVE_NATS_SUBJECTS", Some("md.ext.>,md.binance.*.bbo")),
            ("SEGMENT_SECONDS", Some("60")),
            ("AVRO_CODEC", Some("null")),
        ],
        || {
            let cfg = ArchiverConfig::from_env().unwrap();
            assert_eq!(cfg.nats_addr, "127.0.0.1:4222");
            assert_eq!(cfg.subjects, vec!["md.ext.>", "md.binance.*.bbo"]);
            assert_eq!(cfg.segment_duration, Some(Duration::from_secs(60)));
            assert_eq!(cfg.codec, AvroCodecChoice::Null);
        },
    );
    crate::test_env::with_env(
        &[
            ("MARKET_DATA_ROOT", Some(root.to_str().unwrap())),
            ("MARKET_DATA_SEGMENT_SPOOL", Some("none")),
            ("MARKET_DATA_NATS_URL", None),
            ("NATS_URL", Some("nats://127.0.0.1:4222")),
            ("ARCHIVE_NATS_SUBJECTS", Some("md.>,md.binance.*.bbo")),
        ],
        || {
            let err = ArchiverConfig::from_env().unwrap_err();
            assert!(format!("{err:#}").contains("overlapping"));
        },
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn sequence_tracker_detects_gaps_ignores_reorders_and_resets_on_session_change() {
    let mut tracker = SequenceTracker::default();
    assert_eq!(tracker.observe(Some("sess-1"), Some(0)), None);
    assert_eq!(tracker.observe(Some("sess-1"), Some(1)), None);
    // Out-of-order / duplicate does not report a gap or rewind the high-water mark.
    assert_eq!(tracker.observe(Some("sess-1"), Some(1)), None);
    assert_eq!(tracker.observe(Some("sess-1"), Some(0)), None);
    assert_eq!(tracker.observe(Some("sess-1"), Some(2)), None);
    // Jumping from 2 to 5 reports 2 missed envelopes (3 and 4) and advances to 5.
    assert_eq!(
        tracker.observe(Some("sess-1"), Some(5)),
        Some(SequenceGap {
            expected: 3,
            actual: 5,
            missed: 2,
        })
    );
    assert_eq!(tracker.observe(Some("sess-1"), Some(6)), None);

    // Session change resets cleanly even if the new session restarts at 0 or higher.
    assert_eq!(tracker.observe(Some("sess-2"), Some(0)), None);
    assert_eq!(tracker.observe(Some("sess-2"), Some(1)), None);
    assert_eq!(tracker.observe(Some("sess-3"), Some(10)), None);
    assert_eq!(
        tracker.observe(Some("sess-3"), Some(13)),
        Some(SequenceGap {
            expected: 11,
            actual: 13,
            missed: 2,
        })
    );
}

#[test]
fn envelope_archive_writers_tracks_sequence_gaps_and_resets_across_sessions() {
    let root = temp_dir("sequence-gaps");
    let make_meta = |session: &str, seq: u64, ts: u64| EnvelopeMeta {
        feed_id: "EXT_MODEL.MONUSDC.default".to_owned(),
        exchange: "EXT_MODEL".to_owned(),
        instrument: InstrumentId::from("EXT_MODEL.MONUSDC"),
        channel: "default".to_owned(),
        market_type: None,
        publisher_sequence: Some(seq),
        publisher_session_id: Some(session.to_owned()),
        event_ts_ns: Some(ts),
        received_ts_ns: Some(ts),
        normalized_ts_ns: Some(ts),
        published_ts_ns: Some(ts),
    };
    let make_packet = |ts: u64, val: f64| {
        MarketDataPacket::scalar_update(ScalarUpdate::new(ts, "EXT_MODEL.MONUSDC", "alpha", Some(val)))
    };

    const T0: u64 = 1_795_467_590_000_000_000;
    crate::test_env::with_env(&[("MARKET_DATA_SEGMENT_SPOOL", Some("none"))], || {
        let mut writers = EnvelopeArchiveWriters::new(
            root.join("external"),
            Some(Duration::from_secs(60)),
            AvroCodecChoice::Null,
        );
        writers
            .write_packet(&make_meta("sess-1", 0, T0), &make_packet(T0, 1.0), T0 as i64)
            .unwrap();
        // Empty-updates envelope consumes sequence 1 cleanly.
        writers.observe_empty_envelope(&make_meta("sess-1", 1, T0 + 1));
        writers
            .write_packet(
                &make_meta("sess-1", 2, T0 + 2),
                &make_packet(T0 + 2, 2.0),
                (T0 + 2) as i64,
            )
            .unwrap();
        assert_eq!(writers.sequence_gaps_detected(), 0);

        // Skipping sequence 3 and 4 triggers one gap warning.
        writers
            .write_packet(
                &make_meta("sess-1", 5, T0 + 5),
                &make_packet(T0 + 5, 3.0),
                (T0 + 5) as i64,
            )
            .unwrap();
        assert_eq!(writers.sequence_gaps_detected(), 1);

        // Session change resets tracking cleanly without incrementing gap count.
        writers
            .write_packet(
                &make_meta("sess-2", 0, T0 + 6),
                &make_packet(T0 + 6, 4.0),
                (T0 + 6) as i64,
            )
            .unwrap();
        writers
            .write_packet(
                &make_meta("sess-2", 1, T0 + 7),
                &make_packet(T0 + 7, 5.0),
                (T0 + 7) as i64,
            )
            .unwrap();
        assert_eq!(writers.sequence_gaps_detected(), 1);

        writers.close_all((T0 + 10) as i64).unwrap();
    });
    let _ = fs::remove_dir_all(&root);
}
