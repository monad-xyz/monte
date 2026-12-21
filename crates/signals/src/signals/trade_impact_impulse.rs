//! `TradeImpactImpulse` signal.
//!
//! Parameters:
//! - `instrument`: feed instrument to observe.
//! - `metric` (default `"signed_power_notional"`):
//!   - `"signed_power_notional"`: sums `sign(side) * (price * size)^power`
//!     across trades in the packet.
//!   - `"impact_bps"`: sums `((trade_price - pre_mid) / pre_mid * 10_000.0) *
//!     (price * size)^power` across trades in the packet, where `pre_mid` is the
//!     last non-synthetic book midpoint prior to the trade.
//! - `power` (default `0.5`): non-negative finite exponent applied to trade
//!   notional (`0.0` gives unweighted `impact_bps` or signed trade count).
//!
//! Behavior:
//! - Accumulates across multiple trades within a single packet and resets to
//!   `0.0` in `on_after_packet` (valid) so it composes cleanly with
//!   `Accumulator` + `TimeClock` + `EMA`.
//! - Tracks `pre_mid` from non-synthetic book updates so leading-trade venues
//!   (where `apply_trade_impact` fires a synthetic book update before
//!   `on_trade_update`) still measure sweep impact against the pre-trade book.

use monte_config::SignalConfig;
use monte_core::{InstrumentId, Side, SignalId};
use monte_feed::{Feed, FeedBookUpdate, FeedMultiLevelBookUpdate, FeedTradeUpdate};

use crate::{
    BuildError, MutableSignalState, Signal, SignalContext, SignalUpdate, SignalValue,
    optional_f64_param, required_id, required_string_param,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImpactMetric {
    SignedPowerNotional,
    ImpactBps,
}

impl ImpactMetric {
    fn parse(config: &SignalConfig) -> Result<Self, BuildError> {
        let Some(raw) = config.params.get("metric") else {
            return Ok(Self::SignedPowerNotional);
        };
        let Some(s) = raw.as_str() else {
            return Err(BuildError::InvalidField {
                signal: config.id.clone(),
                field: "metric".to_owned(),
                message: "must be a string".to_owned(),
            });
        };
        match s {
            "signed_power_notional" => Ok(Self::SignedPowerNotional),
            "impact_bps" => Ok(Self::ImpactBps),
            other => Err(BuildError::InvalidField {
                signal: config.id.clone(),
                field: "metric".to_owned(),
                message: format!("must be signed_power_notional or impact_bps, got {other}"),
            }),
        }
    }
}

#[derive(Clone, Debug)]
struct TradeImpactImpulseSignal {
    id: SignalId,
    book_update_subscriptions: Vec<InstrumentId>,
    trade_update_subscriptions: Vec<InstrumentId>,
    metric: ImpactMetric,
    power: f64,
    pre_mid: Option<f64>,
    packet_sum: f64,
    value: SignalValue,
    is_valid: bool,
    dependencies: Vec<SignalId>,
}

impl Signal for TradeImpactImpulseSignal {
    fn id(&self) -> &SignalId {
        &self.id
    }

    fn dependencies(&self) -> &[SignalId] {
        &self.dependencies
    }

    fn book_update_subscriptions(&self) -> &[InstrumentId] {
        &self.book_update_subscriptions
    }

    fn trade_update_subscriptions(&self) -> &[InstrumentId] {
        &self.trade_update_subscriptions
    }

    fn after_packet_subscribed(&self) -> bool {
        true
    }

    fn after_packet_only_when_updated(&self) -> bool {
        true
    }

    fn on_book_update(&mut self, _ctx: &SignalContext, event: &FeedBookUpdate) -> SignalUpdate {
        if !event.is_synthetic {
            self.pre_mid = feed_midpoint(event.feed);
        }
        SignalUpdate::none()
    }

    fn on_multi_level_book_update(
        &mut self,
        _ctx: &SignalContext,
        event: &FeedMultiLevelBookUpdate,
    ) -> SignalUpdate {
        self.pre_mid = feed_midpoint(event.feed);
        SignalUpdate::none()
    }

    fn on_trade_update(&mut self, _ctx: &SignalContext, event: &FeedTradeUpdate) -> SignalUpdate {
        let price = event.update.price;
        let size = event.update.size;
        let notional = price * size;
        if !price.is_finite() || !size.is_finite() || !notional.is_finite() || notional <= 0.0 {
            return SignalUpdate::none();
        }
        let weight = if self.power == 0.0 {
            1.0
        } else if (self.power - 0.5).abs() < f64::EPSILON {
            notional.sqrt()
        } else if (self.power - 1.0).abs() < f64::EPSILON {
            notional
        } else {
            libm::pow(notional, self.power)
        };
        if !weight.is_finite() {
            return SignalUpdate::none();
        }

        let contrib = match self.metric {
            ImpactMetric::SignedPowerNotional => side_sign(event.update.side) * weight,
            ImpactMetric::ImpactBps => {
                let Some(mid) = self.pre_mid else {
                    return SignalUpdate::none();
                };
                ((price - mid) / mid) * 10_000.0 * weight
            }
        };
        if !contrib.is_finite() {
            return SignalUpdate::none();
        }

        self.packet_sum += contrib;
        let was_valid = self.is_valid;
        self.value = SignalValue::Number(self.packet_sum);
        self.is_valid = true;
        SignalUpdate {
            value_dirty: true,
            validity_changed: !was_valid,
        }
    }

    fn on_after_packet(&mut self, _ctx: &SignalContext) -> SignalUpdate {
        self.packet_sum = 0.0;
        self.set_number_and_validity(Some(0.0))
    }

    fn value(&self) -> SignalValue {
        self.value.clone()
    }

    fn is_valid(&self) -> bool {
        self.is_valid
    }
}

impl MutableSignalState for TradeImpactImpulseSignal {
    fn value_mut(&mut self) -> &mut SignalValue {
        &mut self.value
    }

    fn valid_mut(&mut self) -> &mut bool {
        &mut self.is_valid
    }
}

fn side_sign(side: Side) -> f64 {
    match side {
        Side::Buy => 1.0,
        Side::Sell => -1.0,
    }
}

fn feed_midpoint(feed: &Feed) -> Option<f64> {
    let bid = feed.buy_book().best()?.price;
    let ask = feed.sell_book().best()?.price;
    if !bid.is_finite() || !ask.is_finite() || bid <= 0.0 || ask <= 0.0 || bid > ask {
        return None;
    }
    let mid = 0.5 * (bid + ask);
    (mid.is_finite() && mid > 0.0).then_some(mid)
}

pub(crate) fn build_trade_impact_impulse_signal(
    config: &SignalConfig,
) -> Result<Box<dyn Signal>, BuildError> {
    let instrument = InstrumentId::from(required_string_param(config, "instrument")?);
    let metric = ImpactMetric::parse(config)?;
    let power = optional_f64_param(config, "power")?.unwrap_or(0.5);
    if !power.is_finite() || power < 0.0 {
        return Err(BuildError::InvalidField {
            signal: config.id.clone(),
            field: "power".to_owned(),
            message: "must be non-negative and finite".to_owned(),
        });
    }
    let book_update_subscriptions = match metric {
        ImpactMetric::ImpactBps => vec![instrument.clone()],
        ImpactMetric::SignedPowerNotional => Vec::new(),
    };

    Ok(Box::new(TradeImpactImpulseSignal {
        id: required_id(config)?,
        book_update_subscriptions,
        trade_update_subscriptions: vec![instrument],
        metric,
        power,
        pre_mid: None,
        packet_sum: 0.0,
        value: SignalValue::Number(0.0),
        is_valid: true,
        dependencies: Vec::new(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{apply_book, assert_signal_number_close, signal_config},
    };
    use monte_feed::{BookUpdate, FeedBookLevel, TradeUpdate};
    use serde_json::Value;

    #[test]
    fn signed_power_notional_accumulates_and_resets_after_packet() {
        let mut runtime = SignalGraph::from_configs(
            &[signal_config(
                "TradeImpactImpulse:a",
                "TradeImpactImpulse",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())),
                    (
                        "metric",
                        Value::String("signed_power_notional".to_owned()),
                    ),
                    ("power", Value::from(0.5)),
                ],
            )],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        runtime.on_trade_update(&FeedTradeUpdate {
            feed: &feed,
            update: TradeUpdate {
                timestamp: 1,
                price: 100.0,
                size: 4.0, // notional 400 -> sqrt = 20
                side: Side::Buy,
            },
        });
        assert_signal_number_close(&runtime, "TradeImpactImpulse:a", 20.0);

        runtime.on_trade_update(&FeedTradeUpdate {
            feed: &feed,
            update: TradeUpdate {
                timestamp: 1,
                price: 100.0,
                size: 1.0, // notional 100 -> -sqrt = -10
                side: Side::Sell,
            },
        });
        assert_signal_number_close(&runtime, "TradeImpactImpulse:a", 10.0);

        runtime.on_after_packet();
        assert_signal_number_close(&runtime, "TradeImpactImpulse:a", 0.0);
    }

    #[test]
    fn impact_bps_uses_pre_trade_non_synthetic_mid() {
        let mut runtime = SignalGraph::from_configs(
            &[signal_config(
                "TradeImpactImpulse:imp",
                "TradeImpactImpulse",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())),
                    ("metric", Value::String("impact_bps".to_owned())),
                    ("power", Value::from(0.0)),
                ],
            )],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        // Set pre_mid = 100.0
        apply_book(&mut runtime, "EX.A", 99.9, 100.1);

        // Synthetic book update should NOT overwrite pre_mid.
        let mut moved = Feed::from_levels(
            "EX.A",
            vec![FeedBookLevel::aggregate(100.4, 1.0)],
            vec![FeedBookLevel::aggregate(100.6, 1.0)],
        );
        runtime.apply_feed_subscriptions(&mut moved);
        let mut syn_ev = FeedBookUpdate::new(&moved, BookUpdate::new(2, Side::Sell, 100.6, 1.0, 0.0));
        syn_ev.is_synthetic = true;
        runtime.on_book_update(&syn_ev);

        // Trade sweeps up to 100.05 -> +5.0 bps above pre_mid 100.0.
        runtime.on_trade_update(&FeedTradeUpdate {
            feed: &moved,
            update: TradeUpdate {
                timestamp: 2,
                price: 100.05,
                size: 2.0,
                side: Side::Buy,
            },
        });
        assert_signal_number_close(&runtime, "TradeImpactImpulse:imp", 5.0);

        runtime.on_after_packet();
        assert_signal_number_close(&runtime, "TradeImpactImpulse:imp", 0.0);
    }
}
