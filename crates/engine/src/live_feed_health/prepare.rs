//! Packet-preparation, snapshot-filtering, and deferred-preview recovery
//! pipelines for [`super::LiveFeedHealth`].

use super::{
    FeedAgeChange, FeedEnvelopeRef, FeedSequences, FeedSilence, OutOfOrderDrop,
    PacketOrderDecision, UnexpectedSnapshotDrop, update_feed_age,
};
use crate::{MarketDataEngine, MarketDataPacket, MarketDataUpdate, SourceExchange};

/// Whether `packet` opens with a venue book snapshot that
/// [`without_seeded_recorder_snapshots`] will drop as not from its recorder: a
/// venue snapshot of a seeded order-by-order feed.
pub fn is_unexpected_snapshot(packet: &MarketDataPacket, market_data: &MarketDataEngine) -> bool {
    let Some(first) = packet.updates().first() else {
        return false;
    };
    first.as_book_snapshot().is_some()
        && !first.is_recorder_book_snapshot()
        && SourceExchange::instrument_is_order_by_order(first.instrument())
        && market_data.feed_is_seeded_order_by_order(first.instrument())
}

/// Drop recorders' book snapshots for already-valid seeded feeds and drop
/// unexpected venue book snapshots on seeded order-by-order feeds.
///
/// Feeds in `sequences.reseeding` accept the new session's first recorder book
/// snapshot, or—for non-order-by-order (level) venues—the first non-empty
/// venue `BookSnapshot` / BBO, clearing `reseeding` so later periodic recorder
/// snapshots do not overwrite live state.
pub fn without_seeded_recorder_snapshots(
    packet: MarketDataPacket,
    market_data: &MarketDataEngine,
    sequences: &mut FeedSequences,
) -> (Option<MarketDataPacket>, Vec<UnexpectedSnapshotDrop>) {
    let needs_a_look = |update: &MarketDataUpdate| {
        update.is_recorder_book_snapshot()
            || (update.as_book_snapshot().is_some()
                && (SourceExchange::instrument_is_order_by_order(update.instrument())
                    || (!sequences.reseeding.is_empty()
                        && sequences.reseeding.contains(update.instrument()))))
    };
    if !packet.updates().iter().any(needs_a_look) {
        return (Some(packet), Vec::new());
    }
    let mut reseeded = Vec::new();
    let mut unexpected_drops = Vec::new();
    let packet = packet.retain_updates(|update| {
        if update.is_recorder_book_snapshot() {
            let instrument = update.instrument();
            if sequences.reseeding.contains(instrument) {
                reseeded.push(instrument.clone());
            } else if market_data.feed_is_valid(instrument) {
                return false;
            }
        } else if let Some(snapshot) = update.as_book_snapshot() {
            let instrument = update.instrument();
            if market_data.feed_is_seeded_order_by_order(instrument) {
                let count = sequences
                    .unexpected_snapshots
                    .entry(instrument.clone())
                    .or_default();
                *count += 1;
                let count = *count;
                if count.is_power_of_two() {
                    unexpected_drops.push(UnexpectedSnapshotDrop {
                        instrument: instrument.clone(),
                        count,
                    });
                }
                return false;
            }
            if !SourceExchange::instrument_is_order_by_order(instrument)
                && (!snapshot.bids.is_empty() || !snapshot.asks.is_empty())
                && sequences.reseeding.contains(instrument)
            {
                reseeded.push(instrument.clone());
            }
        }
        true
    });
    for instrument in reseeded {
        sequences.reseeding.remove(&instrument);
    }
    (packet, unexpected_drops)
}

/// Proof that a deferred preview passed out-of-order and age checks and awaits
/// full decoding and final commit via [`complete_deferred_packet`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeferredPacketToken {
    strictly_older: bool,
}

/// Result of pre-checking a deferred preview packet (such as a 1-level Binance
/// `recorder_image_preview`) before paying for a full payload decode.
#[derive(Debug)]
pub enum PrepareDeferredOutcome {
    /// Preview was dropped as strictly older out-of-order data; do not decode.
    DroppedOutOfOrder(Option<OutOfOrderDrop>),
    /// Preview would be filtered out completely (for example a periodic
    /// recorder image on an already-seeded valid feed); do not decode.
    Skip {
        age_change: Option<FeedAgeChange>,
        unexpected_snapshots: Vec<UnexpectedSnapshotDrop>,
    },
    /// Preview survived pre-filtering and requires full decoding; no reseeding,
    /// restart-gap, or post-gap book-repair state has been committed yet. Pass
    /// `(token, decoded_packet)` to [`complete_deferred_packet`] once decoded,
    /// or drop `token` on decode failure to preserve all recovery holds.
    DecodeNeeded {
        token: DeferredPacketToken,
        age_change: Option<FeedAgeChange>,
    },
}

/// Result of applying the shared live packet-preparation pipeline.
#[derive(Debug)]
pub enum PreparePacketOutcome {
    /// Packet dropped before age check and book mutation because its timestamp
    /// was strictly older than the highest timestamp already seen on this
    /// off-chain feed in the current publisher session.
    DroppedOutOfOrder(Option<OutOfOrderDrop>),
    /// Packet evaluated for staleness/recovery and filtered for seeded
    /// recorder / unexpected venue snapshots.
    Processed {
        packet: Option<MarketDataPacket>,
        age_change: Option<FeedAgeChange>,
        unexpected_snapshots: Vec<UnexpectedSnapshotDrop>,
    },
}

fn prepare_before_filter(
    market_data: &mut MarketDataEngine,
    packet: &MarketDataPacket,
    envelope: Option<FeedEnvelopeRef<'_>>,
    stale_override: Option<bool>,
    now_ns: u64,
    silence: &mut FeedSilence,
) -> Result<Option<FeedAgeChange>, Option<OutOfOrderDrop>> {
    let feed_is_seeded = market_data
        .feeds
        .get(packet.instrument())
        .is_some_and(monte_feed::Feed::is_valid);
    if let PacketOrderDecision::DropOutOfOrder(report) =
        silence.check_packet_order(packet, feed_is_seeded)
    {
        return Err(report);
    }
    let age_change = if let Some(forced_stale) = stale_override {
        let instrument = packet.instrument().clone();
        let changed = market_data.set_feed_stale(&instrument, forced_stale);
        if !forced_stale {
            silence.rearm_if_silent(&instrument, now_ns);
        }
        if changed {
            let (stale_limit_ns, fresh_limit_ns) =
                silence.age_policy.stale_and_fresh_limits_ns(&instrument);
            let age_ns = now_ns.saturating_sub(packet.timestamp());
            Some(if forced_stale {
                FeedAgeChange::Stale {
                    instrument,
                    age_ns,
                    stale_limit_ns,
                }
            } else {
                FeedAgeChange::Fresh {
                    instrument,
                    age_ns,
                    fresh_limit_ns,
                }
            })
        } else {
            None
        }
    } else {
        let skip_age = !silence.last_envelope_was_new(packet.instrument())
            || is_unexpected_snapshot(packet, market_data);
        (!skip_age)
            .then(|| update_feed_age(market_data, packet, envelope, now_ns, &silence.age_policy))
            .flatten()
    };
    Ok(age_change)
}

fn commit_filtered_packet(
    market_data: &mut MarketDataEngine,
    packet: MarketDataPacket,
    envelope: Option<FeedEnvelopeRef<'_>>,
    strictly_older: bool,
    sequences: &mut FeedSequences,
) -> (Option<MarketDataPacket>, Vec<UnexpectedSnapshotDrop>) {
    // A trade can be the first packet of a restarted Futures publisher.
    // Keep the prior book unavailable even for publishers without a marker.
    let instrument = packet.instrument();
    let restarting = (!sequences.reseeding.is_empty()
        && sequences.reseeding.contains(instrument)
        && SourceExchange::from_instrument(instrument) == SourceExchange::KrakenFutures)
        .then(|| instrument.clone());
    let (packet, unexpected_snapshots) =
        without_seeded_recorder_snapshots(packet, market_data, sequences);
    if let Some(instrument) = restarting
        && sequences
            .feeds
            .get(&instrument)
            .is_none_or(|feed| feed.hold_until_ns.is_none())
    {
        market_data.set_feed_gapped(&instrument, sequences.reseeding.contains(&instrument));
    }
    // Older deltas still apply, but cannot establish post-gap book freshness.
    if !strictly_older && let (Some(kept), Some(meta)) = (&packet, envelope) {
        sequences.note_packet(kept, meta);
    }
    (packet, unexpected_snapshots)
}

/// Apply the shared live packet-preparation pipeline in order:
/// 1. Reject strictly older out-of-order off-chain non-recorder packets.
/// 2. Check arriving-data age/recovery unless skipped (repeated off-chain
///    timestamp or unexpected venue snapshot on a seeded order-by-order feed).
/// 3. Filter seeded recorder snapshots and unexpected venue snapshots.
/// 4. Check whether the remaining updates satisfy a gap hold.
pub fn prepare_packet(
    market_data: &mut MarketDataEngine,
    packet: MarketDataPacket,
    envelope: Option<FeedEnvelopeRef<'_>>,
    now_ns: u64,
    sequences: &mut FeedSequences,
    silence: &mut FeedSilence,
) -> PreparePacketOutcome {
    prepare_packet_with_stale_override(
        market_data,
        packet,
        envelope,
        None,
        now_ns,
        sequences,
        silence,
    )
}

/// Variant of [`prepare_packet`] supporting an explicit staleness override
/// (for deterministic direct replay). Clearing a stale mark with
/// `stale_override = Some(false)` atomically re-arms `FeedSilence` if the feed
/// was previously held silent so future silence checks continue firing.
#[allow(clippy::too_many_arguments)]
pub fn prepare_packet_with_stale_override(
    market_data: &mut MarketDataEngine,
    packet: MarketDataPacket,
    envelope: Option<FeedEnvelopeRef<'_>>,
    stale_override: Option<bool>,
    now_ns: u64,
    sequences: &mut FeedSequences,
    silence: &mut FeedSilence,
) -> PreparePacketOutcome {
    let age_change = match prepare_before_filter(
        market_data,
        &packet,
        envelope,
        stale_override,
        now_ns,
        silence,
    ) {
        Ok(change) => change,
        Err(report) => return PreparePacketOutcome::DroppedOutOfOrder(report),
    };
    let strictly_older = silence.last_envelope_was_strictly_older(packet.instrument());
    let (packet, unexpected_snapshots) =
        commit_filtered_packet(market_data, packet, envelope, strictly_older, sequences);
    PreparePacketOutcome::Processed {
        packet,
        age_change,
        unexpected_snapshots,
    }
}

/// Phase 1 of deferred snapshot decoding: runs out-of-order and age checks on
/// `preview` and determines whether any update would survive snapshot filtering
/// **without** clearing `sequences.reseeding`, restart gap holds, or post-gap
/// book-repair requirements.
///
/// When [`PrepareDeferredOutcome::DecodeNeeded`] is returned, decode the full
/// payload and commit it via [`complete_deferred_packet`]. If full decoding
/// fails, drop the token and all recovery holds remain intact.
#[allow(clippy::too_many_arguments)]
pub fn prepare_deferred_preview(
    market_data: &mut MarketDataEngine,
    preview: &MarketDataPacket,
    envelope: Option<FeedEnvelopeRef<'_>>,
    stale_override: Option<bool>,
    now_ns: u64,
    sequences: &mut FeedSequences,
    silence: &mut FeedSilence,
) -> PrepareDeferredOutcome {
    let age_change = match prepare_before_filter(
        market_data,
        preview,
        envelope,
        stale_override,
        now_ns,
        silence,
    ) {
        Ok(change) => change,
        Err(report) => return PrepareDeferredOutcome::DroppedOutOfOrder(report),
    };
    let would_keep_any = preview.updates().iter().any(|update| {
        if update.is_recorder_book_snapshot() {
            let instrument = update.instrument();
            sequences.reseeding.contains(instrument) || !market_data.feed_is_valid(instrument)
        } else if update.as_book_snapshot().is_some() {
            !market_data.feed_is_seeded_order_by_order(update.instrument())
        } else {
            true
        }
    });
    if !would_keep_any {
        let mut unexpected_snapshots = Vec::new();
        for update in preview.updates() {
            if !update.is_recorder_book_snapshot()
                && update.as_book_snapshot().is_some()
                && market_data.feed_is_seeded_order_by_order(update.instrument())
            {
                let instrument = update.instrument();
                let count = sequences
                    .unexpected_snapshots
                    .entry(instrument.clone())
                    .or_default();
                *count += 1;
                let count = *count;
                if count.is_power_of_two() {
                    unexpected_snapshots.push(UnexpectedSnapshotDrop {
                        instrument: instrument.clone(),
                        count,
                    });
                }
            }
        }
        return PrepareDeferredOutcome::Skip {
            age_change,
            unexpected_snapshots,
        };
    }
    let token = DeferredPacketToken {
        strictly_older: silence.last_envelope_was_strictly_older(preview.instrument()),
    };
    PrepareDeferredOutcome::DecodeNeeded { token, age_change }
}

/// Phase 2 of deferred snapshot decoding: commits snapshot filtering,
/// publisher-restart reseeding/gap release, and strictly-older-guarded
/// post-gap book-repair accounting on the fully decoded packet.
pub fn complete_deferred_packet(
    market_data: &mut MarketDataEngine,
    packet: MarketDataPacket,
    envelope: Option<FeedEnvelopeRef<'_>>,
    token: DeferredPacketToken,
    sequences: &mut FeedSequences,
) -> (Option<MarketDataPacket>, Vec<UnexpectedSnapshotDrop>) {
    commit_filtered_packet(
        market_data,
        packet,
        envelope,
        token.strictly_older,
        sequences,
    )
}

