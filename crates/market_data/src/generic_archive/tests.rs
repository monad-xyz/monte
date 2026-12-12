use super::config::{
    ArchiverConfig, parse_subjects, subjects_overlap, validate_non_overlapping_subjects,
};
use super::writer::sanitize_path_component;
use crate::recorder_common::AvroCodecChoice;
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
