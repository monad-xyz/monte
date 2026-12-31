//! Profiling counters for historical market data replay.

use monte_engine::MarketDataPacket;
use monte_signals::TimedCounter;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HistoricalReplayProfile {
    enabled: bool,
    instrument_load: TimedCounter,
    avro_read: TimedCounter,
    packet_normalize: TimedCounter,
    packet_merge: TimedCounter,
    instruments_loaded: u64,
    raw_events_loaded: u64,
    packets_emitted: u64,
    updates_emitted: u64,
}

impl HistoricalReplayProfile {
    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(super) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub(super) fn record_instrument_load(
        &mut self,
        elapsed: Duration,
        packets: &[MarketDataPacket],
    ) {
        self.instrument_load.record(elapsed);
        self.instruments_loaded += 1;
        self.packets_emitted += packets.len() as u64;
        self.updates_emitted += packets
            .iter()
            .map(|packet| packet.len() as u64)
            .sum::<u64>();
    }

    pub(super) fn record_avro_read(&mut self, elapsed: Duration, raw_events_loaded: usize) {
        self.avro_read.record(elapsed);
        self.raw_events_loaded += raw_events_loaded as u64;
    }

    pub(super) fn record_packet_normalize(&mut self, elapsed: Duration) {
        self.packet_normalize.record(elapsed);
    }

    pub(super) fn record_packet_merge(&mut self, elapsed: Duration) {
        self.packet_merge.record(elapsed);
    }

    pub(super) fn merge_from(&mut self, other: Self) {
        self.instrument_load.count += other.instrument_load.count;
        self.instrument_load.total += other.instrument_load.total;
        self.avro_read.count += other.avro_read.count;
        self.avro_read.total += other.avro_read.total;
        self.packet_normalize.count += other.packet_normalize.count;
        self.packet_normalize.total += other.packet_normalize.total;
        self.packet_merge.count += other.packet_merge.count;
        self.packet_merge.total += other.packet_merge.total;
        self.instruments_loaded += other.instruments_loaded;
        self.raw_events_loaded += other.raw_events_loaded;
        self.packets_emitted += other.packets_emitted;
        self.updates_emitted += other.updates_emitted;
    }

    pub(super) fn summary(&self) -> String {
        let mut output = String::new();
        writeln!(&mut output, "historical_replay:").expect("write to string");
        writeln!(
            &mut output,
            "  instruments_loaded: {}",
            self.instruments_loaded
        )
        .expect("write to string");
        writeln!(
            &mut output,
            "  raw_events_loaded: {}",
            self.raw_events_loaded
        )
        .expect("write to string");
        writeln!(&mut output, "  packets_emitted: {}", self.packets_emitted)
            .expect("write to string");
        writeln!(&mut output, "  updates_emitted: {}", self.updates_emitted)
            .expect("write to string");
        write_replay_profile_counter_line(&mut output, "instrument_load", &self.instrument_load);
        write_replay_profile_counter_line(&mut output, "avro_read", &self.avro_read);
        write_replay_profile_counter_line(&mut output, "packet_normalize", &self.packet_normalize);
        write_replay_profile_counter_line(&mut output, "packet_merge", &self.packet_merge);
        output
    }
}

pub(crate) fn replay_profile_start(profile: Option<&HistoricalReplayProfile>) -> Option<Instant> {
    profile.and_then(|profile| profile.enabled().then(Instant::now))
}

pub(crate) fn record_replay_avro_read(
    profile: Option<&mut HistoricalReplayProfile>,
    start: Option<Instant>,
    raw_events_loaded: usize,
) {
    if let (Some(profile), Some(start)) = (profile, start) {
        profile.record_avro_read(start.elapsed(), raw_events_loaded);
    }
}

fn write_replay_profile_counter_line(output: &mut String, label: &str, counter: &TimedCounter) {
    writeln!(
        output,
        "  {label}: count={} total={} avg={}",
        counter.count,
        format_replay_profile_duration(counter.total),
        counter
            .average_ns()
            .map(format_replay_profile_ns)
            .unwrap_or_else(|| "n/a".to_owned())
    )
    .expect("write to string");
}

fn format_replay_profile_duration(duration: Duration) -> String {
    format!("{:.3}ms", duration.as_secs_f64() * 1_000.0)
}

fn format_replay_profile_ns(ns: u128) -> String {
    if ns >= 1_000_000 {
        format!("{:.3}ms", ns as f64 / 1_000_000.0)
    } else if ns >= 1_000 {
        format!("{:.3}us", ns as f64 / 1_000.0)
    } else {
        format!("{ns}ns")
    }
}
