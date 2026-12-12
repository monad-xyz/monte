//! Live feed validity tracking for `monte_signal_runner`: staleness from late
//! data, silence timeouts, publisher-sequence gap holds, and recorder snapshot
//! filtering. Mirrors Monte's `docs/architecture/feed-validity.md` semantics.

use monte_config::{
    DEFAULT_STALE_FEED_AGE_SECONDS, OnchainBlocks, SignalRunnerConfig, SignalRunnerFeedOverride,
};
use monte_core::InstrumentId;
use monte_engine::{MarketDataEngine, MarketDataPacket, MarketDataUpdate, SourceExchange};
use monte_market_data::live_consume::{
    DEFAULT_CHANNEL, EnvelopeMeta, ParsedEnvelope, live_channels,
    market_data_subject_for_instrument, subject_matches,
};
use std::cmp::Ordering;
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

const CHANNEL_PROBE_A: &str = "monte_channel_probe_a";
const CHANNEL_PROBE_B: &str = "monte_channel_probe_b";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ResolvedSubjects {
    pub(super) subscribe: Vec<String>,
    pub(super) expected_by_instrument: BTreeMap<InstrumentId, String>,
}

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
    default_stale_age_ns: u64,
    per_feed_stale_age_ns: BTreeMap<InstrumentId, u64>,
    gap_hold_ns: u64,
    sequences: FeedSequences,
    silence: FeedSilence,
    out_of_order_drops: BTreeMap<InstrumentId, u64>,
}

impl FeedHealth {
    pub(super) fn from_config(config: &SignalRunnerConfig) -> Self {
        let default_stale_age_ns = config
            .stale_feed_age_seconds
            .map(|seconds| (seconds * 1e9) as u64)
            .unwrap_or(DEFAULT_STALE_FEED_AGE_NS)
            .max(1);
        let per_feed_stale_age_ns: BTreeMap<InstrumentId, u64> = config
            .feed_overrides
            .iter()
            .filter_map(|(instrument, override_cfg)| {
                override_cfg
                    .stale_age_seconds
                    .map(|seconds| (instrument.clone(), ((seconds * 1e9) as u64).max(1)))
            })
            .collect();
        let silence =
            FeedSilence::from_config(config, default_stale_age_ns, &per_feed_stale_age_ns);
        Self {
            default_stale_age_ns,
            per_feed_stale_age_ns,
            gap_hold_ns: DEFAULT_FEED_GAP_HOLD_NS,
            sequences: FeedSequences::default(),
            silence,
            out_of_order_drops: BTreeMap::new(),
        }
    }

    fn stale_and_fresh_limits_ns(&self, instrument: &InstrumentId) -> (u64, u64) {
        let stale_ns = self
            .per_feed_stale_age_ns
            .get(instrument)
            .copied()
            .unwrap_or(self.default_stale_age_ns);
        let fresh_ns = FRESH_FEED_AGE_NS.min(stale_ns / 2).max(1);
        (stale_ns, fresh_ns)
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

    /// Apply feed-age staleness/recovery checks, reject strictly older
    /// out-of-order off-chain packets within the same publisher session, and
    /// drop redundant recorder snapshots for already-seeded feeds.
    pub(super) fn prepare_packet(
        &mut self,
        market_data: &mut MarketDataEngine,
        packet: MarketDataPacket,
        envelope: Option<&EnvelopeMeta>,
        now_ns: u64,
    ) -> PreparedPacket {
        let mut logs = Vec::new();
        let instrument = packet.instrument().clone();
        let packet_order = self.silence.last_packet_order(&instrument);
        if packet_order == PacketTimeOrder::StrictlyOlder && !is_solely_recorder_snapshot(&packet) {
            let count = self
                .out_of_order_drops
                .entry(instrument.clone())
                .or_default();
            *count += 1;
            if count.is_power_of_two() {
                let prev_ts = self.silence.last_packet_ts_ns(&instrument).unwrap_or(0);
                logs.push(format!(
                    "feed {instrument} dropped out-of-order packet (ts {} < last {}; {count} so far)",
                    packet.timestamp(),
                    prev_ts,
                ));
            }
            return PreparedPacket {
                packet: None,
                age_validity_changed: false,
                logs,
            };
        }

        let skip_age =
            packet_order != PacketTimeOrder::New || is_unexpected_snapshot(&packet, market_data);
        let (stale_age_ns, fresh_age_ns) = self.stale_and_fresh_limits_ns(&instrument);
        let age_validity_changed = if skip_age {
            false
        } else if let Some(message) = update_feed_age(
            market_data,
            &packet,
            envelope,
            now_ns,
            stale_age_ns,
            fresh_age_ns,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PacketTimeOrder {
    New,
    RepeatedTimestamp,
    StrictlyOlder,
}

#[derive(Debug)]
struct FeedSilence {
    default_stale_age_ns: u64,
    per_feed_stale_age_ns: BTreeMap<InstrumentId, u64>,
    limits_ns: BTreeMap<InstrumentId, u64>,
    feeds: BTreeMap<InstrumentId, HeardFeed>,
}

#[derive(Debug)]
struct HeardFeed {
    last_heard_ns: u64,
    session: Option<String>,
    last_packet_ts_ns: Option<u64>,
    last_packet_order: PacketTimeOrder,
    limit_ns: u64,
    silent: bool,
}

impl FeedSilence {
    fn from_config(
        config: &SignalRunnerConfig,
        default_stale_age_ns: u64,
        per_feed_stale_age_ns: &BTreeMap<InstrumentId, u64>,
    ) -> Self {
        Self {
            default_stale_age_ns,
            per_feed_stale_age_ns: per_feed_stale_age_ns.clone(),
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
            let stale_ns = self
                .per_feed_stale_age_ns
                .get(instrument)
                .copied()
                .unwrap_or(self.default_stale_age_ns);
            if SourceExchange::from_instrument(instrument).is_onchain() {
                ONCHAIN_SNAPSHOT_INTERVAL_NS.saturating_add(stale_ns)
            } else {
                stale_ns
            }
        })
    }

    fn last_packet_order(&self, instrument: &InstrumentId) -> PacketTimeOrder {
        self.feeds
            .get(instrument)
            .map_or(PacketTimeOrder::New, |feed| feed.last_packet_order)
    }

    fn last_packet_ts_ns(&self, instrument: &InstrumentId) -> Option<u64> {
        self.feeds
            .get(instrument)
            .and_then(|feed| feed.last_packet_ts_ns)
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
                if let Some(prev) = feed.last_packet_ts_ns {
                    match ts.cmp(&prev) {
                        Ordering::Less => {
                            feed.last_packet_order = PacketTimeOrder::StrictlyOlder;
                            return;
                        }
                        Ordering::Equal => {
                            feed.last_packet_order = PacketTimeOrder::RepeatedTimestamp;
                            return;
                        }
                        Ordering::Greater => {}
                    }
                }
                feed.last_packet_ts_ns = Some(ts);
            }
            feed.last_packet_order = PacketTimeOrder::New;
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
                last_packet_order: PacketTimeOrder::New,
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

fn is_solely_recorder_snapshot(packet: &MarketDataPacket) -> bool {
    !packet.updates().is_empty()
        && packet
            .updates()
            .iter()
            .all(MarketDataUpdate::is_recorder_book_snapshot)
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
                && (SourceExchange::instrument_is_order_by_order(update.instrument())
                    || (!sequences.reseeding.is_empty()
                        && sequences.reseeding.contains(update.instrument()))))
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
        } else if let Some(snapshot) = update.as_book_snapshot() {
            let instrument = update.instrument();
            if market_data.feed_is_seeded_order_by_order(instrument) {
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
            if !SourceExchange::instrument_is_order_by_order(instrument)
                && (!snapshot.bids.is_empty() || !snapshot.asks.is_empty())
                && sequences.reseeding.contains(instrument)
            {
                reseeded.push(instrument.clone());
            }
        }
        kept.push(update);
    }
    for instrument in reseeded {
        sequences.reseeding.remove(&instrument);
    }
    (!kept.is_empty()).then(|| MarketDataPacket::new(kept))
}

/// Derive NATS subscription subjects from `instruments`, `feed_overrides`, and
/// `onchain_blocks`, or validate explicit `configured_subjects` so every feed
/// matches exactly one concrete live stream subject and one pattern.
pub(super) fn resolve_subjects(
    instruments: &[InstrumentId],
    onchain_blocks: OnchainBlocks,
    feed_overrides: &BTreeMap<InstrumentId, SignalRunnerFeedOverride>,
    configured_subjects: &[String],
) -> Result<ResolvedSubjects, String> {
    if !configured_subjects.is_empty() {
        let expected_by_instrument =
            check_configured_subjects(instruments, feed_overrides, configured_subjects)?;
        return Ok(ResolvedSubjects {
            subscribe: configured_subjects.to_vec(),
            expected_by_instrument,
        });
    }

    let mut subscribe = Vec::with_capacity(instruments.len());
    let mut expected_by_instrument = BTreeMap::new();
    for instrument in instruments {
        let subject = if let Some(override_cfg) = feed_overrides.get(instrument) {
            if let Some(subject) = &override_cfg.subject {
                subject.clone()
            } else if let Some(channel) = &override_cfg.channel {
                market_data_subject_for_instrument(instrument, channel)
            } else {
                default_subject_for_instrument(instrument, onchain_blocks)
            }
        } else {
            default_subject_for_instrument(instrument, onchain_blocks)
        };
        expected_by_instrument.insert(instrument.clone(), subject.clone());
        subscribe.push(subject);
    }
    subscribe.sort();
    subscribe.dedup();
    if subscribe.is_empty() {
        return Err(
            "signal runner requires at least one feed instrument or explicit NATS subject"
                .to_owned(),
        );
    }
    Ok(ResolvedSubjects {
        subscribe,
        expected_by_instrument,
    })
}

fn default_subject_for_instrument(
    instrument: &InstrumentId,
    onchain_blocks: OnchainBlocks,
) -> String {
    let channel = if SourceExchange::from_instrument(instrument).is_onchain() {
        onchain_blocks.channel()
    } else {
        DEFAULT_CHANNEL
    };
    market_data_subject_for_instrument(instrument, channel)
}

fn check_configured_subjects(
    instruments: &[InstrumentId],
    feed_overrides: &BTreeMap<InstrumentId, SignalRunnerFeedOverride>,
    configured_subjects: &[String],
) -> Result<BTreeMap<InstrumentId, String>, String> {
    let mut expected_by_instrument = BTreeMap::new();
    for instrument in instruments {
        let default_subject = market_data_subject_for_instrument(instrument, DEFAULT_CHANNEL);
        let md_prefix = default_subject
            .strip_suffix(&format!(".{DEFAULT_CHANNEL}"))
            .expect("default market data subject ends with .default");
        let probe_a = format!("{md_prefix}.{CHANNEL_PROBE_A}");
        let probe_b = format!("{md_prefix}.{CHANNEL_PROBE_B}");

        if let Some(wildcard) = configured_subjects.iter().find(|pattern| {
            subject_matches(pattern, &probe_a) && subject_matches(pattern, &probe_b)
        }) {
            return Err(format!(
                "subjects match feed {instrument} on more than one channel \
                 (wildcard pattern {wildcard}); a feed reads one, so name its channel"
            ));
        }

        if let Some(override_subject) = feed_overrides
            .get(instrument)
            .and_then(|ov| ov.subject.as_deref())
            && let Some(wildcard) = configured_subjects.iter().find(|pattern| {
                subject_matches(pattern, override_subject)
                    && matches!(pattern.rsplit('.').next(), Some("*" | ">"))
            })
        {
            return Err(format!(
                "subjects match feed {instrument} on more than one channel \
                 (wildcard pattern {wildcard}); a feed reads one, so name its channel"
            ));
        }

        let mut candidates = BTreeSet::new();
        for channel in live_channels(instrument) {
            candidates.insert(market_data_subject_for_instrument(instrument, channel));
        }
        if let Some(override_cfg) = feed_overrides.get(instrument) {
            if let Some(channel) = &override_cfg.channel {
                candidates.insert(market_data_subject_for_instrument(instrument, channel));
            }
            if let Some(subject) = &override_cfg.subject {
                candidates.insert(subject.clone());
            }
        }
        for pattern in configured_subjects {
            let mut parts = pattern.split('.');
            if let (Some(_), Some(_), Some(_), Some(channel_tok), None) = (
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
            ) && !channel_tok.is_empty()
                && channel_tok != "*"
                && channel_tok != ">"
            {
                candidates.insert(format!("{md_prefix}.{channel_tok}"));
            }
        }

        let mut matched_subjects = Vec::new();
        let mut matched_patterns = Vec::new();
        for subject in &candidates {
            let before = matched_patterns.len();
            for pattern in configured_subjects {
                if subject_matches(pattern, subject) {
                    matched_patterns.push(pattern.as_str());
                }
            }
            if matched_patterns.len() > before {
                matched_subjects.push(subject.clone());
            }
        }

        match (matched_subjects.len(), matched_patterns.len()) {
            (1, 1) => {
                expected_by_instrument.insert(instrument.clone(), matched_subjects.pop().unwrap());
            }
            (0, _) => {
                return Err(format!(
                    "subjects match no live stream subject of feed {instrument}"
                ));
            }
            (1, _) => {
                return Err(format!(
                    "subjects subscribe feed {instrument} to {} more than once ({}); \
                     NATS delivers each message once per subscription, so drop the overlap",
                    matched_subjects[0],
                    matched_patterns.join(", ")
                ));
            }
            _ => {
                return Err(format!(
                    "subjects match feed {instrument} on more than one channel ({}); \
                     a feed reads one, so name its channel",
                    matched_subjects.join(", ")
                ));
            }
        }
    }
    Ok(expected_by_instrument)
}
