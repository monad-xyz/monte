//! Live feed validity tracking for `monte_signal_runner`: staleness from late
//! data, silence timeouts, publisher-sequence gap holds, and recorder snapshot
//! filtering. Mirrors Monte's `docs/architecture/feed-validity.md` semantics.

use monte_config::{DEFAULT_STALE_FEED_AGE_SECONDS, OnchainBlocks, SignalRunnerConfig};
use monte_core::InstrumentId;
use monte_engine::{MarketDataEngine, MarketDataPacket, MarketDataUpdate, SourceExchange};
use monte_market_data::live_consume::{
    DEFAULT_CHANNEL, EnvelopeMeta, ParsedEnvelope, live_channels,
    market_data_subject_for_instrument, subject_matches,
};
use std::collections::{BTreeMap, BTreeSet};

/// Standard age threshold after which arriving data marks a feed stale (30 s).
pub(super) const DEFAULT_STALE_FEED_AGE_NS: u64 =
    (DEFAULT_STALE_FEED_AGE_SECONDS as u64) * 1_000_000_000;

/// Age threshold under which a stale feed becomes fresh again (2 s).
pub(super) const FRESH_FEED_AGE_NS: u64 = 2_000_000_000;

/// Duration a feed stays held invalid after skipped publisher sequences (10 s).
pub(super) const DEFAULT_FEED_GAP_HOLD_NS: u64 = 10_000_000_000;

/// On-chain recorder minute book snapshot cadence added to the silence limit.
const ONCHAIN_SNAPSHOT_INTERVAL_NS: u64 = 60_000_000_000;

#[derive(Debug, Default)]
pub(super) struct EnvelopeObservation {
    pub(super) validity_changed: bool,
    pub(super) logs: Vec<String>,
}

#[derive(Debug)]
pub(super) struct PreparedPacket {
    pub(super) packet: Option<MarketDataPacket>,
    pub(super) age_validity_changed: bool,
    pub(super) logs: Vec<String>,
}

#[derive(Debug)]
pub(super) struct FeedHealth {
    stale_age_ns: u64,
    fresh_age_ns: u64,
    gap_hold_ns: u64,
    sequences: FeedSequences,
    silence: FeedSilence,
}

impl FeedHealth {
    pub(super) fn from_config(config: &SignalRunnerConfig) -> Self {
        let stale_age_ns = config
            .stale_feed_age_seconds
            .map(|seconds| (seconds * 1e9) as u64)
            .unwrap_or(DEFAULT_STALE_FEED_AGE_NS)
            .max(1);
        let fresh_age_ns = FRESH_FEED_AGE_NS.min(stale_age_ns / 2).max(1);
        Self {
            stale_age_ns,
            fresh_age_ns,
            gap_hold_ns: DEFAULT_FEED_GAP_HOLD_NS,
            sequences: FeedSequences::default(),
            silence: FeedSilence::from_config(config, stale_age_ns),
        }
    }

    #[cfg(test)]
    pub(super) fn set_gap_hold_ns(&mut self, gap_hold_ns: u64) {
        self.gap_hold_ns = gap_hold_ns;
    }

    /// Account for one live envelope's sequence and silence heartbeat before
    /// its packet (if any) is applied.
    pub(super) fn observe_envelope(
        &mut self,
        market_data: &mut MarketDataEngine,
        envelope: &ParsedEnvelope,
        now_ns: u64,
    ) -> EnvelopeObservation {
        let mut observation = EnvelopeObservation::default();
        if let Some((validity_changed, message)) =
            self.sequences
                .observe(market_data, &envelope.meta, now_ns, self.gap_hold_ns)
        {
            observation.validity_changed |= validity_changed;
            observation.logs.push(message);
        }
        self.silence.heard_envelope(market_data, envelope, now_ns);
        observation
    }

    /// Apply feed-age staleness/recovery checks and drop redundant recorder
    /// snapshots for already-seeded feeds.
    pub(super) fn prepare_packet(
        &mut self,
        market_data: &mut MarketDataEngine,
        packet: MarketDataPacket,
        envelope: Option<&EnvelopeMeta>,
        now_ns: u64,
    ) -> PreparedPacket {
        let mut logs = Vec::new();
        let skip_age = !self.silence.last_envelope_was_new(packet.instrument())
            || is_unexpected_snapshot(&packet, market_data);
        let age_validity_changed = if skip_age {
            false
        } else if let Some(message) = update_feed_age(
            market_data,
            &packet,
            envelope,
            now_ns,
            self.stale_age_ns,
            self.fresh_age_ns,
        ) {
            logs.push(message);
            true
        } else {
            false
        };
        let packet = without_seeded_recorder_snapshots(packet, market_data, &mut self.sequences);
        logs.extend(std::mem::take(&mut self.sequences.errors));
        PreparedPacket {
            packet,
            age_validity_changed,
            logs,
        }
    }

    pub(super) fn release_expired_holds(
        &mut self,
        market_data: &mut MarketDataEngine,
        now_ns: u64,
    ) -> Vec<String> {
        self.sequences
            .release_expired(market_data, now_ns, self.gap_hold_ns)
    }

    pub(super) fn hold_silent_feeds(
        &mut self,
        market_data: &mut MarketDataEngine,
        now_ns: u64,
    ) -> Vec<String> {
        self.silence.hold_silent(market_data, now_ns)
    }

    pub(super) fn next_hold_expiry_ns(&self) -> Option<u64> {
        self.sequences.next_hold_expiry_ns()
    }

    pub(super) fn next_silence_check_ns(&self) -> Option<u64> {
        self.silence.next_check_ns()
    }
}

#[derive(Debug, Default)]
struct FeedSequences {
    feeds: BTreeMap<InstrumentId, FeedSequence>,
    reseeding: BTreeSet<InstrumentId>,
    unexpected_snapshots: BTreeMap<InstrumentId, u64>,
    errors: Vec<String>,
}

#[derive(Debug)]
struct FeedSequence {
    session: Option<String>,
    last_sequence: u64,
    hold_until_ns: Option<u64>,
}

impl FeedSequences {
    fn observe(
        &mut self,
        market_data: &mut MarketDataEngine,
        envelope: &EnvelopeMeta,
        now_ns: u64,
        gap_hold_ns: u64,
    ) -> Option<(bool, String)> {
        let sequence = envelope.publisher_sequence?;
        let session = envelope.publisher_session_id.as_deref();
        let instrument = &envelope.instrument;
        let Some(tracked) = self.feeds.get_mut(instrument) else {
            self.feeds.insert(
                instrument.clone(),
                FeedSequence {
                    session: session.map(str::to_owned),
                    last_sequence: sequence,
                    hold_until_ns: None,
                },
            );
            return None;
        };
        let restarted = tracked.session.as_deref() != session;
        let last_sequence = tracked.last_sequence;
        let previous_session = restarted.then(|| tracked.session.clone()).flatten();
        if restarted {
            tracked.session = session.map(str::to_owned);
            self.reseeding.insert(instrument.clone());
        }
        tracked.last_sequence = if restarted {
            sequence
        } else {
            last_sequence.max(sequence)
        };
        let (missing, from) = match restarted {
            true => (sequence, None),
            false if sequence <= last_sequence => return None,
            false => (sequence - last_sequence - 1, Some(last_sequence)),
        };
        if !market_data.feeds.contains_key(instrument) {
            return None;
        }
        if missing == 0 {
            if restarted {
                return Some((
                    false,
                    format!(
                        "feed {instrument} publisher session changed from {} to {} \
                         (recorder restart or resync)",
                        previous_session.as_deref().unwrap_or("none"),
                        session.unwrap_or("none"),
                    ),
                ));
            }
            return None;
        }
        tracked.hold_until_ns = Some(now_ns.saturating_add(gap_hold_ns));
        let changed = market_data.set_feed_gapped(instrument, true);
        let session_clause =
            session.map_or(String::new(), |id| format!(" on publisher_session_id {id}"));
        let origin = match from {
            Some(last) => format!("went from {last} to"),
            None => "began a new session at".to_owned(),
        };
        Some((
            changed,
            format!(
                "feed {instrument} lost {missing} message{}: publisher_sequence {origin} \
                 {sequence}{session_clause}; holding invalid for {:.1}s",
                if missing == 1 { "" } else { "s" },
                gap_hold_ns as f64 / 1e9,
            ),
        ))
    }

    fn next_hold_expiry_ns(&self) -> Option<u64> {
        self.feeds
            .values()
            .filter_map(|tracked| tracked.hold_until_ns)
            .min()
    }

    fn release_expired(
        &mut self,
        market_data: &mut MarketDataEngine,
        now_ns: u64,
        gap_hold_ns: u64,
    ) -> Vec<String> {
        let mut released = Vec::new();
        for (instrument, tracked) in &mut self.feeds {
            if tracked.hold_until_ns.is_none_or(|until| now_ns < until) {
                continue;
            }
            tracked.hold_until_ns = None;
            if market_data.set_feed_gapped(instrument, false) {
                released.push(format!(
                    "feed {instrument} valid again after {:.1}s hold for lost messages",
                    gap_hold_ns as f64 / 1e9,
                ));
            }
        }
        released
    }
}

#[derive(Debug)]
struct FeedSilence {
    offchain_default_ns: u64,
    onchain_default_ns: u64,
    limits_ns: BTreeMap<InstrumentId, u64>,
    feeds: BTreeMap<InstrumentId, HeardFeed>,
}

#[derive(Debug)]
struct HeardFeed {
    last_heard_ns: u64,
    session: Option<String>,
    last_packet_ts_ns: Option<u64>,
    last_envelope_was_new: bool,
    limit_ns: u64,
    silent: bool,
}

impl FeedSilence {
    fn from_config(config: &SignalRunnerConfig, stale_age_ns: u64) -> Self {
        Self {
            offchain_default_ns: stale_age_ns,
            onchain_default_ns: ONCHAIN_SNAPSHOT_INTERVAL_NS.saturating_add(stale_age_ns),
            limits_ns: config
                .max_feed_silence_seconds
                .iter()
                .map(|(instrument, seconds)| (instrument.clone(), (seconds * 1e9) as u64))
                .collect(),
            feeds: BTreeMap::new(),
        }
    }

    fn limit_ns(&self, instrument: &InstrumentId) -> u64 {
        self.limits_ns.get(instrument).copied().unwrap_or_else(|| {
            if SourceExchange::from_instrument(instrument).is_onchain() {
                self.onchain_default_ns
            } else {
                self.offchain_default_ns
            }
        })
    }

    fn last_envelope_was_new(&self, instrument: &InstrumentId) -> bool {
        self.feeds
            .get(instrument)
            .is_none_or(|feed| feed.last_envelope_was_new)
    }

    fn heard_envelope(
        &mut self,
        market_data: &MarketDataEngine,
        envelope: &ParsedEnvelope,
        now_ns: u64,
    ) {
        let instrument = &envelope.meta.instrument;
        let session = envelope.meta.publisher_session_id.as_deref();
        let packet_ts_ns = envelope
            .packet
            .as_ref()
            .filter(|_| !SourceExchange::from_instrument(instrument).is_onchain())
            .map(MarketDataPacket::timestamp);
        if let Some(feed) = self.feeds.get_mut(instrument) {
            if feed.session.as_deref() != session {
                feed.session = session.map(str::to_owned);
                feed.last_packet_ts_ns = None;
            }
            if let Some(ts) = packet_ts_ns {
                if feed.last_packet_ts_ns.is_some_and(|prev| ts <= prev) {
                    feed.last_envelope_was_new = false;
                    return;
                }
                feed.last_packet_ts_ns = Some(ts);
            }
            feed.last_envelope_was_new = true;
            feed.last_heard_ns = now_ns;
            feed.silent = false;
            return;
        }
        if !market_data.feeds.contains_key(instrument) {
            return;
        }
        let limit_ns = self.limit_ns(instrument);
        let initial_heard_ns = packet_ts_ns.map_or(now_ns, |ts| now_ns.min(ts));
        self.feeds.insert(
            instrument.clone(),
            HeardFeed {
                last_heard_ns: initial_heard_ns,
                session: session.map(str::to_owned),
                last_packet_ts_ns: packet_ts_ns,
                last_envelope_was_new: true,
                limit_ns,
                silent: false,
            },
        );
    }

    fn next_check_ns(&self) -> Option<u64> {
        self.feeds
            .values()
            .filter(|feed| !feed.silent)
            .map(|feed| {
                feed.last_heard_ns
                    .saturating_add(feed.limit_ns)
                    .saturating_add(1)
            })
            .min()
    }

    fn hold_silent(&mut self, market_data: &mut MarketDataEngine, now_ns: u64) -> Vec<String> {
        let mut logs = Vec::new();
        for (instrument, feed) in &mut self.feeds {
            let silence_ns = now_ns.saturating_sub(feed.last_heard_ns);
            if feed.silent || silence_ns <= feed.limit_ns {
                continue;
            }
            feed.silent = true;
            if market_data.set_feed_stale(instrument, true) {
                logs.push(format!(
                    "feed {instrument} stale: nothing arrived for {:.1}s (limit {:.1}s)",
                    silence_ns as f64 / 1e9,
                    feed.limit_ns as f64 / 1e9,
                ));
            }
        }
        logs
    }
}

fn update_feed_age(
    market_data: &mut MarketDataEngine,
    packet: &MarketDataPacket,
    envelope: Option<&EnvelopeMeta>,
    now_ns: u64,
    stale_age_ns: u64,
    fresh_age_ns: u64,
) -> Option<String> {
    let instrument = packet.instrument().clone();
    let block_ns = envelope
        .filter(|_| SourceExchange::from_instrument(&instrument).is_onchain())
        .and_then(|meta| meta.event_ts_ns);
    let age_ns = now_ns.saturating_sub(block_ns.unwrap_or(packet.timestamp()));
    let stale = if market_data.feed_is_stale(&instrument) {
        age_ns >= fresh_age_ns
    } else {
        age_ns > stale_age_ns
    };
    if !market_data.set_feed_stale(&instrument, stale) {
        return None;
    }
    Some(if stale {
        format!(
            "feed {instrument} stale: data arrived {:.1}s old (limit {:.1}s)",
            age_ns as f64 / 1e9,
            stale_age_ns as f64 / 1e9,
        )
    } else {
        format!(
            "feed {instrument} fresh again: data arrived {:.1}s old (under {:.1}s)",
            age_ns as f64 / 1e9,
            fresh_age_ns as f64 / 1e9,
        )
    })
}

fn is_unexpected_snapshot(packet: &MarketDataPacket, market_data: &MarketDataEngine) -> bool {
    let Some(first) = packet.updates().first() else {
        return false;
    };
    first.as_book_snapshot().is_some()
        && !first.is_recorder_book_snapshot()
        && SourceExchange::instrument_is_order_by_order(first.instrument())
        && market_data.feed_is_seeded_order_by_order(first.instrument())
}

fn without_seeded_recorder_snapshots(
    packet: MarketDataPacket,
    market_data: &MarketDataEngine,
    sequences: &mut FeedSequences,
) -> Option<MarketDataPacket> {
    let needs_a_look = |update: &MarketDataUpdate| {
        update.is_recorder_book_snapshot()
            || (update.as_book_snapshot().is_some()
                && SourceExchange::instrument_is_order_by_order(update.instrument()))
    };
    if !packet.updates().iter().any(needs_a_look) {
        return Some(packet);
    }
    let mut reseeded = Vec::new();
    let mut kept = Vec::with_capacity(packet.updates().len());
    for update in packet.into_updates() {
        if update.is_recorder_book_snapshot() {
            let instrument = update.instrument();
            if sequences.reseeding.contains(instrument) {
                reseeded.push(instrument.clone());
            } else if market_data.feed_is_valid(instrument) {
                continue;
            }
        } else if update.as_book_snapshot().is_some()
            && market_data.feed_is_seeded_order_by_order(update.instrument())
        {
            let instrument = update.instrument();
            let count = sequences
                .unexpected_snapshots
                .entry(instrument.clone())
                .or_default();
            *count += 1;
            if count.is_power_of_two() {
                sequences.errors.push(format!(
                    "feed {instrument} dropped unexpected venue book snapshot ({count} so far)"
                ));
            }
            continue;
        }
        kept.push(update);
    }
    for instrument in reseeded {
        sequences.reseeding.remove(&instrument);
    }
    (!kept.is_empty()).then(|| MarketDataPacket::new(kept))
}

/// Derive NATS subscription subjects from `instruments` and `onchain_blocks`,
/// or validate explicit `configured_subjects` so every feed matches exactly one
/// live stream channel and one subject pattern.
pub(super) fn resolve_subjects(
    instruments: &[InstrumentId],
    onchain_blocks: OnchainBlocks,
    configured_subjects: &[String],
) -> Result<Vec<String>, String> {
    if !configured_subjects.is_empty() {
        check_configured_subjects(instruments, configured_subjects)?;
        return Ok(configured_subjects.to_vec());
    }

    let mut subjects = Vec::with_capacity(instruments.len());
    for instrument in instruments {
        let channel = if SourceExchange::from_instrument(instrument).is_onchain() {
            onchain_blocks.channel()
        } else {
            DEFAULT_CHANNEL
        };
        subjects.push(market_data_subject_for_instrument(instrument, channel));
    }
    subjects.sort();
    subjects.dedup();
    if subjects.is_empty() {
        return Err(
            "signal runner requires at least one feed instrument or explicit NATS subject"
                .to_owned(),
        );
    }
    Ok(subjects)
}

fn check_configured_subjects(
    instruments: &[InstrumentId],
    configured_subjects: &[String],
) -> Result<(), String> {
    for instrument in instruments {
        let mut subjects = Vec::new();
        let mut patterns = Vec::new();
        for channel in live_channels(instrument) {
            let subject = market_data_subject_for_instrument(instrument, channel);
            let matching = configured_subjects
                .iter()
                .filter(|pattern| subject_matches(pattern, &subject))
                .map(String::as_str);
            let before = patterns.len();
            patterns.extend(matching);
            if patterns.len() > before {
                subjects.push(subject);
            }
        }
        match (subjects.len(), patterns.len()) {
            (1, 1) => {}
            (0, _) => {
                return Err(format!(
                    "subjects match no live stream subject of feed {instrument}"
                ));
            }
            (1, _) => {
                return Err(format!(
                    "subjects subscribe feed {instrument} to {} more than once ({}); \
                     NATS delivers each message once per subscription, so drop the overlap",
                    subjects[0],
                    patterns.join(", ")
                ));
            }
            _ => {
                return Err(format!(
                    "subjects match feed {instrument} on more than one channel ({}); \
                     a feed reads one, so name its channel",
                    subjects.join(", ")
                ));
            }
        }
    }
    Ok(())
}
