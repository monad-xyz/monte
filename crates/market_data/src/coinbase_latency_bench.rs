//! Coinbase recorder latency, receive to publish, the way the live stream
//! reports it: `published_ts_ns - received_ts_ns` of every envelope, over a
//! synthetic BTC-USD `level2` and `matches` stream, one message per
//! millisecond. Run with
//! `cargo test -p monte-market-data --release coinbase_recorder_latency -- --ignored --nocapture`.
use super::tests::with_recorder_env;
use super::*;
use crate::latency_bench::{
    STEPS, TrueBook, bench_vars, fake_nats, paced_socket, price, report, size,
};
use crate::test_env::run_until_done;
use rand::{Rng, SeedableRng, rngs::StdRng};

fn level(bid: bool, time: &str, tick: i64, quantity: f64) -> JsonValue {
    json!({
        "side": if bid { "bid" } else { "offer" },
        "event_time": time,
        "price_level": price(tick),
        "new_quantity": size(quantity),
    })
}

fn stream(seed: u64) -> (Vec<Vec<JsonValue>>, Vec<Vec<JsonValue>>) {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut book = TrueBook::new(&mut rng);
    let mut sequence = 0;
    let mut next = |channel: &str, time: &str, events: JsonValue| {
        sequence += 1;
        json!({"channel": channel, "timestamp": time, "sequence_num": sequence, "events": events})
    };
    let now = || chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    let time = now();
    let (bids, asks) = book.window(1000);
    let levels: Vec<_> = bids
        .iter()
        .map(|(tick, quantity)| level(true, &time, *tick, *quantity))
        .chain(
            asks.iter()
                .map(|(tick, quantity)| level(false, &time, *tick, *quantity)),
        )
        .collect();
    let mut l2_steps = vec![vec![next(
        "l2_data",
        &time,
        json!([{"type": "snapshot", "product_id": "BTC-USD", "updates": levels}]),
    )]];
    let mut trade_steps = vec![Vec::new()];
    let mut trade_sequence = 0i64;
    for _ in 0..STEPS {
        let time = now();
        let changes = book.step(&mut rng);
        let updates: Vec<_> = changes
            .iter()
            .map(|change| level(change.bid, &time, change.tick, change.size))
            .collect();
        l2_steps.push(vec![next(
            "l2_data",
            &time,
            json!([{"type": "update", "product_id": "BTC-USD", "updates": updates}]),
        )]);
        if rng.random_bool(0.2) {
            let (bid, ask) = book.touch();
            let buy = rng.random_bool(0.5);
            trade_sequence += 1;
            trade_steps.push(vec![json!({
                "type": "match",
                "trade_id": rng.random::<u32>(),
                "maker_order_id": "11111111-1111-1111-1111-111111111111",
                "taker_order_id": "22222222-2222-2222-2222-222222222222",
                "side": if buy { "sell" } else { "buy" },
                "size": size(rng.random_range(0.001..1.0)),
                "price": price(if buy { ask } else { bid }),
                "product_id": "BTC-USD",
                "sequence": trade_sequence,
                "time": time,
            })]);
        } else {
            trade_steps.push(Vec::new());
        }
    }
    (l2_steps, trade_steps)
}

#[test]
#[ignore = "benchmark"]
fn coinbase_recorder_latency() {
    let (l2_steps, trade_steps) = stream(7);
    let sent: usize = l2_steps.iter().map(Vec::len).sum::<usize>()
        + trade_steps.iter().map(Vec::len).sum::<usize>();
    let runtime = crate::latency_bench::bench_runtime();
    let (nats_url, latencies) = fake_nats();
    // Two subscribes on Advanced Trade: level2, heartbeats.
    let (l2_socket, l2_sends) = runtime.block_on(paced_socket(2, l2_steps));
    // One subscribe on Exchange: matches + heartbeat.
    let (exchange_socket, exchange_sends) = runtime.block_on(paced_socket(1, trade_steps));
    with_recorder_env(
        &runtime,
        "coinbase_latency_bench",
        &["BTC-USD"],
        &[
            ("COINBASE_WS_URL", Some(l2_socket.as_str())),
            ("COINBASE_EXCHANGE_WS_URL", Some(exchange_socket.as_str())),
        ]
        .into_iter()
        .chain(bench_vars(&nats_url))
        .collect::<Vec<_>>(),
        |_| {
            // The socket closes once the stream is sent, which ends the
            // recorder with an error.
            let _ = run_until_done(&runtime, run_from_env);
        },
    );
    let mut merged_sends = l2_sends.lock().unwrap().clone();
    merged_sends.extend(exchange_sends.lock().unwrap().iter().copied());
    merged_sends.sort_unstable();
    let sends = std::sync::Arc::new(std::sync::Mutex::new(merged_sends));
    report(sent, &latencies, Some(&sends));
}
