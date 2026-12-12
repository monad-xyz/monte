use monte_signals::{
    SignalEventPhaseProfile, SignalGraphProfile, TimedCounter,
    format_profile_duration as format_duration, format_profile_ns as format_ns,
    write_indented_profile_counter_line, write_profile_counter_line as write_counter_line,
};
use std::fmt::Write as _;
use std::time::Duration;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MarketDataEngineProfile {
    enabled: bool,
    pub packets: TimedCounter,
    pub packet_updates: u64,
    pub book_snapshots: TimedCounter,
    pub book_updates: TimedCounter,
    pub order_book_updates: TimedCounter,
    pub trade_updates: TimedCounter,
    pub scalar_updates: TimedCounter,
    pub after_packets: TimedCounter,
    pub feed_apply: TimedCounter,
    pub feed_mutate: TimedCounter,
    pub signal_graph_book: TimedCounter,
    pub signal_graph_trade: TimedCounter,
    pub signal_graph_scalar: TimedCounter,
    pub signal_graph_after_packet: TimedCounter,
}

impl MarketDataEngineProfile {
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub(crate) fn record_packet(&mut self, update_count: usize, elapsed: Duration) {
        self.packets.record(elapsed);
        self.packet_updates += update_count as u64;
    }

    pub fn summary(&self, signal_graph: &SignalGraphProfile) -> String {
        let mut output = String::new();
        writeln!(&mut output, "profile:").expect("write to string");
        write_counter_line(&mut output, "packets", &self.packets);
        writeln!(&mut output, "  packet_updates: {}", self.packet_updates)
            .expect("write to string");
        write_counter_line(&mut output, "book_snapshots", &self.book_snapshots);
        write_counter_line(&mut output, "book_updates", &self.book_updates);
        write_counter_line(&mut output, "order_book_updates", &self.order_book_updates);
        write_counter_line(&mut output, "trade_updates", &self.trade_updates);
        write_counter_line(&mut output, "scalar_updates", &self.scalar_updates);
        write_counter_line(&mut output, "after_packets", &self.after_packets);
        write_counter_line(&mut output, "feed_apply", &self.feed_apply);
        write_counter_line(&mut output, "feed_mutate", &self.feed_mutate);
        write_counter_line(&mut output, "signal_graph_book", &self.signal_graph_book);
        write_counter_line(&mut output, "signal_graph_trade", &self.signal_graph_trade);
        write_counter_line(
            &mut output,
            "signal_graph_scalar",
            &self.signal_graph_scalar,
        );
        write_counter_line(
            &mut output,
            "signal_graph_after_packet",
            &self.signal_graph_after_packet,
        );
        writeln!(&mut output, "signal_graph:").expect("write to string");
        write_counter_line(&mut output, "book_updates", &signal_graph.book_updates);
        write_counter_line(&mut output, "trade_updates", &signal_graph.trade_updates);
        write_counter_line(&mut output, "scalar_updates", &signal_graph.scalar_updates);
        write_counter_line(&mut output, "after_packets", &signal_graph.after_packets);
        write_counter_line(&mut output, "feed_callbacks", &signal_graph.feed_callbacks);
        write_counter_line(&mut output, "signal_updates", &signal_graph.signal_updates);
        write_counter_line(
            &mut output,
            "signal_valid_updates",
            &signal_graph.signal_valid_updates,
        );
        write_counter_line(
            &mut output,
            "context_refresh",
            &signal_graph.context_refresh,
        );
        writeln!(
            &mut output,
            "  context_refresh_skipped: {}",
            signal_graph.context_refresh_skipped
        )
        .expect("write to string");
        write_counter_line(
            &mut output,
            "after_packet_callbacks",
            &signal_graph.after_packet_callbacks,
        );
        write_counter_line(
            &mut output,
            "after_packet_signal_changes",
            &signal_graph.after_packet_signal_changes,
        );
        write_event_phase_profile(
            &mut output,
            "signal_graph_book_phases",
            &signal_graph.book_event,
        );
        write_event_phase_profile(
            &mut output,
            "signal_graph_trade_phases",
            &signal_graph.trade_event,
        );
        write_event_phase_profile(
            &mut output,
            "signal_graph_scalar_phases",
            &signal_graph.scalar_event,
        );

        let mut signal_rows = signal_graph
            .signals
            .iter()
            .filter_map(|(id, profile)| {
                let count = profile.feed_callbacks.count
                    + profile.signal_updates.count
                    + profile.signal_valid_updates.count
                    + profile.after_packet_callbacks.count
                    + profile.after_packet_signal_changes.count;
                let total = profile.feed_callbacks.total
                    + profile.signal_updates.total
                    + profile.signal_valid_updates.total
                    + profile.after_packet_callbacks.total
                    + profile.after_packet_signal_changes.total;
                (count > 0).then_some((id, profile, count, total))
            })
            .collect::<Vec<_>>();
        signal_rows.sort_by(|left, right| {
            right
                .3
                .cmp(&left.3)
                .then_with(|| left.0.as_str().cmp(right.0.as_str()))
        });

        if !signal_rows.is_empty() {
            writeln!(&mut output, "signals:").expect("write to string");
            for (id, profile, count, total) in signal_rows {
                writeln!(
                    &mut output,
                    "  {id}: count={count} total={} avg={}",
                    format_duration(total),
                    format_average(total, count),
                )
                .expect("write to string");
                write_indented_profile_counter_line(
                    &mut output,
                    4,
                    "feed_callbacks",
                    &profile.feed_callbacks,
                );
                write_indented_profile_counter_line(
                    &mut output,
                    4,
                    "signal_updates",
                    &profile.signal_updates,
                );
                write_indented_profile_counter_line(
                    &mut output,
                    4,
                    "signal_valid_updates",
                    &profile.signal_valid_updates,
                );
                write_indented_profile_counter_line(
                    &mut output,
                    4,
                    "after_packet_callbacks",
                    &profile.after_packet_callbacks,
                );
                write_indented_profile_counter_line(
                    &mut output,
                    4,
                    "after_packet_signal_changes",
                    &profile.after_packet_signal_changes,
                );
            }
        }
        output
    }
}

fn write_event_phase_profile(output: &mut String, label: &str, profile: &SignalEventPhaseProfile) {
    writeln!(output, "{label}:").expect("write to string");
    write_counter_line(output, "subscriber_clone", &profile.subscriber_clone);
    write_counter_line(
        output,
        "subscriber_set_build",
        &profile.subscriber_set_build,
    );
    write_counter_line(output, "order_clone", &profile.order_clone);
    write_counter_line(output, "subscriber_scan", &profile.subscriber_scan);
    write_counter_line(output, "context_build", &profile.context_build);
    write_counter_line(output, "feed_callback", &profile.feed_callback);
    write_counter_line(
        output,
        "feed_context_refresh",
        &profile.feed_context_refresh,
    );
    write_counter_line(output, "feed_record_update", &profile.feed_record_update);
    write_counter_line(output, "dependency_total", &profile.dependency_total);
    write_counter_line(
        output,
        "dependency_order_clone",
        &profile.dependency_order_clone,
    );
    write_counter_line(output, "dependency_clone", &profile.dependency_clone);
    write_counter_line(
        output,
        "dependency_dirty_check",
        &profile.dependency_dirty_check,
    );
    write_counter_line(
        output,
        "dependency_value_context_build",
        &profile.dependency_value_context_build,
    );
    write_counter_line(
        output,
        "dependency_value_callback",
        &profile.dependency_value_callback,
    );
    write_counter_line(
        output,
        "dependency_value_context_refresh",
        &profile.dependency_value_context_refresh,
    );
    write_counter_line(
        output,
        "dependency_value_record_update",
        &profile.dependency_value_record_update,
    );
    write_counter_line(
        output,
        "dependency_valid_context_build",
        &profile.dependency_valid_context_build,
    );
    write_counter_line(
        output,
        "dependency_valid_callback",
        &profile.dependency_valid_callback,
    );
    write_counter_line(
        output,
        "dependency_valid_context_refresh",
        &profile.dependency_valid_context_refresh,
    );
    write_counter_line(
        output,
        "dependency_valid_record_update",
        &profile.dependency_valid_record_update,
    );
}

fn format_average(total: Duration, count: u64) -> String {
    if count == 0 {
        "n/a".to_owned()
    } else {
        format_ns(total.as_nanos() / u128::from(count))
    }
}
