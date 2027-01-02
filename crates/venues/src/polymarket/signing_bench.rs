//! Microbenchmarks for Polymarket L2 HMAC, EIP-55 checksum, decimal uint256,
//! L1 ClobAuth, and V2/V3 order signing.
//! Run with:
//! `cargo test -p monte-venues --release --lib polymarket::signing_bench -- --ignored --nocapture`

use super::signing::{
    OrderSide, POLYGON_CHAIN_ID, PolymarketApiCredentials, PolymarketSignatureType,
    PolymarketSigner, UnsignedOrderV2, checksum_address, decimal_u256_to_word, l2_headers,
    l2_hmac_signature,
};
use std::hint::black_box;
use std::time::{Duration, Instant};

const TEST_PRIVATE_KEY: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
const SECRET: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const TOKEN_ID: &str =
    "680365523289402212777539161929193033256950430613224179496882687630311948288";

fn bench_op<R>(name: &str, mut f: impl FnMut() -> R) {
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
    println!(
        "{name:<32} | n={n:>5} | min={:>7.1} p50={:>7.1} p90={:>7.1} p99={:>7.1} mean={mean:>7.1} ns ({:>6.2} M/s)",
        samples[0],
        pct(0.50),
        pct(0.90),
        pct(0.99),
        1e3 / mean,
    );
}

#[test]
#[ignore = "benchmark"]
fn bench_polymarket_signing() {
    let creds = PolymarketApiCredentials::new(
        "00000000-0000-0000-0000-000000000000".to_owned(),
        SECRET.to_owned(),
        "super-secret-passphrase".to_owned(),
    )
    .unwrap();
    let signer = PolymarketSigner::new(
        TEST_PRIVATE_KEY,
        None,
        PolymarketSignatureType::Eoa,
        POLYGON_CHAIN_ID,
    )
    .unwrap();
    let addr = signer.signer_address();
    let cached_checksum = signer.checksum_signer_address().to_owned();
    let poly_signer = PolymarketSigner::new(
        TEST_PRIVATE_KEY,
        Some("0x1111111111111111111111111111111111111111"),
        PolymarketSignatureType::Poly1271,
        POLYGON_CHAIN_ID,
    )
    .unwrap();
    let order = UnsignedOrderV2 {
        salt: 123456789,
        maker: signer.funder_address(),
        signer: signer.order_signer_address(),
        token_id: TOKEN_ID.to_owned(),
        maker_amount: 5_000_000,
        taker_amount: 10_000_000,
        side: OrderSide::Buy,
        signature_type: PolymarketSignatureType::Eoa,
        timestamp_ms: 1_796_977_860_000,
        metadata: [0u8; 32],
        builder: [0u8; 32],
        expiration: 0,
    };
    let order_poly = UnsignedOrderV2 {
        maker: poly_signer.funder_address(),
        signer: poly_signer.order_signer_address(),
        signature_type: PolymarketSignatureType::Poly1271,
        ..order.clone()
    };
    let post_order_body = r#"{"order":{"salt":123456789,"maker":"0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266","signer":"0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266","tokenId":"680365523289402212777539161929193033256950430613224179496882687630311948288","makerAmount":"5000000","takerAmount":"10000000","side":"BUY","expiration":"0","signatureType":0,"timestamp":"1796977860000","metadata":"0x0000000000000000000000000000000000000000000000000000000000000000","builder":"0x0000000000000000000000000000000000000000000000000000000000000000","signature":"0xf62319a987514da40e57e2f4d7529f7bac38f0355bd88bb5adbb3768d80de6c1682518e0af677d5260366425f4361e7b70c25ae232aff0ab2331e2b164a1aedc1b"},"orderType":"GTC","owner":"00000000-0000-0000-0000-000000000000"}"#;
    let body_with_quotes = "{'order':{'salt':123456789,'side':'BUY'}}";

    bench_op("l2_headers_public_post_order", || {
        l2_headers(
            &addr,
            &creds,
            1_796_977_860,
            "POST",
            "/order",
            post_order_body,
        )
        .unwrap()
    });
    bench_op("l2_headers_cached_post_order", || {
        creds.l2_headers(
            &cached_checksum,
            1_796_977_860,
            "POST",
            "/order",
            post_order_body,
        )
    });
    bench_op("l2_hmac_signature_cached_post", || {
        creds.l2_hmac_signature(1_796_977_860, "POST", "/order", post_order_body)
    });
    bench_op("l2_hmac_signature_cold", || {
        l2_hmac_signature(SECRET, 1_796_977_860, "POST", "/order", post_order_body).unwrap()
    });
    bench_op("l2_hmac_signature_quotes", || {
        l2_hmac_signature(SECRET, 1_796_977_860, "POST", "/order", body_with_quotes).unwrap()
    });
    bench_op("decimal_u256_to_word_77d", || {
        decimal_u256_to_word(TOKEN_ID).unwrap()
    });
    bench_op("checksum_address", || checksum_address(&addr));
    bench_op("sign_clob_auth", || {
        signer.sign_clob_auth(10_000_000, 23).unwrap()
    });
    bench_op("sign_order_v2_eoa", || {
        signer.sign_order_v2(&order, false, false).unwrap()
    });
    bench_op("sign_order_v2_poly1271", || {
        poly_signer
            .sign_order_v2(&order_poly, false, false)
            .unwrap()
    });
}
