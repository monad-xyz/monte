//! A feed whose recorder has stopped publishing sends nothing, so nothing
//! arrives to be measured as old: without a check on the wall clock, the
//! strategy would keep quoting around a book that stopped moving when the
//! recorder died. This marks such a feed stale, through the same hold a late
//! packet puts on it, once it has gone longer than its limit without an
//! envelope.
//!
//! Any envelope for the instrument counts as hearing from its recorder, with
//! or without a packet: a recorder publishes every envelope it numbers, even
//! one that normalizes to no update. One exception: an off-chain recorder's
//! synthetic minute book image carries the receive time of the last venue book
//! update applied to that book, so an off-chain envelope whose packet
//! timestamp has not advanced past the last one seen in the current publisher
//! session does not reset silence (and is skipped by feed-age checks). What a
//! quiet but healthy feed still sends:
//!
//! - An off-chain venue's recorder publishes each stream message it receives,
//!   and the venue streams a strategy reads keep sending while the market
//!   trades. The limit is the same 30 s that marks arriving data stale.
//! - An on-chain recorder publishes only the blocks that touch the market, so
//!   a quiet market can send nothing for minutes, but it also publishes the
//!   whole book every minute of block time. The limit is that minute plus the
//!   same 30 s of slack.
//!
//! See docs/architecture/feed-validity.md.
use super::*;

/// Interval between an on-chain recorder's periodic full-book snapshots.
const ONCHAIN_MINUTE_SNAPSHOT_INTERVAL_NS: u64 = 60_000_000_000;

/// How long an off-chain venue's feed may go without an envelope.
const OFFCHAIN_FEED_SILENCE_LIMIT_NS: u64 = STALE_FEED_AGE_NS;

/// How long an on-chain feed may go without an envelope: the minute between
/// its recorder's book snapshots, plus `STALE_FEED_AGE_NS`.
const ONCHAIN_FEED_SILENCE_LIMIT_NS: u64 = ONCHAIN_MINUTE_SNAPSHOT_INTERVAL_NS + STALE_FEED_AGE_NS;

/// How an off-chain envelope's packet timestamp compared to the highest
/// timestamp seen so far in the current publisher session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PacketTimeOrder {
    New,
    RepeatedTimestamp,
    StrictlyOlder,
}

/// When each of the strategy's feeds was last heard from, by this process's
/// clock.
#[derive(Debug, Default)]
pub(super) struct FeedSilence {
    /// Per-run limits from `feed_overrides.<instrument>.max_feed_silence_seconds`
    /// or top-level `max_feed_silence_seconds` (falling back to
    /// `feed_overrides.<instrument>.stale_age_seconds` when unset), in
    /// nanoseconds.
    limits_ns: BTreeMap<InstrumentId, u64>,
    feeds: BTreeMap<InstrumentId, HeardFeed>,
    out_of_order_drops: BTreeMap<InstrumentId, u64>,
}

#[derive(Debug)]
struct HeardFeed {
    last_heard_ns: u64,
    /// Publisher session of the last envelope seen, so a recorder restart
    /// onto a host with an earlier clock resets `last_packet_ts_ns`.
    session: Option<String>,
    /// Highest `packet.timestamp()` seen on this feed in `session` (off-chain
    /// only), so a synthetic minute book image repeating the last venue book
    /// update's receive time does not reset `last_heard_ns` or clear `silent`.
    last_packet_ts_ns: Option<u64>,
    /// How the most recent envelope's timestamp compared to `last_packet_ts_ns`
    /// in the current session.
    last_packet_order: PacketTimeOrder,
    limit_ns: u64,
    /// Whether the feed has outlasted its limit since it was last heard from,
    /// so it is reported once rather than on every check.
    silent: bool,
}

impl FeedSilence {
    pub(super) fn from_config(config: &RuntimeConfig) -> Self {
        let mut limits_ns: BTreeMap<InstrumentId, u64> = config
            .feed_overrides
            .iter()
            .filter_map(|(instrument, override_cfg)| {
                if let Some(seconds) = override_cfg.max_feed_silence_seconds {
                    let limit_ns = ((seconds * 1e9).round() as u64).max(1);
                    return Some((instrument.clone(), limit_ns));
                }
                let seconds = override_cfg.stale_age_seconds?;
                let stale_ns = ((seconds * 1e9).round() as u64).max(1);
                let limit_ns = if SourceExchange::from_instrument(instrument).is_onchain() {
                    ONCHAIN_MINUTE_SNAPSHOT_INTERVAL_NS.saturating_add(stale_ns)
                } else {
                    stale_ns
                };
                Some((instrument.clone(), limit_ns))
            })
            .collect();
        for (instrument, seconds) in &config.max_feed_silence_seconds {
            let limit_ns = ((seconds * 1e9).round() as u64).max(1);
            limits_ns.insert(instrument.clone(), limit_ns);
        }
        Self {
            limits_ns,
            feeds: BTreeMap::new(),
            out_of_order_drops: BTreeMap::new(),
        }
    }

    /// The longest `instrument`'s feed may go without an envelope.
    pub(super) fn limit_ns(&self, instrument: &InstrumentId) -> u64 {
        self.limits_ns.get(instrument).copied().unwrap_or_else(|| {
            if SourceExchange::from_instrument(instrument).is_onchain() {
                ONCHAIN_FEED_SILENCE_LIMIT_NS
            } else {
                OFFCHAIN_FEED_SILENCE_LIMIT_NS
            }
        })
    }

    /// Whether the most recent envelope for `instrument` carried new data
    /// whose age should be checked by `update_feed_age`. Returns `true` before
    /// any envelope has been observed via [`Self::heard_envelope`].
    pub(super) fn last_envelope_was_new(&self, instrument: &InstrumentId) -> bool {
        self.feeds
            .get(instrument)
            .is_none_or(|feed| feed.last_packet_order == PacketTimeOrder::New)
    }

    /// Clear the per-session packet timestamp watermark for `instrument` (used
    /// when backlog recovery admits a validated resynchronization snapshot so
    /// it is never dropped as out-of-order relative to earlier discarded deltas).
    pub(super) fn reset_packet_watermark(&mut self, instrument: &InstrumentId) {
        if let Some(feed) = self.feeds.get_mut(instrument) {
            feed.last_packet_ts_ns = None;
            feed.last_packet_order = PacketTimeOrder::New;
        }
    }

    /// Drop strictly older off-chain non-empty full-book replacement snapshots
    /// (such as BBO quotes) on already-seeded feeds before they can overwrite
    /// the book with stale quotes. Never drops incremental deltas (which would
    /// desync the book), empty BookSnapshot unseed markers, or snapshots for
    /// an unseeded feed (so periodic minute book images can still seed the
    /// feed). Returns `Some(maybe_warning)` when `packet` must be dropped,
    /// with a power-of-two rate-limited warning.
    pub(super) fn should_drop_out_of_order(
        &mut self,
        packet: &MarketDataPacket,
        feed_is_seeded: bool,
    ) -> Option<Option<String>> {
        if !feed_is_seeded {
            return None;
        }
        let instrument = packet.instrument();
        let prev_ts_ns = {
            let feed = self.feeds.get(instrument)?;
            if feed.last_packet_order != PacketTimeOrder::StrictlyOlder {
                return None;
            }
            feed.last_packet_ts_ns.unwrap_or_default()
        };
        let is_non_empty_non_recorder_snapshot = !packet.updates().is_empty()
            && packet.updates().iter().all(|u| {
                u.as_book_snapshot()
                    .is_some_and(|s| !s.bids.is_empty() || !s.asks.is_empty())
                    && !u.is_recorder_book_snapshot()
            });
        if !is_non_empty_non_recorder_snapshot {
            return None;
        }
        let count = self
            .out_of_order_drops
            .entry(instrument.clone())
            .or_default();
        *count += 1;
        let count = *count;
        let message = count.is_power_of_two().then(|| {
            format!(
                "feed {instrument} dropped out-of-order off-chain packet \
                 (packet_ts_ns={} < last_packet_ts_ns={prev_ts_ns}, {count} dropped so far)",
                packet.timestamp(),
            )
        });
        Some(message)
    }

    /// An envelope for `instrument` arrived at `now_ns`. For an off-chain
    /// envelope carrying a packet, silence resets only when the packet's own
    /// timestamp advances past the last one seen in the current publisher
    /// session: a recorder's minute book image of a frozen book carries the
    /// receive time of the last venue book update, so it cannot reset silence
    /// or stretch the initial hold window.
    ///
    /// Watching a feed starts with its first envelope: until then it is
    /// unseeded, which holds the strategy already.
    pub(super) fn heard_envelope(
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
                if feed.last_packet_ts_ns.is_some_and(|prev| ts < prev) {
                    feed.last_packet_order = PacketTimeOrder::StrictlyOlder;
                    return;
                }
                if feed.last_packet_ts_ns.is_some_and(|prev| ts == prev) {
                    feed.last_packet_order = PacketTimeOrder::RepeatedTimestamp;
                    return;
                }
                feed.last_packet_ts_ns = Some(ts);
            }
            feed.last_packet_order = PacketTimeOrder::New;
            feed.last_heard_ns = now_ns;
            feed.silent = false;
            return;
        }
        // An instrument the strategy does not read has no feed to hold.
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

    /// When the next feed outlasts its limit, so the loop wakes to check.
    pub(super) fn next_check_ns(&self) -> Option<u64> {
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

    /// Mark stale every feed that has gone longer than its limit without an
    /// envelope by `now_ns`. Returns a hold for each one this newly made
    /// stale; a feed already stale from late data is left as it is. Nothing
    /// here releases a feed: like one marked stale by late data, it is fresh
    /// again once data arrives under its recovery threshold (`FRESH_FEED_AGE_NS`
    /// by default, or half its `stale_age_seconds` override when tighter).
    pub(super) fn hold_silent(
        &mut self,
        market_data: &mut MarketDataEngine,
        now_ns: u64,
    ) -> Vec<FeedHold> {
        let mut holds = Vec::new();
        for (instrument, feed) in &mut self.feeds {
            let silence_ns = now_ns.saturating_sub(feed.last_heard_ns);
            if feed.silent || silence_ns <= feed.limit_ns {
                continue;
            }
            feed.silent = true;
            if !market_data.set_feed_stale(instrument, true) {
                continue;
            }
            holds.push(FeedHold {
                message: format!(
                    "feed {instrument} stale: nothing arrived for {:.1}s (limit {}s); cancelling open orders and holding until it is fresh",
                    silence_ns as f64 / 1e9,
                    feed.limit_ns as f64 / 1e9,
                ),
                holds: true,
                trigger: ActionTriggerType::StaleFeed,
            });
        }
        holds
    }
}
