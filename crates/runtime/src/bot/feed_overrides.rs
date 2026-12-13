//! Live-bot wiring for `RuntimeConfig.feed_overrides`: NATS subject derivation
//! and per-feed arriving-data staleness thresholds.

use super::*;

/// Per-feed arriving-data staleness limits from
/// `RuntimeConfig.feed_overrides.<instrument>.stale_age_seconds`, in
/// nanoseconds. Instruments absent here use [`STALE_FEED_AGE_NS`].
#[derive(Debug, Default)]
pub(super) struct FeedStaleAges {
    limits_ns: BTreeMap<InstrumentId, u64>,
}

impl FeedStaleAges {
    pub(super) fn from_config(config: &RuntimeConfig) -> Self {
        Self {
            limits_ns: config
                .feed_overrides
                .iter()
                .filter_map(|(instrument, override_cfg)| {
                    let seconds = override_cfg.stale_age_seconds?;
                    let limit_ns = ((seconds * 1e9).round() as u64).max(1);
                    Some((instrument.clone(), limit_ns))
                })
                .collect(),
        }
    }

    pub(super) fn stale_limit_ns(&self, instrument: &InstrumentId) -> u64 {
        self.limits_ns
            .get(instrument)
            .copied()
            .unwrap_or(STALE_FEED_AGE_NS)
    }

    /// Recovery threshold for a stale feed: [`FRESH_FEED_AGE_NS`], capped at
    /// the feed's own stale limit so a feed configured below 2 s does not flap
    /// between stale and fresh.
    pub(super) fn fresh_limit_ns(&self, instrument: &InstrumentId) -> u64 {
        FRESH_FEED_AGE_NS.min(self.stale_limit_ns(instrument))
    }
}

/// Default NATS subject for `instrument`, honoring `feed_overrides.subject`,
/// then `feed_overrides.channel`, then `onchain_blocks` / `default`.
pub(super) fn default_subject_for_feed(config: &RuntimeConfig, instrument: &InstrumentId) -> String {
    if let Some(override_cfg) = config.feed_overrides.get(instrument) {
        if let Some(subject) = &override_cfg.subject {
            return subject.clone();
        }
        if let Some(channel) = &override_cfg.channel {
            return market_data_subject_for_instrument(instrument, channel);
        }
    }
    // Only an on-chain venue's recorder publishes proposed blocks.
    let channel = match SourceExchange::from_instrument(instrument).is_onchain() {
        true => config.onchain_blocks.channel(),
        false => DEFAULT_CHANNEL,
    };
    market_data_subject_for_instrument(instrument, channel)
}

/// Every NATS subject a configured `--subject` pattern may legitimately match
/// for `instrument`: its standard live channels plus any `feed_overrides`
/// channel or explicit subject.
pub(super) fn candidate_subjects_for_feed(
    config: &RuntimeConfig,
    instrument: &InstrumentId,
) -> Vec<String> {
    let mut subjects: Vec<String> = live_channels(instrument)
        .iter()
        .map(|channel| market_data_subject_for_instrument(instrument, channel))
        .collect();
    if let Some(override_cfg) = config.feed_overrides.get(instrument) {
        let extra = override_cfg.subject.clone().or_else(|| {
            override_cfg
                .channel
                .as_deref()
                .map(|channel| market_data_subject_for_instrument(instrument, channel))
        });
        if let Some(extra) = extra
            && !subjects.contains(&extra)
        {
            subjects.push(extra);
        }
    }
    subjects
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::live::{LiveRuntime, LiveVenue};
    use crate::bot::tests::runtime_config_json;
    use monte_core::Side;
    use monte_engine::BookSnapshot;
    use monte_feed::{BookUpdate, FeedBookLevel, TradeUpdate};

    struct DummyLiveVenue;

    impl ExecutionVenue for DummyLiveVenue {
        fn submit(&mut self, _request: SubmitOrderRequest) -> Result<(), ExecutionError> {
            Ok(())
        }
        fn cancel(&mut self, _request: CancelOrderRequest) -> Result<(), ExecutionError> {
            Ok(())
        }
        fn poll(&mut self) -> Vec<OrderEvent> {
            Vec::new()
        }
    }

    impl LiveVenue for DummyLiveVenue {
        fn venue_label(&self) -> String {
            "dummy".to_owned()
        }
        fn gas_spent_mon(&self) -> f64 {
            0.0
        }
        fn on_market_data_packet(
            _runner: &mut crate::bot::live::LiveRunner<Self>,
            _packet: &MarketDataPacket,
        ) -> Result<Vec<StrategyEngineOrderEventCycle>, CliError> {
            Ok(Vec::new())
        }
    }

    fn runtime_with_feed_overrides(overrides: Value) -> RuntimeConfig {
        let mut config: Value = serde_json::from_str(runtime_config_json()).unwrap();
        config["feed_overrides"] = overrides;
        RuntimeConfig::from_json(&config.to_string()).unwrap()
    }

    fn dummy_sink() -> (PathBuf, RuntimePostTradeSink) {
        let dir = std::env::temp_dir().join(format!(
            "monte-feed-overrides-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let output = RunOutput::new(&dir, "test");
        let sink = open_post_trade_sink(
            &RuntimeConfig::from_json(runtime_config_json()).unwrap(),
            &output,
        )
        .unwrap();
        (dir, sink)
    }

    #[test]
    fn derives_subjects_with_channel_and_subject_overrides() {
        let mut config: Value = serde_json::from_str(runtime_config_json()).unwrap();
        config["onchain_blocks"] = serde_json::json!("proposed");
        config["feed_overrides"] = serde_json::json!({
            "BINANCE.XAUTUSDTP": { "channel": "bbo" },
            "OKX.XAUUSDTP": { "subject": "custom.okx.xau.bbo" }
        });
        let config = RuntimeConfig::from_json(&config.to_string()).unwrap();

        assert_eq!(
            shadow_subjects(&config, &[]).unwrap(),
            vec![
                "custom.okx.xau.bbo".to_owned(),
                "md.binance.xautusdtp.bbo".to_owned(),
                "md.kuru2.xaut0usdc.proposed".to_owned(),
            ]
        );

        // Explicit `--subject` accepts the overridden channel and subject.
        let explicit = vec![
            "md.binance.xautusdtp.bbo".to_owned(),
            "custom.okx.xau.bbo".to_owned(),
            "md.kuru2.xaut0usdc.proposed".to_owned(),
        ];
        assert_eq!(shadow_subjects(&config, &explicit).unwrap(), explicit);

        // Wildcard matching both `default` and `bbo` on Binance is rejected.
        let wildcard_binance = vec![
            "md.binance.*.*".to_owned(),
            "custom.okx.xau.bbo".to_owned(),
            "md.kuru2.xaut0usdc.proposed".to_owned(),
        ];
        let err = shadow_subjects(&config, &wildcard_binance)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(
                "feed BINANCE.XAUTUSDTP on more than one channel \
                 (md.binance.xautusdtp.default, md.binance.xautusdtp.bbo)"
            ),
            "{err}"
        );

        // Wildcard matching both `default` and a custom overridden channel on OKX is rejected.
        let custom_okx = runtime_with_feed_overrides(serde_json::json!({
            "OKX.XAUUSDTP": { "channel": "fast_bbo" }
        }));
        let wildcard_okx = vec![
            "md.binance.*.default".to_owned(),
            "md.okx.>".to_owned(),
            "md.kuru2.xaut0usdc.default".to_owned(),
        ];
        let err = shadow_subjects(&custom_okx, &wildcard_okx)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(
                "feed OKX.XAUUSDTP on more than one channel \
                 (md.okx.xauusdtp.default, md.okx.xauusdtp.fast_bbo)"
            ),
            "{err}"
        );
    }

    #[test]
    fn channel_override_supersedes_onchain_blocks() {
        let mut config: Value = serde_json::from_str(runtime_config_json()).unwrap();
        config["onchain_blocks"] = serde_json::json!("proposed");
        config["feed_overrides"] = serde_json::json!({
            "KURU2.XAUT0USDC": { "channel": "default" }
        });
        let config = RuntimeConfig::from_json(&config.to_string()).unwrap();

        assert_eq!(
            shadow_subjects(&config, &[]).unwrap(),
            vec![
                "md.binance.xautusdtp.default".to_owned(),
                "md.kuru2.xaut0usdc.default".to_owned(),
                "md.okx.xauusdtp.default".to_owned(),
            ]
        );
    }

    #[test]
    fn live_runtime_enforces_per_feed_stale_age_seconds() {
        let config = runtime_with_feed_overrides(serde_json::json!({
            "BINANCE.XAUTUSDTP": { "stale_age_seconds": 1.0 },
            "OKX.XAUUSDTP": { "stale_age_seconds": 60.0 }
        }));
        let engine =
            build_strategy_engine_with_prod_strategy_id(&config, &SignalRegistry::with_builtins(), 0)
                .unwrap();
        let (temp_dir, sink) = dummy_sink();
        let runner = StrategyRunner::new(engine, DummyLiveVenue, sink);
        let mut runtime = LiveRuntime::new(runner, &config, Duration::from_secs(1)).unwrap();

        let binance = InstrumentId::from("BINANCE.XAUTUSDTP");
        let okx = InstrumentId::from("OKX.XAUUSDTP");
        let now = 1_000_000_000_000_u64;

        let packet = |instrument: &str, age_ns: u64| {
            MarketDataPacket::book_update(
                instrument,
                BookUpdate::new(now - age_ns, Side::Buy, 100.0, 0.0, 1.0),
            )
        };

        // Binance has a 1s stale limit: 1.0s is fresh, 1.0s + 1ns marks stale.
        runtime
            .on_market_data_packet(
                packet("BINANCE.XAUTUSDTP", 1_000_000_000),
                now,
                ActionLifecycleTimestamps::default(),
                None,
            )
            .unwrap();
        assert!(!runtime.runner.engine.market_data.feed_is_stale(&binance));

        runtime
            .on_market_data_packet(
                packet("BINANCE.XAUTUSDTP", 1_000_000_001),
                now,
                ActionLifecycleTimestamps::default(),
                None,
            )
            .unwrap();
        assert!(runtime.runner.engine.market_data.feed_is_stale(&binance));

        // Still stale at 1.0s (no flapping below FRESH_FEED_AGE_NS = 2s), fresh below 1.0s.
        runtime
            .on_market_data_packet(
                packet("BINANCE.XAUTUSDTP", 1_000_000_000),
                now,
                ActionLifecycleTimestamps::default(),
                None,
            )
            .unwrap();
        assert!(runtime.runner.engine.market_data.feed_is_stale(&binance));

        runtime
            .on_market_data_packet(
                packet("BINANCE.XAUTUSDTP", 999_999_999),
                now,
                ActionLifecycleTimestamps::default(),
                None,
            )
            .unwrap();
        assert!(!runtime.runner.engine.market_data.feed_is_stale(&binance));

        // OKX has a 60s stale limit: 45s is fresh, 60s + 1ns marks stale,
        // and recovers under FRESH_FEED_AGE_NS (2s).
        runtime
            .on_market_data_packet(
                packet("OKX.XAUUSDTP", 45_000_000_000),
                now,
                ActionLifecycleTimestamps::default(),
                None,
            )
            .unwrap();
        assert!(!runtime.runner.engine.market_data.feed_is_stale(&okx));

        runtime
            .on_market_data_packet(
                packet("OKX.XAUUSDTP", 60_000_000_001),
                now,
                ActionLifecycleTimestamps::default(),
                None,
            )
            .unwrap();
        assert!(runtime.runner.engine.market_data.feed_is_stale(&okx));

        runtime
            .on_market_data_packet(
                packet("OKX.XAUUSDTP", FRESH_FEED_AGE_NS - 1),
                now,
                ActionLifecycleTimestamps::default(),
                None,
            )
            .unwrap();
        assert!(!runtime.runner.engine.market_data.feed_is_stale(&okx));

        drop(runtime);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn runtime_json_feed_overrides_wire_policy_into_market_data_engine() {
        let config = runtime_with_feed_overrides(serde_json::json!({
            "BINANCE.XAUTUSDTP": {
                "channel": "bbo",
                "seeding_mode": "immediate",
                "trades_lead_the_book": false,
                "caps_book_depth": false
            }
        }));
        let mut engine = build_strategy_engine_with_prod_strategy_id(
            &config,
            &SignalRegistry::with_builtins(),
            0,
        )
        .unwrap();

        let binance = InstrumentId::from("BINANCE.XAUTUSDTP");
        // Immediate seeding: a single level update marks Binance valid.
        engine.market_data.on_book_update(
            binance.clone(),
            BookUpdate::new(100, Side::Buy, 100.0, 0.0, 5.0),
        );
        assert!(engine.market_data.feed_is_valid(&binance));

        // Deep snapshot (> 200 bps): caps_book_depth=false retains all 30 levels.
        let bids: Vec<FeedBookLevel> = (0..30)
            .map(|i| FeedBookLevel::aggregate(99.9 - i as f64 * 0.5, 10.0))
            .collect();
        let asks: Vec<FeedBookLevel> = (0..30)
            .map(|i| FeedBookLevel::aggregate(100.1 + i as f64 * 0.5, 10.0))
            .collect();
        engine
            .market_data
            .on_book_snapshot(BookSnapshot::new(200, "BINANCE.XAUTUSDTP", bids, asks));
        assert_eq!(engine.market_data.feeds[&binance].buy_book().levels().len(), 30);

        // trades_lead_the_book=false leaves best ask untouched by a buy trade.
        engine.market_data.on_trade_update(
            binance.clone(),
            TradeUpdate::new(300, Side::Buy, 100.1, 4.0),
        );
        assert_eq!(
            engine.market_data.feeds[&binance].best_ask().unwrap().quantity,
            10.0
        );
    }
}
