//! End-to-end integration test for `envelope_archiver` and
//! `GenericHistoricalSource`.
//!
//! Runs in its own integration-test process so setting
//! `MARKET_DATA_SEGMENT_SPOOL` cannot race with unrelated library unit tests.

use monte_core::{InstrumentId, Side};
use monte_engine::{BookSnapshot, MarketDataEngine, MarketDataPacket, MarketDataUpdate};
use monte_feed::{FeedBookLevel, ScalarUpdate};
use monte_market_data::generic_archive::{ArchiverConfig, EXTERNAL_ARCHIVE_DIR, run_archiver_loop};
use monte_market_data::live_consume::parse_market_data_envelope;
use monte_market_data::live_publish::{
    LiveBookLevel, LiveEnvelopeMeta, LiveMarketDataUpdate, LiveSide, encode_envelope_payload,
    live_updates_from_market_data_updates, market_data_subject,
};
use monte_market_data::recorder_common::AvroCodecChoice;
use monte_market_data::replay::{HistoricalMarketDataReader, HistoricalReplayRun};
use monte_signals::{SignalRegistry, SignalValue};
use serde_json::json;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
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

fn collect_files(root: &Path, extension: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some(extension) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

fn spawn_fake_nats(
    messages: Vec<(String, Vec<u8>)>,
    drop_connection: bool,
    done: Arc<AtomicBool>,
) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        writer
            .write_all(b"INFO {\"server_id\":\"fake\",\"version\":\"2.10.0\"}\r\n")
            .unwrap();
        writer.flush().unwrap();

        let mut subscribed = Vec::new();
        loop {
            let mut line = String::new();
            let read = reader.read_line(&mut line).unwrap();
            if read == 0 {
                break;
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.starts_with("CONNECT ") {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("SUB ") {
                let subject = rest.split_whitespace().next().unwrap().to_owned();
                subscribed.push(subject);
                continue;
            }
            if trimmed == "PING" {
                writer.write_all(b"PONG\r\n").unwrap();
                writer.flush().unwrap();
                break;
            }
        }

        for (subject, payload) in messages {
            write!(writer, "MSG {subject} 1 {}\r\n", payload.len()).unwrap();
            writer.write_all(&payload).unwrap();
            writer.write_all(b"\r\n").unwrap();
        }
        writer.flush().unwrap();

        if !drop_connection {
            while !done.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(20));
            }
        }
        subscribed
    });
    (addr, handle)
}

#[test]
fn envelope_archiver_writes_segments_spool_events_and_replays_with_exact_parity() {
    let root = temp_dir("e2e-parity");
    let spool_dir = root.join("spool");
    let instrument = InstrumentId::from("EXT_MODEL.MONUSDC");
    let subject = market_data_subject("ext_model", "monusdc", "default");

    // 2026-11-23T20:59:50Z .. 21:00:05Z, crossing the 21:00:00Z 60s window boundary.
    const T0: u64 = 1_795_467_590_000_000_000;
    const T1: u64 = 1_795_467_592_000_000_000;
    const T2: u64 = 1_795_467_595_000_000_000;
    const T3: u64 = 1_795_467_601_000_000_000;
    const T4: u64 = 1_795_467_603_000_000_000;
    const END: u64 = 1_795_467_610_000_000_000;

    let envelopes: Vec<Vec<u8>> = vec![
        // Heartbeat / instrument announcement must be ignored.
        json!({
            "schema_version": 1,
            "packet_type": "Heartbeat",
            "instruments": [{"subject": subject, "exchange": "EXT_MODEL", "instrument": "MONUSDC"}]
        })
        .to_string()
        .into_bytes(),
        // 1. Flat BookSnapshot + Scalar in window 1.
        encode_envelope_payload(
            &LiveEnvelopeMeta::new("EXT_MODEL", "MONUSDC", 0, "sess-1", T0 as i64, T0 as i64)
                .with_market_type("spot"),
            &[
                LiveMarketDataUpdate::BookSnapshot {
                    bids: vec![LiveBookLevel::new(0.0250, 1000.0)],
                    asks: vec![LiveBookLevel::new(0.0252, 1200.0)],
                },
                LiveMarketDataUpdate::Scalar {
                    key: "fair_value".to_owned(),
                    value: Some(0.02512),
                },
            ],
            T0,
        )
        .unwrap(),
        // 2. Flat BookDelta + Trade in window 1.
        encode_envelope_payload(
            &LiveEnvelopeMeta::new("EXT_MODEL", "MONUSDC", 1, "sess-1", T1 as i64, T1 as i64),
            &[
                LiveMarketDataUpdate::BookDelta {
                    side: LiveSide::Buy,
                    price: 0.0250,
                    qty_before: Some(1000.0),
                    qty_after: 850.0,
                    level: Some(0),
                },
                LiveMarketDataUpdate::Trade {
                    side: LiveSide::Sell,
                    price: 0.0250,
                    quantity: 150.0,
                    trade_id: Some("t-1".to_owned()),
                },
            ],
            T1,
        )
        .unwrap(),
        // 3. Explicit scalar invalidation via MarketDataUpdate in window 1.
        encode_envelope_payload(
            &LiveEnvelopeMeta::new("EXT_MODEL", "MONUSDC", 2, "sess-1", T2 as i64, T2 as i64),
            &live_updates_from_market_data_updates(vec![MarketDataUpdate::scalar_update(
                ScalarUpdate::new(T2, instrument.clone(), "fair_value", None),
            )]),
            T2,
        )
        .unwrap(),
        // 4. Window 2: full MarketDataUpdate BookSnapshot + scalar recovery.
        encode_envelope_payload(
            &LiveEnvelopeMeta::new("EXT_MODEL", "MONUSDC", 3, "sess-1", T3 as i64, T3 as i64),
            &live_updates_from_market_data_updates(vec![
                MarketDataUpdate::book_snapshot(BookSnapshot::new(
                    T3,
                    instrument.clone(),
                    vec![FeedBookLevel::aggregate(0.0251, 900.0)],
                    vec![FeedBookLevel::aggregate(0.0253, 1100.0)],
                )),
                MarketDataUpdate::scalar_update(ScalarUpdate::new(
                    T3,
                    instrument.clone(),
                    "fair_value",
                    Some(0.02521),
                )),
            ]),
            T3,
        )
        .unwrap(),
        // 5. Window 2: flat scalar with explicit null then another key.
        json!({
            "schema_version": 1,
            "exchange": "EXT_MODEL",
            "instrument": "MONUSDC",
            "channel": "default",
            "publisher_sequence": 4,
            "publisher_session_id": "sess-1",
            "packet_type": "Data",
            "event_ts_ns": T4,
            "received_ts_ns": T4,
            "updates": [
                {"type": "Scalar", "key": "confidence", "value": 0.95},
                {"type": "Scalar", "key": "stale_flag", "value": null}
            ]
        })
        .to_string()
        .into_bytes(),
    ];

    // Expected packets directly from live_consume (exact live parity baseline).
    let expected_packets: Vec<MarketDataPacket> = envelopes
        .iter()
        .filter_map(|payload| parse_market_data_envelope(payload).unwrap())
        .filter_map(|parsed| parsed.packet)
        .collect();
    assert_eq!(expected_packets.len(), 5);

    let messages: Vec<(String, Vec<u8>)> = envelopes
        .iter()
        .map(|payload| (subject.clone(), payload.clone()))
        .collect();

    let done = Arc::new(AtomicBool::new(false));
    let (addr, server_handle) = spawn_fake_nats(messages, true, Arc::clone(&done));

    let config = ArchiverConfig {
        market_data_root: root.clone(),
        archive_dir: root.join(EXTERNAL_ARCHIVE_DIR),
        nats_addr: addr,
        subjects: vec!["md.ext_model.>".to_owned()],
        segment_duration: Some(Duration::from_secs(60)),
        codec: AvroCodecChoice::Null,
        run_seconds: None,
    };
    let stop = AtomicBool::new(false);

    // SAFETY: single-test integration binary; no parallel tests inspect env vars.
    unsafe {
        std::env::set_var("MARKET_DATA_SEGMENT_SPOOL", &spool_dir);
    }
    let run_result = run_archiver_loop(&config, &stop);
    // SAFETY: restore process env before cleanup.
    unsafe {
        std::env::remove_var("MARKET_DATA_SEGMENT_SPOOL");
    }

    // Dropping the fake NATS connection must cause fail-fast Err exit.
    let err = run_result.expect_err("archiver must exit with error on NATS disconnect");
    assert!(
        format!("{err:#}").contains("NATS"),
        "unexpected disconnect error: {err:#}"
    );
    let subscribed = server_handle.join().unwrap();
    assert_eq!(subscribed, vec!["md.ext_model.>"]);

    // Verify two finalized Avro segments under external/ext_model/monusdc/default/2026/11/23/.
    let expected_day_dir = root.join("external/ext_model/monusdc/default/2026/11/23");
    let avro_files = collect_files(&expected_day_dir, "avro");
    assert_eq!(
        avro_files.len(),
        2,
        "expected two rotated finalized segments, got {avro_files:?}"
    );
    for path in &avro_files {
        let stem = path.file_stem().unwrap().to_str().unwrap();
        assert!(
            stem.contains('_'),
            "segment must be finalized (<start>_<end>.avro), got {}",
            path.display()
        );
    }

    // Verify spool received one announcement per finalized segment.
    let spool_events = collect_files(&spool_dir, "json");
    assert_eq!(spool_events.len(), 2, "spool events: {spool_events:?}");
    let mut announced_paths: Vec<PathBuf> = spool_events
        .iter()
        .map(|path| {
            let payload: serde_json::Value =
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert_eq!(payload["schema_version"], 1);
            PathBuf::from(payload["local_path"].as_str().unwrap())
        })
        .collect();
    announced_paths.sort();
    assert_eq!(announced_paths, avro_files);

    // Verify GenericHistoricalSource replays exact packets (one-shot and continuous).
    let reader = HistoricalMarketDataReader::new(Some(root.clone())).unwrap();
    let replayed = reader.load_packets(&instrument, T0, END).unwrap();
    assert_eq!(replayed, expected_packets);

    let run =
        HistoricalReplayRun::from_paths(Some(root.clone()), [instrument.clone()], T0, END).unwrap();
    let mut continuous_stream = run
        .load_continuous_packet_stream(5_000_000_000)
        .unwrap();
    let continuous_packets: Vec<MarketDataPacket> = continuous_stream.by_ref().collect();
    continuous_stream.take_error().unwrap();
    assert_eq!(continuous_packets, expected_packets);

    // Feed replayed packets through MarketDataEngine with Midpoint + ExternalScalar.
    let signal_configs = vec![
        serde_json::from_value(json!({
            "id": "Midpoint:m",
            "type": "Midpoint",
            "instrument": "EXT_MODEL.MONUSDC"
        }))
        .unwrap(),
        serde_json::from_value(json!({
            "id": "ExternalScalar:fv",
            "type": "ExternalScalar",
            "instrument": "EXT_MODEL.MONUSDC",
            "key": "fair_value"
        }))
        .unwrap(),
        serde_json::from_value(json!({
            "id": "ExternalScalar:conf",
            "type": "ExternalScalar",
            "instrument": "EXT_MODEL.MONUSDC",
            "key": "confidence"
        }))
        .unwrap(),
    ];
    let mut engine = MarketDataEngine::from_signal_configs(
        &signal_configs,
        [instrument.clone()],
        &SignalRegistry::with_builtins(),
    )
    .unwrap();
    for packet in replayed {
        engine.on_packet(packet);
        engine.on_before_end_of_packet();
        engine.on_after_packet();
    }
    assert!(engine.feed_is_valid(&instrument));
    assert_eq!(
        engine
            .signal_snapshot(&monte_core::SignalId::from("ExternalScalar:fv"))
            .unwrap()
            .value,
        SignalValue::Number(0.02521)
    );
    assert_eq!(
        engine
            .signal_snapshot(&monte_core::SignalId::from("ExternalScalar:conf"))
            .unwrap()
            .value,
        SignalValue::Number(0.95)
    );
    assert_eq!(engine.feeds[&instrument].best_bid().unwrap().price, 0.0251);
    assert_eq!(engine.feeds[&instrument].best_ask().unwrap().price, 0.0253);

    // Unknown non-external exchange with no archive still errors as unsupported.
    let unknown = reader
        .load_packets(&InstrumentId::from("UNKNOWNVENUE.FOO"), T0, END)
        .unwrap_err();
    assert!(
        format!("{unknown:#}").contains("unsupported historical market data exchange UNKNOWNVENUE"),
        "{unknown:#}"
    );
    assert_eq!(
        expected_packets[1].updates()[1]
            .as_trade_update()
            .unwrap()
            .side,
        Side::Sell
    );

    let _ = fs::remove_dir_all(&root);
}
