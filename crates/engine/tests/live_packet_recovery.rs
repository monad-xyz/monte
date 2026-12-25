use monte_core::signal_envelope::SignalOutputValue;
use monte_core::{InstrumentId, MarketDataTrigger, Side};
use monte_engine::live_feed_health::{
    FeedEnvelopeRef, LiveFeedHealth, PrepareDeferredOutcome, PreparePacketOutcome,
};
use monte_engine::{BookSnapshot, MarketDataEngine, MarketDataPacket, MarketDataUpdate};
use monte_feed::{FeedBookLevel, TradeUpdate};
use monte_signals::{SignalRegistry, SignalValue};
use std::sync::Arc;

const SECOND: u64 = 1_000_000_000;
const START: u64 = 1_000 * SECOND;

fn envelope<'a>(id: &'a InstrumentId, session: &'a str, seq: u64) -> FeedEnvelopeRef<'a> {
    FeedEnvelopeRef {
        instrument: id,
        publisher_sequence: Some(seq),
        publisher_session_id: Some(session),
        event_ts_ns: None,
    }
}

fn image(id: &InstrumentId, ts: u64) -> MarketDataPacket {
    let book = BookSnapshot::new(
        ts,
        id.clone(),
        [FeedBookLevel::aggregate(100.0, 5.0)],
        [FeedBookLevel::aggregate(102.0, 5.0)],
    );
    MarketDataPacket::single(MarketDataUpdate::recorder_book_snapshot(book))
}

fn setup(id: &InstrumentId) -> (MarketDataEngine, LiveFeedHealth) {
    let engine =
        MarketDataEngine::from_signal_configs(&[], [id.clone()], &SignalRegistry::with_builtins())
            .unwrap();
    let health = LiveFeedHealth::new(Default::default(), &Default::default(), 2 * SECOND);
    (engine, health)
}

fn deliver(
    md: &mut MarketDataEngine,
    h: &mut LiveFeedHealth,
    e: FeedEnvelopeRef<'_>,
    p: MarketDataPacket,
) {
    let now = p.timestamp();
    h.observe_envelope(md, e, Some(&p), now);
    let PreparePacketOutcome::Processed {
        packet: Some(kept), ..
    } = h.prepare_packet(md, p, Some(e), now)
    else {
        panic!("expected a kept packet")
    };
    md.on_packet(kept);
}

#[test]
fn deferring_a_recorder_image_preserves_the_order_guard() {
    let id = InstrumentId::from("BINANCE.BTCUSDT");
    for ts in [START, START + 1, START - 1] {
        for deferred in [false, true] {
            let (mut md, mut h) = setup(&id);
            deliver(&mut md, &mut h, envelope(&id, "a", 0), image(&id, START));
            assert!(md.feed_is_valid(&id));

            let e = envelope(&id, "a", 2);
            let now = START + SECOND;
            let snapshot = image(&id, ts);
            h.observe_envelope(&mut md, e, Some(&snapshot), now);
            assert!(md.feed_is_gapped(&id));
            let packet = if deferred {
                let PrepareDeferredOutcome::DecodeNeeded { token, .. } =
                    h.prepare_deferred_preview(&mut md, &snapshot, Some(e), None, now)
                else {
                    panic!("expected a recovery image")
                };
                assert_eq!(h.next_hold_expiry_ns(), None);
                let decoded = image(&id, ts);
                let (Some(kept), _) = h.complete_deferred_packet(&mut md, decoded, Some(e), token)
                else {
                    panic!("expected decoded image to be kept")
                };
                kept
            } else {
                let PreparePacketOutcome::Processed {
                    packet: Some(kept), ..
                } = h.prepare_packet(&mut md, snapshot, Some(e), now)
                else {
                    panic!("expected a recovery image")
                };
                kept
            };
            md.on_packet(packet);
            h.release_expired_holds(&mut md, now + 3 * SECOND);
            assert_eq!(
                md.feed_is_valid(&id),
                ts >= START,
                "ts={ts}, deferred={deferred}"
            );
        }
    }
}

#[test]
fn a_repeated_image_cannot_disable_future_silence_checks() {
    let id = InstrumentId::from("BINANCE.BTCUSDT");
    let (mut md, mut h) = setup(&id);
    deliver(
        &mut md,
        &mut h,
        FeedEnvelopeRef::direct(&id),
        image(&id, START),
    );
    assert!(md.feed_is_valid(&id));
    let now = START + 31 * SECOND;
    h.hold_silent_feeds(&mut md, now);
    assert!(md.feed_is_stale(&id));

    let repeated = image(&id, START);
    h.silence_mut().heard_direct(&md, &id, &repeated, now);
    if let PreparePacketOutcome::Processed {
        packet: Some(p), ..
    } = h.prepare_packet_with_stale_override(&mut md, repeated, None, Some(false), now)
    {
        md.on_packet(p);
    }
    assert!(
        h.next_silence_check_ns().is_some(),
        "re-armed silence deadline must be scheduled"
    );
    h.hold_silent_feeds(&mut md, now + 3600 * SECOND);
    assert!(
        !md.feed_is_valid(&id),
        "still valid after an hour of silence, next check {:?}",
        h.next_silence_check_ns()
    );
}

#[test]
fn a_preview_alone_cannot_release_a_restart_hold() {
    let id = InstrumentId::from("KRAKEN.BTCUSDP");
    let (mut md, mut h) = setup(&id);
    deliver(&mut md, &mut h, envelope(&id, "a", 0), image(&id, START));
    assert!(md.feed_is_valid(&id));
    let trade = MarketDataPacket::trade_update(
        id.clone(),
        TradeUpdate::new(START + 1, Side::Buy, 101.0, 0.1),
    );
    deliver(&mut md, &mut h, envelope(&id, "b", 0), trade);
    assert!(md.feed_is_gapped(&id));

    let e = envelope(&id, "b", 1);
    let preview = image(&id, START + 2);
    h.observe_envelope(&mut md, e, Some(&preview), START + 2);
    let PrepareDeferredOutcome::DecodeNeeded { token, .. } =
        h.prepare_deferred_preview(&mut md, &preview, Some(e), None, START + 2)
    else {
        panic!("expected preview to require full decode")
    };
    assert!(
        h.sequences().reseeding.contains(&id),
        "reseeding must remain set before full decode commits"
    );
    assert!(
        md.feed_is_gapped(&id),
        "full image has not been decoded yet"
    );

    // Committing the decoded image releases the restart hold cleanly.
    let decoded = image(&id, START + 2);
    let (Some(kept), _) = h.complete_deferred_packet(&mut md, decoded, Some(e), token) else {
        panic!("expected decoded image to be kept")
    };
    md.on_packet(kept);
    assert!(!h.sequences().reseeding.contains(&id));
    assert!(!md.feed_is_gapped(&id));
    assert!(md.feed_is_valid(&id));
}

#[test]
fn a_kept_replay_image_preserves_the_archive_trigger() {
    let id = InstrumentId::from("BINANCE.BTCUSDT");
    let (mut md, mut h) = setup(&id);
    let mut packet = image(&id, START);
    let trigger = Arc::new(MarketDataTrigger {
        exchange: "BINANCE".into(),
        instrument: id.clone(),
        channel: Some("default".into()),
        publisher_session_id: Some("a".into()),
        publisher_sequence: Some(12),
        source_sequence: Some(100),
    });
    packet.archived_trigger = Some(trigger.clone());
    h.silence_mut().heard_direct(&md, &id, &packet, START);
    let PreparePacketOutcome::Processed {
        packet: Some(kept), ..
    } = h.prepare_packet_with_stale_override(&mut md, packet, None, Some(false), START)
    else {
        panic!("expected a seed image")
    };
    assert_eq!(kept.archived_trigger, Some(trigger));
}

#[test]
fn signal_output_value_converts_from_signal_value_via_public_api() {
    assert_eq!(
        SignalOutputValue::from_signal_value(&SignalValue::Number(12.5)),
        Some(SignalOutputValue::Number(12.5))
    );
    assert_eq!(
        SignalOutputValue::from_signal_value(&SignalValue::Number(f64::NAN)),
        None
    );
    assert_eq!(
        SignalOutputValue::from_signal_value(&SignalValue::Integer(i128::from(u64::MAX) + 5)),
        Some(SignalOutputValue::Integer(i128::from(u64::MAX) + 5))
    );
    assert_eq!(
        SignalOutputValue::from_signal_value(&SignalValue::Text("ok".to_owned())),
        Some(SignalOutputValue::Text("ok".to_owned()))
    );
}
