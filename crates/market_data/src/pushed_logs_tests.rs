use super::*;

/// A deposit transaction from Base mainnet, and the hash Base gives it.
const RAW_TX: &str = "0x7ef877a0195875c3eed66974a76eaed3aa57347a360157982f69aee340eb4b0b01f589c394deaddeaddeaddeaddeaddeaddeaddeaddead00019442000000000000000000000000000000000000308080830f424080a486bdf3940000000000000000000000000000000000000000000000000000000000000258";
const TX_HASH: &str = "0x674ffb75d02c76e58202b0144e075fbd8aa1f8a9cc08e6ef8cf6d6584acfff08";
const POOL: &str = "0xd0b53d9277642d899df5c87a3966a349a798f224";
const OTHER: &str = "0x00000000000000000000000000000000000000aa";

/// Parse `result` as a frame of subscription `0x1` and apply it.
fn push(cache: &mut Cache, received: bool, result: JsonValue) {
    let text = json!({"jsonrpc": "2.0", "method": "eth_subscription",
        "params": {"subscription": "0x1", "result": result}})
    .to_string();
    let parse = match received {
        true => parse_received,
        false => parse_state_update,
    };
    cache.apply(received, parse(&text, "0x1").unwrap().expect("our subscription"));
}

fn received(number: u64, hash: &str, transactions: &[&str]) -> JsonValue {
    json!({"executionPayload": {"payloadInner": {
        "blockNumber": format!("0x{number:x}"),
        "blockHash": hash,
        "timestamp": "0x6b1b2c29",
        "transactions": transactions,
    }}})
}

fn executed(number: u64, hash: &str, logs: JsonValue) -> JsonValue {
    json!({
        "type": "blockExecuted",
        "block": {"number": format!("0x{number:x}"), "hash": hash},
        "logs": logs,
    })
}

fn swap_log(address: &str, transaction_index: u64, log_index: u64) -> JsonValue {
    json!({
        "transactionIndex": format!("0x{transaction_index:x}"),
        "logIndex": format!("0x{log_index:x}"),
        "address": address,
        "topics": ["0xc42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67"],
        "data": "0x",
    })
}

fn proposed(number: u64, hash: &str) -> ProposedBlock {
    ProposedBlock {
        number,
        hash: hash.to_owned(),
        parent_hash: "0x00".to_owned(),
        timestamp_ns: 0,
        logs_bloom: None,
    }
}

fn cache_at_block_10() -> Cache {
    let mut cache = Cache::default();
    push(&mut cache, true, received(10, "0x0a", &[RAW_TX]));
    push(&mut cache, false, executed(10, "0x0a", json!([])));
    cache
}

#[test]
fn logs_get_their_transaction_hash_from_the_received_raw_transaction() {
    let mut cache = cache_at_block_10();
    push(&mut cache, true, received(11, "0x0B", &["0x00", RAW_TX]));
    let logs = json!([swap_log(POOL, 1, 7), swap_log(OTHER, 0, 3)]);
    push(&mut cache, false, executed(11, "0x0b", logs));

    let filters = [json!({"address": [POOL]})];
    let Lookup::Ready(logs) = cache.lookup(Instant::now(), &proposed(11, "0x0B"), &filters) else {
        panic!("block 11 has both items");
    };
    assert_eq!(logs.len(), 1, "only the venue's pool's logs");
    assert_eq!(logs[0].transaction_hash, TX_HASH);
    assert_eq!(logs[0].log_index, "0x7");
    assert_eq!(logs[0].block_number, "0xb");
}

/// Blocks execute in order, so waiting for a block passed without a report
/// would only put the channel behind.
#[test]
fn a_block_passed_without_a_report_uses_receipts_at_once() {
    let mut cache = cache_at_block_10();
    push(&mut cache, true, received(11, "0x0b", &[RAW_TX]));
    let filters = [json!({"address": [POOL]})];
    assert!(matches!(
        cache.lookup(Instant::now(), &proposed(11, "0x0b"), &filters),
        Lookup::Wait
    ));
    push(&mut cache, true, received(12, "0x0c", &[RAW_TX]));
    push(&mut cache, false, executed(12, "0x0c", json!([])));
    assert!(matches!(
        cache.lookup(Instant::now(), &proposed(11, "0x0b"), &filters),
        Lookup::Receipts(None)
    ));
}
