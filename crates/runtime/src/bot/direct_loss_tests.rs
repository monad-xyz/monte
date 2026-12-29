//! The live runtime reading a recorder directly, through its restarts.
use super::*;
use crate::bot::direct_feed::tests::{
    BINANCE, OKX, Recorder, expect_connected, next_read, socket_path, source,
};
use monte_engine::{BookSnapshot, MarketDataUpdate};
use monte_market_data::live_consume::{MarketDataParser, market_data_subject_for_instrument};
use monte_market_data::live_publish::LiveMarketDataUpdate;

const KURU2: &str = "KURU2.XAUT0USDC";

struct Bot {
    runtime: LiveRuntime<ThreadedVenue>,
    venue: ThreadedVenue,
    comms: strategy_control::StrategyComms,
    stats: ShadowLiveStats,
    parser: MarketDataParser,
    feed: DirectFeed,
}

impl Bot {
    /// A strategy with resting quotes, reading OKX and Binance from `path`.
    fn quoting(path: &Path) -> Self {
        Self::quoting_with(path, runtime_config_json())
    }

    /// [`Self::quoting`] on `config_json`, a variant of `runtime_config_json`.
    fn quoting_with(path: &Path, config_json: &str) -> Self {
        let venue = ThreadedVenue::default();
        let mut runtime = quoting_runtime_with(&venue, config_json);
        let comms = strategy_control::StrategyComms::offline("Strategy:test");
        let mut stats = ShadowLiveStats::default();
        acknowledge_submits(&venue, &mut runtime, &comms, &mut stats);
        let mut feed =
            DirectFeed::start(None, vec![source(path, &[OKX, BINANCE])], "test").unwrap();
        expect_connected(&mut feed);
        Self {
            runtime,
            venue,
            comms,
            stats,
            parser: MarketDataParser::default(),
            feed,
        }
    }

    /// Handle the feed's next read as the loop does.
    fn step(&mut self) {
        match next_read(&mut self.feed) {
            LiveRead::DirectMessage(message) => {
                let envelope = self.parser.parse(&message.payload).unwrap().unwrap();
                self.runtime
                    .process_envelope(envelope, now_timestamp_ns(), None)
                    .unwrap();
            }
            LiveRead::Direct(event) => {
                self.runtime.on_direct_event(event, now_timestamp_ns()).unwrap();
            }
            read => panic!("{read:?}"),
        }
        between_messages(&mut self.runtime, &self.comms, &mut self.stats).unwrap();
    }

    /// Handle falling a buffer behind on `instrument` as the loop does.
    fn lap(&mut self, instrument: &str) {
        let instrument = InstrumentId::from(instrument);
        self.runtime
            .on_direct_event(
                DirectEvent::Lapped {
                    subject: market_data_subject_for_instrument(&instrument, "default"),
                    instruments: vec![instrument],
                },
                now_timestamp_ns(),
            )
            .unwrap();
        between_messages(&mut self.runtime, &self.comms, &mut self.stats).unwrap();
    }

    fn feed_is_valid(&self, instrument: &str) -> bool {
        self.runtime
            .runner
            .engine
            .market_data
            .feed_is_valid(&InstrumentId::from(instrument))
    }

    fn bid(&self, instrument: &str, price: f64) -> f64 {
        self.runtime.runner.engine.market_data.book_quantity_at(
            &InstrumentId::from(instrument),
            monte_core::Side::Buy,
            price,
        )
    }
}

/// A recorder restart cancels the quotes at once and does not stop the
/// strategy. Nothing prices against the book from before, however long the
/// new run goes without sending a whole one, and quoting resumes when it does.
#[test]
fn a_recorder_restart_cancels_then_waits_for_new_books() {
    let path = socket_path();
    let recorder = Recorder::start(&path, "first");
    let mut bot = Bot::quoting(&path);
    let quotes = bot.venue.state().submitted.len();
    recorder.publish_book(BINANCE, 2400.0, 2401.0);
    bot.step();
    assert!(bot.feed_is_valid(BINANCE) && bot.feed_is_valid(OKX));

    drop(recorder);
    bot.step();
    assert_eq!(bot.runtime.open_order_count(), 0, "every quote is canceled");
    assert_eq!(bot.venue.state().canceled.len(), quotes);
    assert!(!bot.feed_is_valid(BINANCE) && !bot.feed_is_valid(OKX));
    assert_eq!(bot.bid(BINANCE, 2400.0), 0.0, "the old book is gone");
    assert!(bot.feed_is_valid(KURU2), "a feed read another way is untouched");

    let recorder = Recorder::start(&path, "second");
    bot.step();
    for _ in 0..monte_feed::LEVEL_UPDATES_TO_SEED {
        recorder.publish_level(BINANCE, 2390.0, 1.0);
        bot.step();
    }
    assert!(!bot.feed_is_valid(BINANCE), "changes alone are not a book");
    recorder.publish_book(BINANCE, 2400.0, 2401.0);
    bot.step();
    assert!(bot.feed_is_valid(BINANCE));
    assert_eq!(bot.venue.state().submitted.len(), quotes, "OKX has no book yet");

    recorder.publish_book(OKX, 2400.0, 2401.0);
    bot.step();
    assert!(bot.feed_is_valid(OKX));
    assert!(bot.venue.state().submitted.len() > quotes, "it quotes again");
}

/// Falling behind is handled the same way, without the 10 s hold a skipped
/// sequence starts: the new book already answers for what was missed.
#[test]
fn a_lapped_feed_restarts_from_the_next_book() {
    let path = socket_path();
    let recorder = Recorder::start(&path, "only");
    let mut bot = Bot::quoting(&path);
    recorder.publish_book(BINANCE, 2400.0, 2401.0);
    bot.step();
    recorder.publish_level(BINANCE, 2399.0, 1.0);
    let LiveRead::DirectMessage(_) = next_read(&mut bot.feed) else {
        panic!("the message this strategy never sees");
    };

    bot.lap(BINANCE);
    assert_eq!(bot.runtime.open_order_count(), 0);
    assert!(!bot.feed_is_valid(BINANCE) && bot.feed_is_valid(OKX));

    recorder.publish_book(BINANCE, 2402.0, 2403.0);
    bot.step();
    assert!(bot.feed_is_valid(BINANCE));
    assert_eq!(bot.runtime.feed_sequences.next_hold_expiry_ns(), None);
}

/// A feed that one level update makes valid still takes the next whole book,
/// for the levels that have not changed since the loss. Later ones are
/// redundant again.
#[test]
fn an_immediately_seeded_feed_is_repaired_by_the_next_minute_image() {
    let mut config: Value = serde_json::from_str(runtime_config_json()).unwrap();
    config["feed_overrides"] = serde_json::json!({BINANCE: {"seeding_mode": "immediate"}});
    let path = socket_path();
    let recorder = Recorder::start(&path, "only");
    let mut bot = Bot::quoting_with(&path, &config.to_string());
    let publish_image = |bid: f64| {
        let image = MarketDataUpdate::recorder_book_snapshot(BookSnapshot::new(
            now_timestamp_ns(),
            BINANCE,
            vec![monte_feed::FeedBookLevel::aggregate(bid, 1.0)],
            vec![monte_feed::FeedBookLevel::aggregate(2401.0, 1.0)],
        ));
        recorder.publish(BINANCE, vec![LiveMarketDataUpdate::Update(Box::new(image))]);
    };
    recorder.publish_book(BINANCE, 2400.0, 2401.0);
    bot.step();

    bot.lap(BINANCE);
    recorder.publish_level(BINANCE, 2390.0, 1.0);
    bot.step();
    assert!(bot.feed_is_valid(BINANCE));
    assert_eq!(bot.bid(BINANCE, 2400.0), 0.0);

    publish_image(2400.0);
    bot.step();
    assert_eq!(bot.bid(BINANCE, 2400.0), 1.0, "the image fills in the book");
    publish_image(2399.0);
    bot.step();
    assert_eq!(bot.bid(BINANCE, 2399.0), 0.0, "one is enough");
}

/// A scalar from before the loss is not used after it, by a signal or from the
/// feed, until the recorder sends that key again.
#[test]
fn scalars_from_before_a_loss_are_forgotten() {
    let mut config: Value = serde_json::from_str(runtime_config_json()).unwrap();
    for key in ["fast", "slow"] {
        config["strategy"]["signals"].as_array_mut().unwrap().push(serde_json::json!({
            "id": format!("ExternalScalar:{key}"),
            "type": "ExternalScalar",
            "instrument": OKX,
            "key": key,
        }));
    }
    for scalar_only in [true, false] {
        let path = socket_path();
        let recorder = Recorder::start(&path, "only");
        let mut bot = Bot::quoting_with(&path, &config.to_string());
        let okx = InstrumentId::from(OKX);
        bot.runtime
            .runner
            .engine
            .market_data
            .set_feed_seed_on_scalar(&okx, scalar_only);
        let publish = |key: &str, value: f64| {
            recorder.publish(
                OKX,
                vec![LiveMarketDataUpdate::Scalar {
                    key: key.to_owned(),
                    value: Some(value),
                }],
            );
        };
        let read = |bot: &Bot, key: &str| {
            let market_data = &bot.runtime.runner.engine.market_data;
            let signal = monte_core::SignalId::from(format!("ExternalScalar:{key}"));
            (
                market_data.feeds[&okx].scalar(key),
                market_data.signal_graph.is_valid(&signal),
            )
        };
        publish("fast", 1.0);
        publish("slow", 2.0);
        bot.step();
        bot.step();
        assert_eq!(read(&bot, "slow"), (Some(2.0), true));

        bot.lap(OKX);
        publish("fast", 3.0);
        bot.step();
        assert_eq!(read(&bot, "fast"), (Some(3.0), true));
        assert_eq!(read(&bot, "slow"), (None, false), "scalar_only={scalar_only}");
        assert_eq!(bot.feed_is_valid(OKX), scalar_only, "a book feed needs its book");
        publish("slow", 4.0);
        bot.step();
        assert_eq!(read(&bot, "slow"), (Some(4.0), true));
    }
}

/// The whole loop makes the same of a stream read directly as of the same
/// stream through NATS, and reports how long each took to arrive apart.
#[test]
fn the_loop_treats_direct_and_nats_messages_alike() {
    /// Hands over what a recorder published as NATS would.
    struct ViaNats(DirectFeed);
    impl LiveFeed for ViaNats {
        fn has_pending_data(&mut self) -> anyhow::Result<bool> {
            self.0.has_pending_data()
        }
        fn next_message(&mut self, timeout: Duration, busy: bool) -> anyhow::Result<LiveRead> {
            Ok(match self.0.next_message(timeout, busy)? {
                LiveRead::DirectMessage(message) => LiveRead::Message(message),
                read => read,
            })
        }
    }
    let run = |direct: bool| {
        let path = socket_path();
        let recorder = Recorder::start(&path, "only");
        let mut bot = Bot::quoting(&path);
        for step in 0..200_i32 {
            let bid = 2400.0 + f64::from(step % 7);
            recorder.publish_book(OKX, bid, bid + 1.0);
            recorder.publish_level(BINANCE, 2390.0 + f64::from(step % 5), f64::from(step % 3));
        }
        let settings = ShadowLiveSettings {
            nats_label: "test".to_owned(),
            nats_addr: "127.0.0.1:4222".to_owned(),
            subjects: Vec::new(),
            status_every_messages: 0,
            max_messages: Some(400),
            strategy_status_subject: None,
            strategy_control_subject: None,
            initial_strategy_mode: None,
            busy_poll: false,
            pin_cpu: None,
            disable_kuru2_reconcile: false,
        };
        let summary = if direct {
            live_loop(&mut bot.runtime, &mut bot.feed, &bot.comms, &mut bot.stats, &settings)
        } else {
            let mut feed = ViaNats(bot.feed);
            live_loop(&mut bot.runtime, &mut feed, &bot.comms, &mut bot.stats, &settings)
        }
        .unwrap();
        let books: Vec<_> = [OKX, BINANCE]
            .iter()
            .map(|instrument| {
                let feed = &bot.runtime.runner.engine.market_data.feeds
                    [&InstrumentId::from(*instrument)];
                format!("{:?} {:?}", feed.buy_book(), feed.sell_book())
            })
            .collect();
        (summary, bot.stats.packets, bot.stats.market_cycles, books)
    };
    let (direct_summary, direct_packets, direct_cycles, direct_books) = run(true);
    let (nats_summary, nats_packets, nats_cycles, nats_books) = run(false);
    assert_eq!(direct_packets, 400);
    assert_eq!(
        (direct_packets, direct_cycles, direct_books),
        (nats_packets, nats_cycles, nats_books)
    );
    assert!(
        direct_summary.contains(" delivery_timed=0 direct_delivery_timed=400 "),
        "{direct_summary}"
    );
    assert!(
        nats_summary.contains(" delivery_timed=400 ")
            && nats_summary.contains(" direct_delivery_timed=0 "),
        "{nats_summary}"
    );
}
