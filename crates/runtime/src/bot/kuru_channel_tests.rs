use super::*;
use std::sync::{Arc, Mutex};

const KURU2: &str = "KURU2.CBBTCUSDC";

fn two_venue_config_json() -> &'static str {
    r#"
    {
      "strategy_id": "Strategy:test",
      "venues": [
        {
          "type": "Kuru2",
          "instrument": "KURU2.CBBTCUSDC",
          "tick_size": 0.1,
          "market_address": "0xmarket",
          "order_entry": "direct",
          "private_key_env": "KURU2_PRIVATE_KEY"
        },
        {
          "type": "Crystal",
          "instrument": "CRYSTAL.WBTCUSDC",
          "tick_size": 0.1,
          "market_address": "0x0000000000000000000000000000000000000001",
          "deposited_balances": true,
          "private_key_env": "CRYSTAL_PRIVATE_KEY"
        }
      ],
      "strategy": {
        "actors": [
          {
            "id": "Quoter:kuru2",
            "type": "Quoter",
            "valuation": "Midpoint:fair",
            "instrument": "KURU2.CBBTCUSDC",
            "quantity": 0.0002,
            "iterations_widen": 4,
            "iterations_max": 6,
            "baseline_edge_bps": 4,
            "prop_skew_entry": 0.15,
            "prop_skew_exit": 0.05,
            "prop_maintain": 0.4,
            "post_only": true,
            "price_change_mode": "cancel_and_submit"
          },
          {
            "id": "Quoter:crystal",
            "type": "Quoter",
            "valuation": "Midpoint:fair",
            "instrument": "CRYSTAL.WBTCUSDC",
            "quantity": 0.0002,
            "iterations_widen": 4,
            "iterations_max": 6,
            "baseline_edge_bps": 5,
            "prop_skew_entry": 0.15,
            "prop_skew_exit": 0.075,
            "prop_maintain": 0.2,
            "post_only": true,
            "price_change_mode": "modify"
          }
        ],
        "signals": [
          {"id": "Midpoint:fair", "type": "Midpoint", "instrument": "COINBASE.BTCUSD"}
        ],
        "feeds": [
          {"instrument": "KURU2.CBBTCUSDC"},
          {"instrument": "CRYSTAL.WBTCUSDC"},
          {"instrument": "COINBASE.BTCUSD"}
        ],
        "pnl_mark_signal": "Midpoint:fair",
        "pnl_monitor_params": {
          "drawdown_reduce": 10,
          "drawdown_shutdown": 20
        }
      }
    }
    "#
}

#[test]
fn kuru2_ignores_proposed_channel_fills_and_waits_for_slot_confirmer_on_default_channel() {
    for mode in ["cancel_and_submit", "submit_then_cancel"] {
        check_pending_passive_fill(mode);
    }
}

fn check_pending_passive_fill(mode: &str) {
    use monte_venues::kuru::v2::{
        Kuru2Context, Kuru2Gas, Kuru2SlotConfirmer, Kuru2SlotConfirmerConfig, Kuru2SlotReader,
        slots::{MAX_SLOTS, SlotBook},
    };
    use monte_venues::kuru::{
        GuardedKuruExecutionClient, KuruAsyncExecutionClient, KuruExecutionLimits,
        KuruExecutionVenue, KuruMarket, KuruOrderBookParams, KuruRpcTransactionClient,
        KuruRpcTransactionClientConfig,
    };
    use std::sync::atomic::{AtomicU32, Ordering};

    struct FakeSlotReader {
        slots: Arc<Mutex<[u64; MAX_SLOTS as usize]>>,
        reads: Arc<AtomicU32>,
    }
    impl Kuru2SlotReader for FakeSlotReader {
        fn read_slot_order_id(
            &self,
            slot: u8,
        ) -> Result<u64, monte_venues::kuru::KuruClientError> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            Ok(self.slots.lock().unwrap()[usize::from(slot)])
        }
    }

    const KEY: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
    let chain_slots = Arc::new(Mutex::new([0u64; MAX_SLOTS as usize]));
    let reads = Arc::new(AtomicU32::new(0));
    chain_slots.lock().unwrap()[0] = 41;
    let ctx = Arc::new(Kuru2Context::new(
        54,
        "0xc9dE998e272d59a19CEA3783C8dd44f87A86405D",
        1,
        1,
        Kuru2Gas::default(),
        SlotBook::with_occupants(&[(0, 41)]),
    ));
    let params = KuruOrderBookParams {
        price_precision: 10_000,
        size_precision: 10_000,
        base_asset_decimals: 18,
        quote_asset_decimals: 6,
        kuru2: Arc::clone(&ctx),
    };
    let tx_client = KuruRpcTransactionClient::try_new(
        KuruRpcTransactionClientConfig::new("http://127.0.0.1:1", KEY)
            .with_chain_id(143)
            .with_fees(10, 1),
    )
    .unwrap();
    let confirmer = Kuru2SlotConfirmer::spawn(
        FakeSlotReader {
            slots: Arc::clone(&chain_slots),
            reads: Arc::clone(&reads),
        },
        Arc::clone(&ctx),
        Kuru2SlotConfirmerConfig {
            retry_delay: Duration::from_millis(5),
            max_attempts: 2,
            cooldown: Duration::ZERO,
        },
    );
    let client = GuardedKuruExecutionClient::new(
        KuruAsyncExecutionClient::new(tx_client, params),
        KuruExecutionLimits::default(),
    );
    let mut kuru = super::kuru_live::KuruLiveSafetyVenue::with_slot_confirmer(
        KuruExecutionVenue::new(
            client,
            KuruMarket::new(KURU2, "0xc9dE998e272d59a19CEA3783C8dd44f87A86405D"),
        ),
        confirmer,
    )
    .with_pending_fill_timings(Duration::from_millis(10), Duration::from_secs(2));
    kuru.live_venue_order_ids.insert(VenueOrderId::from("41"));

    let config_json = r#"
    {
      "strategy_id": "Strategy:test",
      "venues": [
        {
          "type": "Kuru2",
          "instrument": "KURU2.CBBTCUSDC",
          "tick_size": 0.1,
          "market_address": "0xc9dE998e272d59a19CEA3783C8dd44f87A86405D",
          "order_entry": "direct"
        }
      ],
      "strategy": {
        "actors": [
          {
            "id": "Quoter:kuru2",
            "type": "Quoter",
            "valuation": "Midpoint:fair",
            "instrument": "KURU2.CBBTCUSDC",
            "quantity": 1.0,
            "iterations_widen": 1,
            "iterations_max": 1,
            "baseline_edge_bps": 5,
            "prop_skew_entry": 0.0,
            "prop_skew_exit": 0.0,
            "prop_maintain": 0.4,
            "post_only": true,
            "price_change_mode": "MODE"
          }
        ],
        "signals": [
          {"id": "Midpoint:fair", "type": "Midpoint", "instrument": "COINBASE.BTCUSD"}
        ],
        "feeds": [
          {"instrument": "KURU2.CBBTCUSDC"},
          {"instrument": "COINBASE.BTCUSD"}
        ],
        "pnl_mark_signal": "Midpoint:fair",
        "pnl_monitor_params": {
          "drawdown_reduce": 10,
          "drawdown_shutdown": 20
        }
      }
    }
    "#;
    let config = RuntimeConfig::from_json(&config_json.replace("MODE", mode)).unwrap();
    let engine = build_strategy_engine_starting_at(
        &config,
        &SignalRegistry::with_builtins(),
        0,
        BTreeMap::new(),
        BTreeMap::new(),
    )
    .unwrap();
    let multi = MultiLiveVenue::new(vec![(
        InstrumentId::from(KURU2),
        LiveVenueSlot::Kuru2(Box::new(kuru)),
    )])
    .unwrap();
    let mut runtime = LiveRuntime::new(
        StrategyRunner::new(engine, multi, RuntimePostTradeSink::disconnected()),
        &config,
        Duration::from_secs(1),
    )
    .unwrap();
    runtime.apply_initial_mode(Some(monte_strategy::StrategyMode::Normal));

    // Seed both books around 100.05 so the Quoter's target quotes match our
    // resting buy (100.0) and sell (100.1) orders and emit no extra actions.
    let now = now_timestamp_ns();
    runtime
        .runner
        .engine
        .market_data
        .on_packet(MarketDataPacket::single(
            monte_engine::MarketDataUpdate::book_snapshot(monte_engine::BookSnapshot::new(
                now,
                "COINBASE.BTCUSD",
                vec![monte_feed::FeedBookLevel::aggregate(100.0, 5.0)],
                vec![monte_feed::FeedBookLevel::aggregate(100.1, 5.0)],
            )),
        ));
    runtime
        .runner
        .engine
        .market_data
        .on_packet(MarketDataPacket::single(
            monte_engine::MarketDataUpdate::kuru2_order_book_snapshot(
                monte_engine::BookSnapshot::new(
                    now,
                    KURU2,
                    vec![monte_feed::FeedBookLevel::new(
                        100.0,
                        vec![monte_feed::BookOrder::new("41", 1.0)],
                    )],
                    vec![monte_feed::FeedBookLevel::new(
                        100.1,
                        vec![monte_feed::BookOrder::new("42", 1.0)],
                    )],
                ),
            ),
        ));

    // Put resting buy (41 @ 100.0) and sell (42 @ 100.1) orders into OrderManager.
    let intents = vec![
        monte_actors::OrderIntent::SubmitLimit {
            actor_id: monte_core::ActorId::from("Quoter:kuru2"),
            instrument: InstrumentId::from(KURU2),
            side: monte_core::Side::Buy,
            price: 100.0,
            quantity: 1.0,
            post_only: true,
        },
        monte_actors::OrderIntent::SubmitLimit {
            actor_id: monte_core::ActorId::from("Quoter:kuru2"),
            instrument: InstrumentId::from(KURU2),
            side: monte_core::Side::Sell,
            price: 100.1,
            quantity: 1.0,
            post_only: true,
        },
    ];
    let requests = runtime
        .runner
        .engine
        .order_manager
        .apply_intents(intents, now)
        .unwrap();
    let order_id = requests[0].internal_order_id().clone();
    let sell_order_id = requests[1].internal_order_id().clone();
    runtime
        .runner
        .on_order_events(vec![
            OrderEvent::Accepted {
                timestamp: now + 1,
                internal_order_id: order_id.clone(),
                venue_order_id: VenueOrderId::from("41"),
                transaction_hash: None,
            },
            OrderEvent::Accepted {
                timestamp: now + 1,
                internal_order_id: sell_order_id,
                venue_order_id: VenueOrderId::from("42"),
                transaction_hash: None,
            },
        ])
        .unwrap();

    let make_trade_envelope = |channel: &str, ts: u64| ParsedEnvelope {
        meta: EnvelopeMeta {
            feed_id: KURU2.to_owned(),
            exchange: "KURU2".to_owned(),
            instrument: InstrumentId::from(KURU2),
            channel: channel.to_owned(),
            market_type: None,
            source_sequence: None,
            publisher_sequence: None,
            publisher_session_id: None,
            event_ts_ns: Some(ts),
            received_ts_ns: Some(ts),
            normalized_ts_ns: Some(ts),
            published_ts_ns: Some(ts),
        },
        packet: Some(MarketDataPacket::single(
            monte_engine::MarketDataUpdate::kuru2_trade_order(
                KURU2,
                monte_engine::Kuru2TradeOrderUpdate {
                    order_book_update: monte_feed::OrderBookUpdate::new(
                        monte_feed::BookUpdate::new(ts, monte_core::Side::Buy, 100.0, 1.0, 0.0),
                        "41",
                        0.0,
                    ),
                    trade_update: monte_feed::TradeUpdate::new(
                        ts,
                        monte_core::Side::Sell,
                        100.0,
                        1.0,
                    ),
                    trade_id: 7,
                    order_id: 41,
                    maker_account_id: 54,
                    taker_account_id: 9,
                    maker_side: monte_core::Side::Buy,
                    taker_side: monte_core::Side::Sell,
                    price_raw: 1_000_000,
                    price: 100.0,
                    filled_size_raw: 10_000,
                    filled_size: 1.0,
                    remaining_size_raw: 0,
                    remaining_size: 0.0,
                    notional: 100.0,
                    maker_fee_pps: 0,
                    maker_fee_quote: 0.0,
                },
            ),
        )),
    };

    // (a) A trade arriving on the unfinalized `.proposed` channel for a live
    // KURU2 venue must fail closed instead of shifting position or silently dropping fills.
    let err = runtime
        .on_envelope(make_trade_envelope("proposed", now + 5), now + 5)
        .expect_err("proposed channel KURU2 packet must return an error");
    assert!(
        err.to_string().contains("non-finalized channel proposed"),
        "unexpected error: {err}"
    );
    let _ = runtime.runner.poll_venue().unwrap();
    assert_eq!(
        runtime
            .runner
            .engine
            .strategy
            .position_for_instrument(&InstrumentId::from(KURU2)),
        0.0,
        "proposed channel trade must not mutate position"
    );
    assert_eq!(
        runtime.runner.engine.order_manager.orders()[&order_id].status,
        monte_execution::OrderStatus::Resting
    );
    assert_eq!(reads.load(Ordering::Relaxed), 0);

    // A lower fair value would replace the buy. Once the trade arrives
    // we must still be able to cancel, but cannot risk buying twice.
    let reprice = |strategy: &monte_strategy::StrategyRuntime| {
        let values = BTreeMap::from([(
            monte_core::SignalId::from("Midpoint:fair"),
            monte_signals::SignalSnapshot {
                value: monte_signals::SignalValue::Number(99.5),
                is_valid: true,
            },
        )]);
        let books = BTreeMap::from([(
            InstrumentId::from(KURU2),
            monte_core::BookEvent::new(
                InstrumentId::from(KURU2),
                vec![monte_core::BookLevel::new(99., 5.)],
                vec![monte_core::BookLevel::new(101., 5.)],
            ),
        )]);
        strategy.collect_actor_intents_from_snapshots(&values, &books)
    };
    use monte_actors::OrderIntent;
    let submits = |intent: &OrderIntent| {
        matches!(
            intent,
            OrderIntent::SubmitLimit { .. }
                | OrderIntent::ModifyLimit { .. }
                | OrderIntent::SubmitIoc { .. }
        )
    };
    assert!(reprice(&runtime.runner.engine.strategy).iter().any(submits));

    // (b) A finalized `default` channel passive fill while the order still rests
    // on chain (`chain_slots[0] == 41`) must wait for RPC slot confirmation.
    runtime
        .on_envelope(make_trade_envelope("default", now + 10), now + 10)
        .unwrap();
    let during = reprice(&runtime.runner.engine.strategy);
    assert!(!during.iter().any(submits), "{during:?}");
    assert!(
        during.iter().any(|intent| matches!(
            intent,
            OrderIntent::CancelOrder { internal_order_id, .. } if internal_order_id == &order_id
        )),
        "{during:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline && reads.load(Ordering::Relaxed) < 2 {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(reads.load(Ordering::Relaxed) >= 2);
    let _ = runtime.runner.poll_venue().unwrap();
    assert_eq!(
        runtime
            .runner
            .engine
            .strategy
            .position_for_instrument(&InstrumentId::from(KURU2)),
        0.0,
        "unconfirmed passive fill must not shift position while order rests on chain"
    );
    assert_eq!(
        runtime.runner.engine.order_manager.orders()[&order_id].status,
        monte_execution::OrderStatus::Resting
    );

    assert!(!reprice(&runtime.runner.engine.strategy).iter().any(submits));

    // (c) Once RPC clears slot 0 on chain, periodic polling alone (with no
    // re-sent trade envelope) re-requests confirmation and applies the fill.
    chain_slots.lock().unwrap()[0] = 0;
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline
        && runtime
            .runner
            .engine
            .strategy
            .position_for_instrument(&InstrumentId::from(KURU2))
            == 0.0
    {
        let _ = runtime.runner.poll_venue().unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        runtime
            .runner
            .engine
            .strategy
            .position_for_instrument(&InstrumentId::from(KURU2)),
        1.0
    );
    assert_eq!(
        runtime.runner.engine.order_manager.orders()[&order_id].status,
        monte_execution::OrderStatus::Filled
    );
    assert!(reprice(&runtime.runner.engine.strategy).iter().any(submits));
}

#[test]
fn live_runtime_rejects_proposed_onchain_blocks_and_proposed_subjects_for_kuru2() {
    let mut json: serde_json::Value = serde_json::from_str(two_venue_config_json()).unwrap();
    json["onchain_blocks"] = serde_json::json!("proposed");
    let proposed_config = RuntimeConfig::from_json(&json.to_string()).unwrap();
    let err = live_runtime(
        &proposed_config,
        RuntimePostTradeSink::disconnected(),
        0,
        &SignalRegistry::with_builtins(),
        true,
    )
    .err()
    .expect("KURU2 live runtime must refuse onchain_blocks: proposed");
    assert!(
        err.to_string().contains("finalized"),
        "expected finalized requirement error, got: {err}"
    );

    let finalized_config = RuntimeConfig::from_json(two_venue_config_json()).unwrap();
    let subject_err = check_live_kuru2_subjects(
        &finalized_config,
        &[
            "md.kuru2.cbbtcusdc.proposed".to_owned(),
            "md.crystal.wbtcusdc.default".to_owned(),
            "md.coinbase.btcusd.default".to_owned(),
        ],
    )
    .expect_err("KURU2 live startup must refuse --subject targeting .proposed");
    assert!(
        subject_err
            .to_string()
            .contains("md.kuru2.cbbtcusdc.proposed"),
        "unexpected error: {subject_err}"
    );

    let wildcard_err =
        check_live_kuru2_subjects(&finalized_config, &["md.kuru2.*.proposed".to_owned()])
            .expect_err("KURU2 live startup must refuse wildcard --subject matching .proposed");
    assert!(
        wildcard_err
            .to_string()
            .contains("md.kuru2.cbbtcusdc.proposed"),
        "unexpected error: {wildcard_err}"
    );

    let mut override_channel = json.clone();
    override_channel["onchain_blocks"] = serde_json::json!("finalized");
    override_channel["feed_overrides"] = serde_json::json!({
        "KURU2.CBBTCUSDC": { "channel": "proposed" }
    });
    let override_channel_config = RuntimeConfig::from_json(&override_channel.to_string()).unwrap();
    let override_err = check_live_kuru2_subjects(&override_channel_config, &[])
        .expect_err("KURU2 live startup must refuse feed_overrides channel = proposed");
    assert!(
        override_err.to_string().contains("feed_overrides.KURU2.CBBTCUSDC.channel"),
        "unexpected error: {override_err}"
    );

    let mut override_subject = json;
    override_subject["onchain_blocks"] = serde_json::json!("finalized");
    override_subject["feed_overrides"] = serde_json::json!({
        "KURU2.CBBTCUSDC": { "subject": "md.kuru2.cbbtcusdc.proposed" }
    });
    let override_subject_config = RuntimeConfig::from_json(&override_subject.to_string()).unwrap();
    let override_subj_err = check_live_kuru2_subjects(&override_subject_config, &[])
        .expect_err("KURU2 live startup must refuse feed_overrides subject matching .proposed");
    assert!(
        override_subj_err.to_string().contains("md.kuru2.cbbtcusdc.proposed"),
        "unexpected error: {override_subj_err}"
    );

    check_live_kuru2_subjects(
        &finalized_config,
        &[
            "md.kuru2.cbbtcusdc.default".to_owned(),
            "md.crystal.wbtcusdc.proposed".to_owned(),
            "md.coinbase.btcusd.default".to_owned(),
        ],
    )
    .expect("KURU2 on default channel with non-KURU2 proposed feed must be accepted");
}
