use super::config::{ArchiverConfig, parse_subjects};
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
        parse_subjects(" md.ext.>, md.*.*.bbo, md.ext.> , ").unwrap(),
        vec!["md.ext.>", "md.*.*.bbo"]
    );
    assert!(parse_subjects("").is_err());
    assert!(parse_subjects("   ,  ").is_err());
    assert!(parse_subjects("md.ext.> bad").is_err());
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
            ("ARCHIVE_NATS_SUBJECTS", Some("md.ext.>,md.*.*.bbo")),
            ("SEGMENT_SECONDS", Some("60")),
            ("AVRO_CODEC", Some("null")),
        ],
        || {
            let cfg = ArchiverConfig::from_env().unwrap();
            assert_eq!(cfg.nats_addr, "127.0.0.1:4222");
            assert_eq!(cfg.subjects, vec!["md.ext.>", "md.*.*.bbo"]);
            assert_eq!(cfg.segment_duration, Some(Duration::from_secs(60)));
            assert_eq!(cfg.codec, AvroCodecChoice::Null);
        },
    );
    let _ = fs::remove_dir_all(&root);
}
