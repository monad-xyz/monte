//! Microbenchmarks for Polymarket WebSocket market-channel frame parsing.
//! Run with:
//! `cargo test -p monte-market-data --release --lib polymarket::parse_bench -- --ignored --nocapture`

use super::parse::{dispatch_message, parse_message};
use std::hint::black_box;
use std::time::{Duration, Instant};

const UP_TOKEN: &str =
    "680365523289402212777539161929193033256950430613224179496882687630311948288";
const DOWN_TOKEN: &str =
    "21742633143463906290569050155826241533067272736897614950488156847949938836455";
const THIRD_TOKEN: &str =
    "52114319501245615582678957275107144677035339652637600124561558267891938836419";
const CONDITION_ID: &str = "0x018112bfd6461a09ff4f3866d0c2cd2383000000000000000000000000000000";

fn build_book(token_id: &str, hash: &str, offset: f64, levels: usize) -> String {
    let mut bids = String::new();
    let mut asks = String::new();
    for i in 0..levels {
        if i > 0 {
            bids.push(',');
            asks.push(',');
        }
        let bp = 0.50 - offset - 0.01 * i as f64;
        let ap = 0.51 + offset + 0.01 * i as f64;
        let sz = 100.0 + (i as f64) * 25.5;
        bids.push_str(&format!(r#"{{"price":"{bp:.2}","size":"{sz:.2}"}}"#));
        asks.push_str(&format!(r#"{{"price":"{ap:.2}","size":"{sz:.2}"}}"#));
    }
    format!(
        r#"{{"event_type":"book","market":"{CONDITION_ID}","asset_id":"{token_id}","timestamp":"1796974830866","hash":"{hash}","epoch":"epoch-2026-12-11","seq":42,"tick_size":"0.01","bids":[{bids}],"asks":[{asks}]}}"#
    )
}

fn measure<R>(mut f: impl FnMut() -> R) -> (usize, f64, f64, f64, f64, f64) {
    let t0 = Instant::now();
    for _ in 0..200 {
        black_box(f());
    }
    let probe_ns = (t0.elapsed().as_nanos() / 200).max(1) as u64;
    let batch_inner = (25_000 / probe_ns).clamp(1, 5_000) as u32;

    let warmup_end = Instant::now() + Duration::from_millis(50);
    while Instant::now() < warmup_end {
        for _ in 0..batch_inner {
            black_box(f());
        }
    }

    let mut samples = Vec::with_capacity(4096);
    let deadline = Instant::now() + Duration::from_millis(300);
    while samples.len() < 500 || Instant::now() < deadline {
        let start = Instant::now();
        for _ in 0..batch_inner {
            let out = f();
            black_box(&out);
            drop(out);
        }
        samples.push(start.elapsed().as_nanos() as f64 / batch_inner as f64);
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let n = samples.len();
    let pct = |p: f64| samples[((n as f64 * p) as usize).min(n - 1)];
    let mean = samples.iter().sum::<f64>() / n as f64;
    (n, samples[0], pct(0.50), pct(0.90), pct(0.99), mean)
}

fn bench_frame(name: &str, frame: &str) {
    let (n, min, p50, p90, p99, mean) = measure(|| parse_message(frame).unwrap().len());
    println!(
        "{name:<28} ({:>4}B) | n={n:>5} | min={:>7.1} p50={:>7.1} p90={:>7.1} p99={:>7.1} mean={mean:>7.1} ns ({:>6.2} M/s)",
        frame.len(),
        min,
        p50,
        p90,
        p99,
        1e3 / mean,
    );
}

fn build_bench_frames() -> [(&'static str, String); 7] {
    let book_20lvl_single = build_book(UP_TOKEN, "", 0.0, 20);
    let book_20lvl_array = format!(
        "[{},{}]",
        build_book(UP_TOKEN, "", 0.0, 20),
        build_book(DOWN_TOKEN, "", 0.05, 20),
    );
    let price_change_6_cross_asset = format!(
        r#"{{"event_type":"price_change","market":"{CONDITION_ID}","timestamp":"1796974838017","price_changes":[{{"asset_id":"{UP_TOKEN}","price":"0.49","size":"120.5","side":"BUY","hash":"","epoch":"epoch-2026-12-11","seq":101,"best_bid":"0.49","best_ask":"0.51"}},{{"asset_id":"{DOWN_TOKEN}","price":"0.49","size":"80.25","side":"SELL","hash":"","epoch":"epoch-2026-12-11","seq":101,"best_bid":"0.48","best_ask":"0.50"}},{{"asset_id":"{UP_TOKEN}","price":"0.50","size":"0","side":"SELL","hash":"","epoch":"epoch-2026-12-11","seq":102,"best_bid":"0.49","best_ask":"0.52"}},{{"asset_id":"{DOWN_TOKEN}","price":"0.50","size":"250.0","side":"BUY","hash":"","epoch":"epoch-2026-12-11","seq":102,"best_bid":"0.49","best_ask":"0.50"}},{{"asset_id":"{THIRD_TOKEN}","price":"0.25","size":"500.0","side":"BUY","hash":"","epoch":"epoch-2026-12-11","seq":103,"best_bid":"0.25","best_ask":"0.26"}},{{"asset_id":"{THIRD_TOKEN}","price":"0.26","size":"310.75","side":"SELL","hash":"","epoch":"epoch-2026-12-11","seq":104,"best_bid":"0.25","best_ask":"0.27"}}]}}"#
    );
    let price_change_2_sibling = format!(
        r#"{{"event_type":"price_change","market":"{CONDITION_ID}","timestamp":"1796974838017","price_changes":[{{"asset_id":"{UP_TOKEN}","price":"0.49","size":"120.5","side":"BUY","hash":"","epoch":"epoch-2026-12-11","seq":101,"best_bid":"0.49","best_ask":"0.51"}},{{"asset_id":"{DOWN_TOKEN}","price":"0.50","size":"80.25","side":"SELL","hash":"","epoch":"epoch-2026-12-11","seq":101,"best_bid":"0.48","best_ask":"0.50"}}]}}"#
    );
    let last_trade_price = format!(
        r#"{{"event_type":"last_trade_price","market":"{CONDITION_ID}","asset_id":"{UP_TOKEN}","price":"0.50","size":"76.923077","fee_rate_bps":"0","side":"BUY","timestamp":"1796974853183","transaction_hash":"0xe277a9d5a1b2c3d4e5f60718293a4b5c"}}"#
    );
    let best_bid_ask_ignored = format!(
        r#"{{"event_type":"best_bid_ask","market":"{CONDITION_ID}","asset_id":"{UP_TOKEN}","best_bid":"0.49","best_ask":"0.51","spread":"0.02","meta":{{"n":null,"ok":true,"off":false}},"timestamp":"1796974853164"}}"#
    );
    [
        ("book_20lvl_single", book_20lvl_single),
        ("book_20lvl_array", book_20lvl_array),
        ("price_change_6_cross_asset", price_change_6_cross_asset),
        ("price_change_2_sibling", price_change_2_sibling),
        ("last_trade_price", last_trade_price),
        ("best_bid_ask_ignored", best_bid_ask_ignored),
        ("pong_keepalive", "PONG".to_owned()),
    ]
}

#[test]
#[ignore = "benchmark"]
fn bench_polymarket_parse() {
    for (name, frame) in build_bench_frames() {
        bench_frame(name, &frame);
    }
}

#[test]
#[ignore = "benchmark"]
fn bench_polymarket_dispatch() {
    for (name, frame) in build_bench_frames() {
        let (n, min, p50, p90, p99, mean) = measure(|| {
            let mut count = 0usize;
            dispatch_message(&frame, |_| {
                count += 1;
                Ok(())
            })
            .unwrap();
            count
        });
        println!(
            "{name:<28} ({:>4}B) | n={n:>5} | min={min:>7.1} p50={p50:>7.1} p90={p90:>7.1} p99={p99:>7.1} mean={mean:>7.1} ns ({:>6.2} M/s)",
            frame.len(),
            1e3 / mean,
        );
    }
}
