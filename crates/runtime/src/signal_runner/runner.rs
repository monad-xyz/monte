//! Execution-free live signal evaluation engine driving a [`MarketDataEngine`],
//! [`VenueEventLoop`], feed-validity tracking, and per-output throttling,
//! deadband, and validity-transition emission.

use super::feed_health::FeedHealth;
use super::sink::{SIGNAL_ENVELOPE_SCHEMA_VERSION, SignalEnvelope, SignalOutputValue, SignalSink};
use super::{SignalRunnerError, live_event_due, now_timestamp_ns};
use monte_config::{FeedSettings, SignalRunnerConfig};
use monte_core::{InstrumentId, SignalId, Timestamp};
use monte_engine::{
    ClockTick, EventLoopClockConfig, EventLoopHandler, FeedIndex, MarketDataEngine,
    MarketDataPacket, VenueEventLoop, max_book_depth_bps_from_settings,
};
use monte_market_data::live_consume::ParsedEnvelope;
use monte_signals::{SignalGraph, SignalNotification, SignalRegistry};
use std::collections::{BTreeMap, BTreeSet};

/// Execution-free live signal evaluation engine driving a [`MarketDataEngine`],
/// [`VenueEventLoop`], feed-validity tracking, and per-output throttling /
/// deadband / validity-transition emission.
pub struct SignalRunner {
    core: SignalRunnerCore,
    event_loop: VenueEventLoop,
    feed_health: FeedHealth,
    feed_instruments: Vec<InstrumentId>,
    feeds_seeded_logged: bool,
}

struct SignalRunnerCore {
    group: String,
    market_data: MarketDataEngine,
    outputs: Vec<OutputBinding>,
    dirty_scratch: Vec<bool>,
}

struct OutputBinding {
    name: String,
    signal_id: SignalId,
    signal_index: usize,
    required_feeds: Vec<FeedIndex>,
    min_publish_interval_ns: Option<u64>,
    min_delta: Option<f64>,
    last_published: Option<PublishedOutput>,
}

#[derive(Clone, Debug, PartialEq)]
struct PublishedOutput {
    valid: bool,
    value: Option<SignalOutputValue>,
    clock_ns: u64,
}

impl SignalRunner {
    /// Assemble a [`SignalRunner`] from a validated [`SignalRunnerConfig`] and
    /// [`SignalRegistry`].
    pub fn new(
        config: &SignalRunnerConfig,
        registry: &SignalRegistry,
    ) -> Result<Self, SignalRunnerError> {
        let validation = registry.validation_registry();
        config.validate_with_registry(&validation)?;

        let signal_graph = SignalGraph::from_configs(&config.signals, registry)?;
        let subscribed = signal_graph.subscribed_instruments();
        let feed_instruments = if config.feeds.is_empty() {
            subscribed
        } else {
            let configured = config.configured_feed_instruments();
            let configured_set: BTreeSet<&InstrumentId> = configured.iter().collect();
            for instrument in &subscribed {
                if !configured_set.contains(instrument) {
                    return Err(SignalRunnerError::Usage(format!(
                        "feeds is missing instrument {instrument} subscribed by signals"
                    )));
                }
            }
            configured
        };

        let mut market_data = MarketDataEngine::new(signal_graph, feed_instruments.clone());
        market_data.set_feed_policy_overrides(
            monte_engine::feed_policy_overrides_from_settings(&config.feed_settings),
        );
        market_data.set_max_book_depth_bps(resolve_book_depth_caps(
            &feed_instruments,
            config.max_book_depth_bps,
            &config.feed_settings,
        ));
        market_data.record_stale_order_removals();

        let clock_config = EventLoopClockConfig::from_signal_configs(&config.signals)?;
        let event_loop = VenueEventLoop::live(clock_config);

        let mut outputs = Vec::with_capacity(config.outputs.len());
        for output in &config.outputs {
            let signal_index = market_data.signal_index(&output.signal_id).ok_or_else(|| {
                SignalRunnerError::Usage(format!(
                    "output {} references unknown signal {}",
                    output.name, output.signal_id
                ))
            })?;
            let required_feeds = market_data
                .signal_graph
                .required_instruments_for(&output.signal_id)
                .into_iter()
                .filter_map(|instrument| market_data.feeds.index_of(&instrument))
                .collect();
            outputs.push(OutputBinding {
                name: output.name.clone(),
                signal_id: output.signal_id.clone(),
                signal_index,
                required_feeds,
                min_publish_interval_ns: output
                    .min_publish_interval_ms
                    .map(|ms| ms.saturating_mul(1_000_000)),
                min_delta: output.min_delta,
                last_published: None,
            });
        }

        let dirty_scratch = vec![false; outputs.len()];
        Ok(Self {
            core: SignalRunnerCore {
                group: config.group.clone(),
                market_data,
                outputs,
                dirty_scratch,
            },
            event_loop,
            feed_health: FeedHealth::from_config(config),
            feed_instruments,
            feeds_seeded_logged: false,
        })
    }

    pub fn group(&self) -> &str {
        &self.core.group
    }

    pub fn feed_instruments(&self) -> &[InstrumentId] {
        &self.feed_instruments
    }

    pub fn market_data(&self) -> &MarketDataEngine {
        &self.core.market_data
    }

    pub fn market_data_mut(&mut self) -> &mut MarketDataEngine {
        &mut self.core.market_data
    }

    #[cfg(test)]
    pub(super) fn set_gap_hold_ns(&mut self, gap_hold_ns: u64) {
        self.feed_health.set_gap_hold_ns(gap_hold_ns);
    }

    /// Instruments whose feed is currently invalid (unseeded, stale, gapped, or crossed).
    pub fn invalid_feeds(&self) -> Vec<InstrumentId> {
        self.feed_instruments
            .iter()
            .filter(|instrument| !self.core.market_data.feed_is_valid(instrument))
            .cloned()
            .collect()
    }

    /// Earliest timestamp (ns) when a scheduled `TimeClock`, gap-hold release,
    /// or feed-silence check next comes due.
    pub fn next_timed_event_ns(&self) -> Option<Timestamp> {
        earliest_ns([
            self.event_loop.next_live_clock_ns(),
            self.feed_health.next_hold_expiry_ns(),
            self.feed_health.next_silence_check_ns(),
        ])
    }

    /// Process one live NATS market-data envelope received at `received_ns`.
    /// Returns the number of signal envelopes emitted to `sink`.
    pub fn on_envelope(
        &mut self,
        envelope: ParsedEnvelope,
        received_ns: Timestamp,
        sink: &mut impl SignalSink,
    ) -> usize {
        let now = self.core.market_data.set_live_now_ns(received_ns);
        if !self
            .core
            .market_data
            .feeds
            .contains_key(&envelope.meta.instrument)
        {
            return 0;
        }

        let observation =
            self.feed_health
                .observe_envelope(&mut self.core.market_data, &envelope, now);
        for line in &observation.logs {
            eprintln!("signal_runner {line}");
        }

        let Some(packet) = envelope.packet else {
            if observation.validity_changed {
                let event_ts_ns = envelope
                    .meta
                    .event_ts_ns
                    .or(envelope.meta.received_ts_ns)
                    .unwrap_or(now);
                return self.core.evaluate_outputs(
                    &[],
                    event_ts_ns,
                    now,
                    now_timestamp_ns().max(now),
                    sink,
                );
            }
            return 0;
        };

        let packet_ts = packet.timestamp();
        let event_ts_ns = envelope.meta.event_ts_ns.unwrap_or(packet_ts);
        let prepared = self.feed_health.prepare_packet(
            &mut self.core.market_data,
            packet,
            Some(&envelope.meta),
            now,
        );
        for line in &prepared.logs {
            eprintln!("signal_runner {line}");
        }

        let mut emitted = 0;
        if let Some(packet) = prepared.packet {
            let was_crossed = self.core.market_data.feed_is_crossed(packet.instrument());
            let packet_instrument = packet.instrument().clone();
            let mut handler = RunnerLoopHandler {
                core: &mut self.core,
                sink,
                event_ts_ns,
                received_ns: now,
                emitted: 0,
            };
            let _ = self
                .event_loop
                .process_live_packet(packet, now, &mut handler);
            emitted = handler.emitted;
            for removal in self.core.market_data.take_stale_order_removals() {
                eprintln!("signal_runner {}", removal.message());
            }
            let now_crossed = self.core.market_data.feed_is_crossed(&packet_instrument);
            if now_crossed && !was_crossed {
                eprintln!("signal_runner feed {packet_instrument} crossed");
            } else if !now_crossed && was_crossed {
                eprintln!("signal_runner feed {packet_instrument} uncrossed");
            }
        } else if observation.validity_changed || prepared.age_validity_changed {
            emitted = self.core.evaluate_outputs(
                &[],
                event_ts_ns,
                now,
                now_timestamp_ns().max(now),
                sink,
            );
        }

        if !self.feeds_seeded_logged
            && !self.feed_instruments.is_empty()
            && self
                .feed_instruments
                .iter()
                .all(|inst| self.core.market_data.feed_is_valid(inst))
        {
            self.feeds_seeded_logged = true;
            eprintln!("signal_runner all feeds valid");
        }
        emitted
    }

    /// Run timed maintenance due by `now_ns`: expired gap-hold releases,
    /// feed-silence checks, and any due `TimeClock` callbacks.
    /// Returns the number of signal envelopes emitted to `sink`.
    pub fn on_timed_event(&mut self, now_ns: Timestamp, sink: &mut impl SignalSink) -> usize {
        let now = self.core.market_data.set_live_now_ns(now_ns);
        let mut emitted = 0;

        let released = self
            .feed_health
            .release_expired_holds(&mut self.core.market_data, now);
        if !released.is_empty() {
            for line in &released {
                eprintln!("signal_runner {line}");
            }
            emitted += self
                .core
                .evaluate_outputs(&[], now, now, now_timestamp_ns().max(now), sink);
        }

        let silent = self
            .feed_health
            .hold_silent_feeds(&mut self.core.market_data, now);
        if !silent.is_empty() {
            for line in &silent {
                eprintln!("signal_runner {line}");
            }
            emitted += self
                .core
                .evaluate_outputs(&[], now, now, now_timestamp_ns().max(now), sink);
        }

        if live_event_due(self.event_loop.next_live_clock_ns(), now) {
            let mut handler = RunnerLoopHandler {
                core: &mut self.core,
                sink,
                event_ts_ns: now,
                received_ns: now,
                emitted: 0,
            };
            let _ = self.event_loop.process_live_clock(now, &mut handler);
            emitted += handler.emitted;
        }
        emitted
    }
}

struct RunnerLoopHandler<'a, S: SignalSink> {
    core: &'a mut SignalRunnerCore,
    sink: &'a mut S,
    event_ts_ns: Timestamp,
    received_ns: Timestamp,
    emitted: usize,
}

impl<S: SignalSink> EventLoopHandler for RunnerLoopHandler<'_, S> {
    type Error = std::convert::Infallible;

    fn on_clock_tick(&mut self, tick: ClockTick) -> Result<(), Self::Error> {
        if !tick.has_time_clock() {
            return Ok(());
        }
        let mut notifications = self
            .core
            .market_data
            .on_time_clock(tick.timestamp_ns, &tick.time_clock_intervals_ns);
        notifications.extend(self.core.market_data.on_before_end_of_packet());
        self.emitted += self.core.evaluate_outputs(
            &notifications,
            tick.timestamp_ns,
            self.received_ns,
            now_timestamp_ns().max(self.received_ns),
            self.sink,
        );
        self.core.market_data.on_time_clock_cleanup();
        self.core.market_data.on_after_packet();
        Ok(())
    }

    fn on_market_data_packet(&mut self, packet: MarketDataPacket) -> Result<(), Self::Error> {
        let mut notifications = self.core.market_data.on_packet_signal_notifications(packet);
        notifications.extend(self.core.market_data.on_before_end_of_packet());
        self.emitted += self.core.evaluate_outputs(
            &notifications,
            self.event_ts_ns,
            self.received_ns,
            now_timestamp_ns().max(self.received_ns),
            self.sink,
        );
        self.core.market_data.on_after_packet();
        Ok(())
    }
}

impl SignalRunnerCore {
    fn evaluate_outputs(
        &mut self,
        notifications: &[SignalNotification],
        event_ts_ns: Timestamp,
        received_ts_ns: Timestamp,
        published_ts_ns: Timestamp,
        sink: &mut impl SignalSink,
    ) -> usize {
        self.dirty_scratch.fill(false);
        for notification in notifications {
            for (idx, output) in self.outputs.iter().enumerate() {
                if output.signal_id == notification.id {
                    self.dirty_scratch[idx] = true;
                }
            }
        }

        let mut emitted = 0;
        for (idx, output) in self.outputs.iter_mut().enumerate() {
            let Some(snapshot) = self
                .market_data
                .signal_snapshot_by_index(output.signal_index)
            else {
                continue;
            };
            let feeds_valid = output
                .required_feeds
                .iter()
                .all(|&feed_idx| self.market_data.feeds.is_valid_at(feed_idx));
            let converted_value = SignalOutputValue::from_signal_value(&snapshot.value);
            let effective_valid = snapshot.is_valid && feeds_valid && converted_value.is_some();
            let effective_value = effective_valid.then_some(converted_value).flatten();
            let signal_dirty = self.dirty_scratch[idx];

            let should_publish = match &output.last_published {
                None => effective_valid,
                Some(prev) => {
                    if prev.valid != effective_valid {
                        // Validity flips ALWAYS emit immediately, bypassing
                        // min_publish_interval_ms and min_delta.
                        true
                    } else if !effective_valid {
                        false
                    } else {
                        let changed = signal_dirty || prev.value != effective_value;
                        if !changed {
                            false
                        } else {
                            let passes_delta = match (
                                output.min_delta,
                                prev.value.as_ref().and_then(SignalOutputValue::as_f64),
                                effective_value.as_ref().and_then(SignalOutputValue::as_f64),
                            ) {
                                (Some(min_delta), Some(prev_num), Some(cur_num)) => {
                                    (cur_num - prev_num).abs() >= min_delta
                                }
                                _ => true,
                            };
                            let passes_interval = match output.min_publish_interval_ns {
                                Some(min_interval_ns) => {
                                    received_ts_ns.saturating_sub(prev.clock_ns) >= min_interval_ns
                                }
                                None => true,
                            };
                            passes_delta && passes_interval
                        }
                    }
                }
            };

            if !should_publish {
                continue;
            }

            let envelope = SignalEnvelope {
                schema_version: SIGNAL_ENVELOPE_SCHEMA_VERSION,
                group: self.group.clone(),
                name: output.name.clone(),
                signal_id: output.signal_id.clone(),
                value: effective_value.clone(),
                valid: effective_valid,
                event_ts_ns,
                received_ts_ns,
                published_ts_ns,
            };
            sink.emit(&envelope);
            output.last_published = Some(PublishedOutput {
                valid: effective_valid,
                value: effective_value,
                clock_ns: received_ts_ns,
            });
            emitted += 1;
        }
        emitted
    }
}

fn resolve_book_depth_caps(
    instruments: &[InstrumentId],
    default_max_book_depth_bps: Option<f64>,
    feed_settings: &BTreeMap<InstrumentId, FeedSettings>,
) -> BTreeMap<InstrumentId, Option<f64>> {
    let mut caps = max_book_depth_bps_from_settings(feed_settings);
    if let Some(default_bps) = default_max_book_depth_bps {
        let default_limit = (default_bps > 0.0).then_some(default_bps);
        for instrument in instruments {
            caps.entry(instrument.clone()).or_insert(default_limit);
        }
    }
    caps
}

fn earliest_ns(times: impl IntoIterator<Item = Option<u64>>) -> Option<u64> {
    times.into_iter().flatten().min()
}
