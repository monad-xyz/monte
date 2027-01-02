//! `ImpliedApy` signal, and `PriceFromApy`, its inverse.
//!
//! `ImpliedApy` parameters:
//! - `input`: signal id emitting a zero-coupon Principal Token (`PT`) price in
//!   `accountingAsset` (or a Yield Token `YT` price when `is_yt_price` is `true`).
//! - `expiry_s`: positive integer UNIX expiry timestamp in seconds.
//! - `is_yt_price`: optional bool (default `false`); when `true`, maps
//!   `pt_price = 1.0 - input` before computing implied APY.
//!
//! Behavior:
//! - Evaluates the exact Pendle V2 `MarketMathCore` implied-APY conversion using
//!   deterministic `libm` functions:
//!   `T = (expiry_ns - now_ns) / (365 * 86_400 * 1e9)`,
//!   `ln_implied_rate = -libm::log(pt_price) / T`,
//!   `implied_apy = libm::expm1(ln_implied_rate)`.
//! - Recomputes whenever `now_ns` advances, whenever `input` updates or changes
//!   validity, and during after-packet cleanup when `input` changes (e.g. an
//!   impulse input resetting to `0.0`).
//! - Becomes invalid when `now_ns == 0`, `now_ns >= expiry_ns`, `input` is
//!   invalid or non-finite, `pt_price` is outside `(0.0, 1.0)`, or the
//!   annualized APY overflows `f64`.
//!
//! `PriceFromApy` takes the same parameters and updates at the same times, but
//! its `input` is an annual APY as a fraction and its value is the PT price,
//! `(1 + input)^-T`, or the YT price, 1 minus that, when `is_yt_price` is
//! `true`. It is invalid when the price is outside `(0.0, 1.0)`, so at an APY
//! of zero or less.

use monte_config::SignalConfig;
use monte_core::SignalId;

use super::time_to_expiry::{NS_PER_YEAR, required_expiry_ns_param};
use crate::{
    BuildError, Dependency, MutableSignalState, Signal, SignalContext, SignalUpdate, SignalValue,
    optional_bool_param, required_id, required_signal_id_param,
};

#[derive(Clone, Copy, Debug)]
enum Conversion {
    PriceToApy,
    ApyToPrice,
}

#[derive(Clone, Debug)]
struct ImpliedApySignal {
    id: SignalId,
    conversion: Conversion,
    input: Dependency,
    dependencies: Vec<SignalId>,
    expiry_ns: u64,
    is_yt_price: bool,
    value: SignalValue,
    is_valid: bool,
}

impl Signal for ImpliedApySignal {
    fn id(&self) -> &SignalId {
        &self.id
    }

    fn dependencies(&self) -> &[SignalId] {
        &self.dependencies
    }

    fn resolve_dependencies(&mut self, ctx: &SignalContext) {
        self.input.resolve(ctx);
    }

    fn now_subscribed(&self) -> bool {
        true
    }

    fn on_now_changed(&mut self, ctx: &SignalContext) -> SignalUpdate {
        self.recompute(ctx)
    }

    fn on_signal_update(&mut self, ctx: &SignalContext) -> SignalUpdate {
        self.recompute(ctx)
    }

    fn on_signal_valid_update(&mut self, ctx: &SignalContext) -> SignalUpdate {
        self.recompute(ctx)
    }

    fn on_after_packet_signal_changed(&mut self, ctx: &SignalContext) -> SignalUpdate {
        self.recompute(ctx)
    }

    fn value(&self) -> SignalValue {
        self.value.clone()
    }

    fn is_valid(&self) -> bool {
        self.is_valid
    }
}

impl ImpliedApySignal {
    fn recompute(&mut self, ctx: &SignalContext) -> SignalUpdate {
        let now_ns = ctx.now_ns();
        if now_ns == 0 || now_ns >= self.expiry_ns {
            return self.set_number_and_validity(None);
        }
        let Some(input) = ctx.valid_finite_number(&self.input) else {
            return self.set_number_and_validity(None);
        };
        let t_years = ((self.expiry_ns - now_ns) as f64) / NS_PER_YEAR;
        let next = match self.conversion {
            Conversion::PriceToApy => self.apy(input, t_years),
            Conversion::ApyToPrice => self.price(input, t_years),
        };
        self.set_number_and_validity(next)
    }

    fn apy(&self, raw_price: f64, t_years: f64) -> Option<f64> {
        let pt_price = if self.is_yt_price {
            1.0 - raw_price
        } else {
            raw_price
        };
        if !(pt_price > 0.0 && pt_price < 1.0) {
            return None;
        }
        let ln_implied_rate = -libm::log(pt_price) / t_years;
        Some(libm::expm1(ln_implied_rate)).filter(|v| v.is_finite())
    }

    fn price(&self, apy: f64, t_years: f64) -> Option<f64> {
        let ln_pt_price = -libm::log1p(apy) * t_years;
        // `expm1` keeps the digits of a YT price near zero, which `1 - exp`
        // would lose.
        let price = if self.is_yt_price {
            -libm::expm1(ln_pt_price)
        } else {
            libm::exp(ln_pt_price)
        };
        // False for the NaN of an APY below -1.
        (price > 0.0 && price < 1.0).then_some(price)
    }
}

impl MutableSignalState for ImpliedApySignal {
    fn value_mut(&mut self) -> &mut SignalValue {
        &mut self.value
    }

    fn valid_mut(&mut self) -> &mut bool {
        &mut self.is_valid
    }
}

pub(crate) fn build_implied_apy_signal(
    config: &SignalConfig,
) -> Result<Box<dyn Signal>, BuildError> {
    build(config, Conversion::PriceToApy)
}

pub(crate) fn build_price_from_apy_signal(
    config: &SignalConfig,
) -> Result<Box<dyn Signal>, BuildError> {
    build(config, Conversion::ApyToPrice)
}

fn build(config: &SignalConfig, conversion: Conversion) -> Result<Box<dyn Signal>, BuildError> {
    let input = required_signal_id_param(config, "input")?;
    let expiry_ns = required_expiry_ns_param(config)?;
    let is_yt_price = optional_bool_param(config, "is_yt_price", false)?;
    Ok(Box::new(ImpliedApySignal {
        id: required_id(config)?,
        conversion,
        dependencies: vec![input.clone()],
        input: Dependency::new(input),
        expiry_ns,
        is_yt_price,
        value: SignalValue::default(),
        is_valid: false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SignalGraph, SignalRegistry,
        signals::time_to_expiry::NS_PER_SECOND,
        test_support::{
            apply_book, apply_book_from_levels, assert_notification, assert_signal_number_close,
            signal_config,
        },
    };
    use monte_core::Side;
    use monte_feed::{Feed, FeedTradeUpdate, TradeUpdate};
    use serde_json::Value;

    const SUSDE_EXPIRY_S: u64 = 1_801_094_400; // 2027-01-28T00:00:00Z
    const MONAD_SNAPSHOT_TS_S: u64 = 1_797_346_873; // block 131_042_226

    #[test]
    fn matches_monad_susde_implied_apy_and_pt_yt_duality() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "Midpoint:pt",
                    "Midpoint",
                    vec![("instrument", Value::String("PENDLE.143.PT".to_owned()))],
                ),
                signal_config(
                    "Midpoint:yt",
                    "Midpoint",
                    vec![("instrument", Value::String("PENDLE.143.YT".to_owned()))],
                ),
                signal_config(
                    "ImpliedApy:pt",
                    "ImpliedApy",
                    vec![
                        ("input", Value::String("Midpoint:pt".to_owned())),
                        ("expiry_s", Value::from(SUSDE_EXPIRY_S)),
                    ],
                ),
                signal_config(
                    "ImpliedApy:yt",
                    "ImpliedApy",
                    vec![
                        ("input", Value::String("Midpoint:yt".to_owned())),
                        ("expiry_s", Value::from(SUSDE_EXPIRY_S)),
                        ("is_yt_price", Value::Bool(true)),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        assert!(!graph.is_valid(&SignalId::from("ImpliedApy:pt")));
        assert!(!graph.is_valid(&SignalId::from("ImpliedApy:yt")));

        // On-chain Monad sUSDe at block 131_042_226: lastLnImpliedRate = 0.048007314779127117
        // => exact PT spot price = exp(-ln_rate * T) and impliedApy = exp(ln_rate) - 1 = 4.917838%.
        let ln_rate = 0.048_007_314_779_127_12_f64;
        let t_years = ((SUSDE_EXPIRY_S - MONAD_SNAPSHOT_TS_S) as f64) / 31_536_000.0;
        let pt_mid = libm::exp(-ln_rate * t_years);
        let yt_mid = 1.0 - pt_mid;
        let expected_apy = libm::expm1(ln_rate);

        graph.set_now_ns(MONAD_SNAPSHOT_TS_S * NS_PER_SECOND);
        apply_book(
            &mut graph,
            "PENDLE.143.PT",
            pt_mid - 0.0001,
            pt_mid + 0.0001,
        );
        apply_book(
            &mut graph,
            "PENDLE.143.YT",
            yt_mid - 0.0001,
            yt_mid + 0.0001,
        );

        assert_signal_number_close(&graph, "ImpliedApy:pt", expected_apy);
        assert_signal_number_close(&graph, "ImpliedApy:yt", expected_apy);

        // Losing one side invalidates the midpoint without changing its value.
        let changes =
            apply_book_from_levels(&mut graph, "PENDLE.143.YT", vec![(yt_mid, 1.0)], vec![]);
        assert_notification(&changes, "Midpoint:yt", false, true);
        assert_notification(&changes, "ImpliedApy:yt", false, true);
        assert!(!graph.is_valid(&SignalId::from("ImpliedApy:yt")));
        apply_book(
            &mut graph,
            "PENDLE.143.YT",
            yt_mid - 0.0001,
            yt_mid + 0.0001,
        );
        assert!(graph.is_valid(&SignalId::from("ImpliedApy:yt")));

        // Moving past expiry invalidates both immediately.
        graph.set_now_ns(SUSDE_EXPIRY_S * NS_PER_SECOND);
        assert!(!graph.is_valid(&SignalId::from("ImpliedApy:pt")));
        assert!(!graph.is_valid(&SignalId::from("ImpliedApy:yt")));
    }

    fn constant_rate_graph(apy: f64) -> SignalGraph {
        let price = |id: &str, is_yt: bool| {
            signal_config(
                id,
                "PriceFromApy",
                vec![
                    ("input", Value::from("Constant:apy")),
                    ("expiry_s", Value::from(SUSDE_EXPIRY_S)),
                    ("is_yt_price", Value::Bool(is_yt)),
                ],
            )
        };
        SignalGraph::from_configs(
            &[
                signal_config(
                    "Constant:apy",
                    "Constant",
                    vec![("value", Value::from(apy))],
                ),
                price("PriceFromApy:pt", false),
                price("PriceFromApy:yt", true),
                signal_config(
                    "ImpliedApy:back",
                    "ImpliedApy",
                    vec![
                        ("input", Value::from("PriceFromApy:pt")),
                        ("expiry_s", Value::from(SUSDE_EXPIRY_S)),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap()
    }

    /// Half a year before maturity, 21% a year discounts PT by sqrt(1.21).
    #[test]
    fn price_from_apy_discounts_to_maturity_and_inverts_implied_apy() {
        let mut graph = constant_rate_graph(0.21);
        let pt = SignalId::from("PriceFromApy:pt");
        assert!(!graph.is_valid(&pt), "no clock yet");

        graph.set_now_ns((SUSDE_EXPIRY_S - 365 * 86_400 / 2) * NS_PER_SECOND);
        assert_signal_number_close(&graph, "PriceFromApy:pt", 1.0 / 1.1);
        assert_signal_number_close(&graph, "PriceFromApy:yt", 1.0 - 1.0 / 1.1);
        assert_signal_number_close(&graph, "ImpliedApy:back", 0.21);

        // The rate is unchanged, but the price moves toward 1 with the clock.
        graph.set_now_ns((SUSDE_EXPIRY_S - 365 * 86_400 / 4) * NS_PER_SECOND);
        assert_signal_number_close(&graph, "PriceFromApy:pt", 1.0 / 1.1_f64.sqrt());

        graph.set_now_ns(SUSDE_EXPIRY_S * NS_PER_SECOND);
        assert!(!graph.is_valid(&pt), "matured");
        assert!(!graph.is_valid(&SignalId::from("PriceFromApy:yt")));
    }

    #[test]
    fn price_from_apy_is_invalid_without_a_positive_rate() {
        for apy in [0.0, -0.01, -1.0, -2.0] {
            let mut graph = constant_rate_graph(apy);
            graph.set_now_ns(MONAD_SNAPSHOT_TS_S * NS_PER_SECOND);
            for id in ["PriceFromApy:pt", "PriceFromApy:yt"] {
                assert!(!graph.is_valid(&SignalId::from(id)), "{id} at {apy}");
            }
        }
    }

    #[test]
    fn rejects_yt_prices_outside_open_unit_interval() {
        for price in [-0.1, 0.0, 1.0, 1.1] {
            let mut graph = SignalGraph::from_configs(
                &[
                    signal_config(
                        "Constant:yt",
                        "Constant",
                        vec![("value", Value::from(price))],
                    ),
                    signal_config(
                        "ImpliedApy:yt",
                        "ImpliedApy",
                        vec![
                            ("input", Value::from("Constant:yt")),
                            ("expiry_s", Value::from(SUSDE_EXPIRY_S)),
                            ("is_yt_price", Value::Bool(true)),
                        ],
                    ),
                ],
                &SignalRegistry::with_builtins(),
            )
            .unwrap();
            graph.set_now_ns(MONAD_SNAPSHOT_TS_S * NS_PER_SECOND);
            assert!(graph.is_valid(&SignalId::from("Constant:yt")));
            assert!(
                !graph.is_valid(&SignalId::from("ImpliedApy:yt")),
                "price {price}"
            );
        }
    }

    #[test]
    fn rejects_invalid_parameters() {
        let input = ("input", Value::from("Midpoint:pt"));
        let expiry = ("expiry_s", Value::from(SUSDE_EXPIRY_S));
        for params in [
            vec![expiry.clone()],
            vec![input.clone()],
            vec![input.clone(), ("expiry_s", Value::from(0))],
            vec![input, expiry, ("is_yt_price", Value::from("yes"))],
        ] {
            let config = signal_config("ImpliedApy:test", "ImpliedApy", params);
            assert!(build_implied_apy_signal(&config).is_err());
            assert!(build_price_from_apy_signal(&config).is_err());
        }
    }

    #[test]
    fn invalidates_on_out_of_range_price_overflow_and_after_packet_impulse_reset() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "TradeAttrImpulse:px",
                    "TradeAttrImpulse",
                    vec![
                        ("instrument", Value::String("PENDLE.143.PT".to_owned())),
                        ("attr", Value::String("price".to_owned())),
                    ],
                ),
                signal_config(
                    "ImpliedApy:trd",
                    "ImpliedApy",
                    vec![
                        ("input", Value::String("TradeAttrImpulse:px".to_owned())),
                        ("expiry_s", Value::from(SUSDE_EXPIRY_S)),
                    ],
                ),
                signal_config(
                    "Midpoint:pt",
                    "Midpoint",
                    vec![("instrument", Value::String("PENDLE.143.PT".to_owned()))],
                ),
                signal_config(
                    "ImpliedApy:mid",
                    "ImpliedApy",
                    vec![
                        ("input", Value::String("Midpoint:pt".to_owned())),
                        ("expiry_s", Value::from(SUSDE_EXPIRY_S)),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        let ts = MONAD_SNAPSHOT_TS_S * NS_PER_SECOND;
        graph.set_now_ns(ts);

        // Trade impulse produces a valid ImpliedApy during the packet and invalidates on cleanup
        // when TradeAttrImpulse resets to 0.0.
        let mut feed = Feed::new("PENDLE.143.PT");
        graph.apply_feed_subscriptions(&mut feed);
        graph.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(ts, Side::Buy, 0.9943, 100.0),
        ));
        assert!(graph.is_valid(&SignalId::from("ImpliedApy:trd")));
        graph.on_after_packet();
        assert!(!graph.is_valid(&SignalId::from("ImpliedApy:trd")));

        // Price >= 1.0 (negative implied yield) must be invalid.
        apply_book(&mut graph, "PENDLE.143.PT", 1.0, 1.01);
        assert!(!graph.is_valid(&SignalId::from("ImpliedApy:mid")));

        // Valid price 1 second before expiry with huge discount overflows f64 exp -> invalid.
        graph.set_now_ns((SUSDE_EXPIRY_S - 1) * NS_PER_SECOND);
        apply_book(&mut graph, "PENDLE.143.PT", 0.4, 0.6);
        assert!(!graph.is_valid(&SignalId::from("ImpliedApy:mid")));
    }
}
