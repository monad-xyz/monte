use super::*;

const SUB: &str = "0xabc";

fn received_block(number: u64, hash: &str, parent: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "eth_subscription",
        "params": {
            "subscription": SUB,
            "result": {
                "executionPayload": {
                    "payloadInner": {
                        "blockNumber": format!("0x{number:x}"),
                        "blockHash": hash,
                        "parentHash": parent,
                        "timestamp": "0x6b1b2c29",
                        "logsBloom": "0x00",
                        "transactions": []
                    },
                    "withdrawals": []
                }
            }
        }
    })
    .to_string()
}

#[test]
fn a_received_block_nested_in_its_payload_becomes_a_proposal() {
    let head = parse_head(
        &received_block(68_762_401, "0xaa", "0x99"),
        SUB,
        BlockSubscription::ReceivedBlocks,
    )
    .unwrap()
    .expect("a head");
    assert_eq!(
        (head.number, head.hash.as_str(), head.parent_hash.as_str()),
        (68_762_401, "0xaa", "0x99")
    );
}
