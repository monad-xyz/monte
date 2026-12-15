use super::*;
use super::live::{between_messages, tests::quoting_strategy_runtime};
use std::sync::{Arc, Mutex};

const KURU2: &str = "KURU2.CBBTCUSDC";
const CRYSTAL: &str = "CRYSTAL.WBTCUSDC";

/// A venue that records each batch it is sent and answers from outside the
/// loop, as a worker thread does.
#[derive(Clone, Default)]
struct FakeVenue(Arc<Mutex<FakeVenueState>>);

#[derive(Default)]
struct FakeVenueState {
    batches: Vec<Vec<InternalOrderId>>,
    submitted: Vec<InternalOrderId>,
    canceled: Vec<InternalOrderId>,
    events: Vec<OrderEvent>,
    failure: Option<ExecutionError>,
    /// Refuse every batch, having sent nothing.
    refuse_batches: bool,
    defers: bool,
}

impl FakeVenue {
    fn state(&self) -> std::sync::MutexGuard<'_, FakeVenueState> {
        self.0.lock().unwrap()
    }

    fn slot(&self, label: &'static str) -> LiveVenueSlot {
        LiveVenueSlot::Test {
            label,
            venue: Box::new(self.clone()),
        }
    }

    /// Accept every order submitted so far.
    fn accept_all(&self) {
        let mut state = self.state();
        let accepted = state
            .submitted
            .iter()
            .enumerate()
            .map(|(index, id)| OrderEvent::Accepted {
                timestamp: now_timestamp_ns(),
                internal_order_id: id.clone(),
                venue_order_id: VenueOrderId::from(format!("{id}-{index}")),
                transaction_hash: None,
            })
            .collect::<Vec<_>>();
        state.events.extend(accepted);
    }
}

impl ExecutionVenue for FakeVenue {
    fn submit(&mut self, request: SubmitOrderRequest) -> Result<(), ExecutionError> {
        self.state().submitted.push(request.internal_order_id);
        Ok(())
    }

    /// Every cancel succeeds at once, as a venue's acknowledgement.
    fn cancel(&mut self, request: CancelOrderRequest) -> Result<(), ExecutionError> {
        let mut state = self.state();
        state.events.push(OrderEvent::CancelAccepted {
            timestamp: now_timestamp_ns(),
            internal_order_id: request.internal_order_id.clone(),
            transaction_hash: None,
        });
        state.canceled.push(request.internal_order_id);
        Ok(())
    }

    fn send_batch(&mut self, requests: &[OrderRequest]) -> Result<(), BatchSendError> {
        if self.state().refuse_batches {
            return Err(ExecutionError::new("rpc down").into());
        }
        self.state().batches.push(
            requests
                .iter()
                .map(|request| request.internal_order_id().clone())
                .collect(),
        );
        for request in requests {
            self.send(request.clone())?;
        }
        Ok(())
    }

    fn poll(&mut self) -> Vec<OrderEvent> {
        std::mem::take(&mut self.state().events)
    }

    fn defers_action_records_until_timing(&self) -> bool {
        self.state().defers
    }

    fn check_health(&mut self) -> Result<(), ExecutionError> {
        self.state().failure.clone().map_or(Ok(()), Err)
    }
}

fn submit(instrument: &str, id: &str) -> OrderRequest {
    OrderRequest::Submit(SubmitOrderRequest {
        timestamp: 1,
        internal_order_id: InternalOrderId::from(id),
        actor_id: monte_core::ActorId::from("Quoter:q"),
        instrument: InstrumentId::from(instrument),
        side: monte_core::Side::Buy,
        price: 1.0,
        quantity: 1.0,
        order_type: monte_core::OrderType::Limit,
        time_in_force: monte_core::TimeInForce::Gtc,
        post_only: true,
        reference_price: None,
    })
}

fn ids(values: &[&str]) -> Vec<InternalOrderId> {
    values.iter().map(|id| InternalOrderId::from(*id)).collect()
}

fn two_venues(kuru2: &FakeVenue, crystal: &FakeVenue) -> MultiLiveVenue {
    MultiLiveVenue::new(vec![
        (InstrumentId::from(KURU2), kuru2.slot("kuru")),
        (InstrumentId::from(CRYSTAL), crystal.slot("crystal")),
    ])
    .unwrap()
}

/// Each venue is sent only its own requests, as one batch in the order the
/// strategy made them, so KURU2 can still pack a cycle into one transaction.
#[test]
fn a_batch_reaches_each_venue_as_its_own_batch_in_order() {
    let (kuru2, crystal) = (FakeVenue::default(), FakeVenue::default());
    let mut venue = two_venues(&kuru2, &crystal);

    venue
        .send_batch(&[
            submit(KURU2, "k1"),
            submit(CRYSTAL, "p1"),
            submit(KURU2, "k2"),
            submit(CRYSTAL, "p2"),
        ])
        .unwrap();
    venue.send_batch(&[submit(CRYSTAL, "p3")]).unwrap();

    assert_eq!(kuru2.state().batches, vec![ids(&["k1", "k2"])]);
    assert_eq!(
        crystal.state().batches,
        vec![ids(&["p1", "p2"]), ids(&["p3"])]
    );
    assert_eq!(venue.venue_label(), "kuru+crystal");
}

/// One venue refusing its batch does not keep the other's from going out,
/// and the error names every request that did, so the runner keeps their
/// records.
#[test]
fn a_refused_batch_still_sends_the_other_venues_requests() {
    let (kuru2, crystal) = (FakeVenue::default(), FakeVenue::default());
    kuru2.state().refuse_batches = true;
    let mut venue = two_venues(&kuru2, &crystal);

    let error = venue
        .send_batch(&[submit(KURU2, "k1"), submit(CRYSTAL, "p1")])
        .unwrap_err();

    assert_eq!(error.error.message(), "rpc down");
    assert_eq!(error.sent_internal_order_ids, ids(&["p1"]));
    assert_eq!(crystal.state().batches, vec![ids(&["p1"])]);
}

/// A cycle on one instrument reaches its venue as it came, and the other
/// venue is sent nothing, not an empty batch. A failure passes through with
/// the venue's own account of what went out.
#[test]
fn a_one_instrument_cycle_reaches_only_its_venue() {
    let (kuru2, crystal) = (FakeVenue::default(), FakeVenue::default());
    let mut venue = two_venues(&kuru2, &crystal);

    venue
        .send_batch(&[submit(CRYSTAL, "p1"), submit(CRYSTAL, "p2")])
        .unwrap();
    venue.send_batch(&[]).unwrap();

    assert_eq!(crystal.state().batches, vec![ids(&["p1", "p2"])]);
    assert!(kuru2.state().batches.is_empty());

    crystal.state().refuse_batches = true;
    let error = venue.send_batch(&[submit(CRYSTAL, "p3")]).unwrap_err();
    assert_eq!(error.error.message(), "rpc down");
    assert!(error.sent_internal_order_ids.is_empty());
}

/// When the second venue refuses its part of a mixed cycle, the first
/// venue's requests are still named as sent.
#[test]
fn a_later_venues_failure_names_the_earlier_venues_requests_as_sent() {
    let (kuru2, crystal) = (FakeVenue::default(), FakeVenue::default());
    crystal.state().refuse_batches = true;
    let mut venue = two_venues(&kuru2, &crystal);

    let error = venue
        .send_batch(&[
            submit(CRYSTAL, "p1"),
            submit(KURU2, "k1"),
            submit(KURU2, "k2"),
        ])
        .unwrap_err();

    assert_eq!(error.sent_internal_order_ids, ids(&["k1", "k2"]));
}

/// A request for an instrument no venue trades is refused, not guessed at.
#[test]
fn a_request_for_an_untraded_instrument_is_refused() {
    let (kuru2, crystal) = (FakeVenue::default(), FakeVenue::default());
    let mut venue = two_venues(&kuru2, &crystal);

    let error = venue
        .send_batch(&[submit(KURU2, "k1"), submit("CRYSTAL.MONUSDC", "c1")])
        .unwrap_err();

    assert!(
        error
            .error
            .message()
            .contains("no venue trades CRYSTAL.MONUSDC")
    );
    assert!(kuru2.state().batches.is_empty(), "nothing is sent");
}

#[test]
fn each_instrument_has_one_venue_and_venues_agree_on_action_timing() {
    let (a, b) = (FakeVenue::default(), FakeVenue::default());
    let error = MultiLiveVenue::new(vec![
        (InstrumentId::from(KURU2), a.slot("a")),
        (InstrumentId::from(KURU2), b.slot("b")),
    ])
    .err()
    .unwrap();
    assert!(
        error.to_string().contains("traded by two venues"),
        "{error}"
    );

    b.state().defers = true;
    let error = MultiLiveVenue::new(vec![
        (InstrumentId::from(KURU2), a.slot("a")),
        (InstrumentId::from(CRYSTAL), b.slot("b")),
    ])
    .err()
    .unwrap();
    assert!(error.to_string().contains("action timing"), "{error}");
}

/// A failed venue is named, so the operator knows which one stopped the run.
#[test]
fn a_venue_failure_names_the_venue() {
    let (kuru2, crystal) = (FakeVenue::default(), FakeVenue::default());
    crystal.state().failure = Some(ExecutionError::new("nonce moved under the venue"));
    let mut venue = two_venues(&kuru2, &crystal);

    let error = venue.check_health().unwrap_err();

    assert_eq!(error.message(), "crystal: nonce moved under the venue");
}

/// One venue alone fails its shutdown as it always has: nothing else is left
/// to drain.
#[test]
fn one_venue_alone_still_fails_its_shutdown() {
    let kuru2 = FakeVenue::default();
    kuru2.state().failure = Some(ExecutionError::new("worker died"));
    let mut venue =
        MultiLiveVenue::new(vec![(InstrumentId::from(KURU2), kuru2.slot("kuru"))]).unwrap();

    venue.begin_shutdown();

    assert_eq!(venue.check_health().unwrap_err().message(), "worker died");
    assert!(venue.failed_venues().is_empty());
}

/// The strategy quotes on both venues, one venue's worker dies, and the run
/// stops: the other venue's quotes are still canceled, and the shutdown fails
/// naming the venue that left its orders resting.
#[test]
fn a_failed_venue_does_not_keep_the_others_quotes_resting_at_shutdown() {
    let (kuru2, crystal) = (FakeVenue::default(), FakeVenue::default());
    let mut runtime = quoting_strategy_runtime(
        two_venue_config_json(),
        two_venues(&kuru2, &crystal),
        &[KURU2, CRYSTAL, "COINBASE.BTCUSD"],
    );
    let comms = strategy_control::StrategyComms::offline("Strategy:test");
    let mut stats = ShadowLiveStats::default();
    let kuru2_quotes = kuru2.state().submitted.clone();
    let crystal_quotes = crystal.state().submitted.clone();
    assert!(
        !kuru2_quotes.is_empty() && !crystal_quotes.is_empty(),
        "both venues quote"
    );
    kuru2.accept_all();
    crystal.accept_all();
    between_messages(&mut runtime, &comms, &mut stats).unwrap();
    assert_eq!(
        runtime.open_order_count(),
        kuru2_quotes.len() + crystal_quotes.len()
    );

    crystal.state().failure = Some(ExecutionError::new("nonce moved under the venue"));
    let error = between_messages(&mut runtime, &comms, &mut stats).unwrap_err();

    let mut canceled = kuru2.state().canceled.clone();
    canceled.sort();
    let mut expected = kuru2_quotes.clone();
    expected.sort();
    assert_eq!(canceled, expected, "every KURU2 quote is canceled");
    assert!(
        crystal.state().canceled.is_empty(),
        "the failed venue is sent nothing"
    );
    assert_eq!(runtime.open_order_count(), crystal_quotes.len());
    let message = error.to_string();
    assert!(
        message.contains("crystal: nonce moved under the venue"),
        "{message}"
    );
    assert!(
        message.contains("graceful shutdown failed")
            && message.contains("failed_venues=[crystal(nonce moved under the venue)]"),
        "{message}"
    );
}

/// The live strategy's config across both venues: what `live_runtime` builds
/// the strategy from, with each venue's key named.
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
          "market_address": "0xcrystal",
          "deposited_balances": false,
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

/// A two-venue strategy validates and dry-runs with neither venue reachable
/// nor either key set.
#[test]
fn a_two_venue_config_validates_and_dry_runs_offline() {
    let dir = crate::bot::tests::test_dir("multi-venue-dry-run");
    let mut runtime: serde_json::Value = serde_json::from_str(two_venue_config_json()).unwrap();
    let strategy = runtime.as_object_mut().unwrap().remove("strategy").unwrap();
    let (config, strategy_path) = (dir.join("runtime.json"), dir.join("strategy.json"));
    fs::write(&config, runtime.to_string()).unwrap();
    fs::write(&strategy_path, strategy.to_string()).unwrap();
    for (mode, expected) in [
        ("--validate-only", "valid runtime config"),
        ("--dry-run", "dry-run runtime assembled"),
    ] {
        let output = crate::bot::run([
            "--config".to_owned(),
            config.to_string_lossy().into_owned(),
            "--strategy".to_owned(),
            strategy_path.to_string_lossy().into_owned(),
            mode.to_owned(),
        ])
        .unwrap();
        assert!(output.starts_with(expected), "{mode}: {output}");
    }
}

/// Two key names holding one key are judged as one key: a KURU2 venue
/// through Relay sends no transaction, so it may share Crystal's key, while a
/// direct one would take Crystal's nonces and is refused before startup.
#[test]
fn venues_sharing_a_key_are_refused_only_where_their_nonces_collide() {
    // A well-known test key, never funded.
    const KEY: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
    // Names only this test reads.
    unsafe {
        std::env::set_var("MULTI_VENUE_TEST_KEY_A", KEY);
        std::env::set_var("MULTI_VENUE_TEST_KEY_B", KEY);
    }
    let config = |order_entry: &str| {
        let json = two_venue_config_json()
            .replace("KURU2_PRIVATE_KEY", "MULTI_VENUE_TEST_KEY_A")
            .replace("CRYSTAL_PRIVATE_KEY", "MULTI_VENUE_TEST_KEY_B")
            .replace(
                r#""order_entry": "direct""#,
                &format!(r#""order_entry": "{order_entry}", "account_id": 12"#),
            );
        RuntimeConfig::from_json(&json).unwrap()
    };

    refuse_shared_signers(&config("relay")).unwrap();
    let error = refuse_shared_signers(&config("direct"))
        .unwrap_err()
        .to_string();

    assert!(
        error.contains(
            "Kuru2 (MULTI_VENUE_TEST_KEY_A) and Crystal (MULTI_VENUE_TEST_KEY_B) sign with the \
             same key"
        ),
        "{error}"
    );
}
