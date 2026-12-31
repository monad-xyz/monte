//! Ethereum 2048-bit `logsBloom` membership and receipt-bloom verification.
//!
//! Behind a load-balanced RPC, a node that has not executed a block yet can
//! answer `eth_getLogs` by block hash with `[]` even for blocks behind another
//! node's reported head. Before trusting `[]`, polling tests the header's
//! `logsBloom` for the filter's contract address and topics; if the bloom may
//! match, polling fetches `eth_getBlockReceipts` and requires the receipts'
//! blooms to reproduce the header's `logsBloom` before trusting the result.

use super::{LogTopics, Result, error, string};
use crate::evm::hex::{decode_hex_data, parse_contract_address};
use serde_json::Value;
use sha3::{Digest, Keccak256};

pub(super) type Bloom = [u8; 256];

/// Parse a 256-byte hex `logsBloom` field (`0x` + 512 hex characters).
pub(super) fn parse_bloom(hex_bloom: &str) -> Result<Bloom> {
    let raw = hex_bloom
        .strip_prefix("0x")
        .or_else(|| hex_bloom.strip_prefix("0X"))
        .unwrap_or(hex_bloom);
    let bytes = hex::decode(raw).map_err(|_| error(format!("invalid logsBloom {hex_bloom}")))?;
    bytes
        .try_into()
        .map_err(|bytes: Vec<u8>| error(format!("logsBloom is {} bytes, not 256", bytes.len())))
}

/// Set the three Ethereum `logsBloom` bits for `item` (a 20-byte address or
/// 32-byte topic).
#[cfg(test)]
pub(super) fn bloom_insert(bloom: &mut Bloom, item: &[u8]) {
    let hash = Keccak256::digest(item);
    for i in [0usize, 2, 4] {
        let bit = (((hash[i] as u16) << 8) | (hash[i + 1] as u16)) & 0x07ff;
        bloom[255 - (bit as usize / 8)] |= 1u8 << (bit % 8);
    }
}

/// Whether all three Ethereum `logsBloom` bits for `item` are set in `bloom`.
pub(super) fn bloom_contains(bloom: &Bloom, item: &[u8]) -> bool {
    let hash = Keccak256::digest(item);
    for i in [0usize, 2, 4] {
        let bit = (((hash[i] as u16) << 8) | (hash[i + 1] as u16)) & 0x07ff;
        if (bloom[255 - (bit as usize / 8)] & (1u8 << (bit % 8))) == 0 {
            return false;
        }
    }
    true
}

/// Whether a block with `header_bloom` may contain a log matching `log_address`
/// and `topics`. Zero false negatives: returning `false` proves no log in the
/// block can match the filter.
pub(super) fn bloom_may_match(header_bloom: &Bloom, log_address: &str, topics: &LogTopics) -> bool {
    let Ok(address) = parse_contract_address(log_address) else {
        return true;
    };
    if !bloom_contains(header_bloom, &address) {
        return false;
    }
    topics.0.iter().all(|values| {
        values.is_empty()
            || values.iter().any(|topic| match decode_hex_data(topic) {
                Ok(bytes) => bloom_contains(header_bloom, &bytes),
                Err(_) => true,
            })
    })
}

/// Verify that `block_receipts` (the JSON result of `eth_getBlockReceipts`)
/// reproduces `header_bloom` and belongs to `block_hash`, returning the logs
/// that satisfy `matches_filter` (including `removed: true` logs so venue
/// decoders detect reorgs identically to `eth_getLogs`).
///
/// Returns `Ok(None)` when the RPC returned `null` (node does not have the
/// block yet) or when the receipts' combined blooms do not equal `header_bloom`
/// (partial/stale receipts); the caller should retry.
pub(super) fn extract_verified_logs(
    venue: &str,
    block_hash: &str,
    header_bloom: &Bloom,
    block_receipts: &Value,
    matches_filter: impl Fn(&Value) -> bool,
) -> Result<Option<Vec<Value>>> {
    if block_receipts.is_null() {
        return Ok(None);
    }
    let receipts = block_receipts
        .as_array()
        .ok_or_else(|| error(format!("invalid {venue} block receipts result")))?;
    let mut combined = [0u8; 256];
    let mut matching = Vec::new();
    for receipt in receipts {
        if !string(receipt, "blockHash")?.eq_ignore_ascii_case(block_hash) {
            return Err(error(format!("{venue} block receipt hash mismatch")));
        }
        let receipt_bloom = parse_bloom(string(receipt, "logsBloom")?)?;
        for (byte, other) in combined.iter_mut().zip(receipt_bloom) {
            *byte |= other;
        }
        let logs = receipt["logs"]
            .as_array()
            .ok_or_else(|| error(format!("invalid {venue} block receipt logs")))?;
        for log in logs {
            if matches_filter(log) {
                matching.push(log.clone());
            }
        }
    }
    if combined != *header_bloom {
        return Ok(None);
    }
    Ok(Some(matching))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ADDR: &str = "0x508254c838B2e936B0631440c5C6E3AB3a4a98BD";
    const TOPIC_A: &str = "0x00000000000000000000000000000000000000000000000000000000000000a1";
    const TOPIC_B: &str = "0x00000000000000000000000000000000000000000000000000000000000000b2";
    const TOPIC_C: &str = "0x00000000000000000000000000000000000000000000000000000000000000c3";

    #[test]
    fn bloom_bit_positions_match_ethereum_yellow_paper_vector() {
        // Independent Yellow Paper Eq. (24-27) vector for b"":
        // Keccak256(b"") = 0xc5d2460186f7...
        // bit 0 = 0xc5d2 & 0x07ff = 1490 -> byte 255 - 186 = 69, mask 1 << 2 = 0x04
        // bit 1 = 0x4601 & 0x07ff = 1537 -> byte 255 - 192 = 63, mask 1 << 1 = 0x02
        // bit 2 = 0x86f7 & 0x07ff = 1783 -> byte 255 - 222 = 33, mask 1 << 7 = 0x80
        let mut expected = [0u8; 256];
        expected[69] = 0x04;
        expected[63] = 0x02;
        expected[33] = 0x80;

        assert!(bloom_contains(&expected, b""));

        let mut inserted = [0u8; 256];
        bloom_insert(&mut inserted, b"");
        assert_eq!(inserted, expected);

        // Clearing any single bit must fail membership.
        for idx in [69usize, 63, 33] {
            let mut missing = expected;
            missing[idx] = 0;
            assert!(!bloom_contains(&missing, b""));
        }
    }

    #[test]
    fn empty_bloom_matches_nothing() {
        let bloom = [0u8; 256];
        let topics = LogTopics(vec![vec![TOPIC_A.into()]]);
        assert!(!bloom_may_match(&bloom, ADDR, &topics));
        assert!(!bloom_may_match(&bloom, ADDR, &LogTopics(vec![])));
    }

    #[test]
    fn bloom_matches_address_and_topic_positions_with_or_and_wildcards() {
        let mut bloom = [0u8; 256];
        bloom_insert(&mut bloom, &parse_contract_address(ADDR).unwrap());
        bloom_insert(&mut bloom, &decode_hex_data(TOPIC_B).unwrap());
        bloom_insert(&mut bloom, &decode_hex_data(TOPIC_C).unwrap());

        // Address + (TOPIC_A | TOPIC_B) + wildcard + TOPIC_C -> matches.
        let matching = LogTopics(vec![
            vec![TOPIC_A.into(), TOPIC_B.into()],
            vec![],
            vec![TOPIC_C.into()],
        ]);
        assert!(bloom_may_match(&bloom, ADDR, &matching));

        // Missing required topic -> does not match.
        let missing_topic = LogTopics(vec![vec![TOPIC_A.into()], vec![TOPIC_C.into()]]);
        assert!(!bloom_may_match(&bloom, ADDR, &missing_topic));

        // Different address -> does not match.
        assert!(!bloom_may_match(
            &bloom,
            "0x1111111111111111111111111111111111111111",
            &matching
        ));
    }

    #[test]
    fn parse_bloom_rejects_wrong_length_or_bad_hex() {
        assert!(parse_bloom("0x1234").is_err());
        assert!(parse_bloom("0xzzzz").is_err());
        let valid = format!("0x{}", "00".repeat(256));
        assert_eq!(parse_bloom(&valid).unwrap(), [0u8; 256]);
    }

    #[test]
    fn extract_verified_logs_validates_receipts_and_forwards_removed_logs() {
        let mut bloom = [0u8; 256];
        bloom_insert(&mut bloom, &parse_contract_address(ADDR).unwrap());
        let bloom_hex = format!("0x{}", hex::encode(bloom));
        let empty_hex = format!("0x{}", "00".repeat(256));
        let hash = "0x000000000000000000000000000000000000000000000000000000000000b00a";

        // Null -> Ok(None) (retry).
        assert!(
            extract_verified_logs("Test", hash, &bloom, &Value::Null, |_| true)
                .unwrap()
                .is_none()
        );
        // Non-array -> Err.
        assert!(extract_verified_logs("Test", hash, &bloom, &json!({}), |_| true).is_err());
        // Missing blockHash -> Err.
        assert!(
            extract_verified_logs(
                "Test",
                hash,
                &bloom,
                &json!([{"logsBloom": bloom_hex, "logs": []}]),
                |_| true
            )
            .is_err()
        );
        // Mismatched blockHash -> Err.
        assert!(
            extract_verified_logs(
                "Test",
                hash,
                &bloom,
                &json!([{"blockHash": "0xdead", "logsBloom": bloom_hex, "logs": []}]),
                |_| true
            )
            .is_err()
        );
        // Missing logsBloom or non-array logs -> Err.
        assert!(
            extract_verified_logs(
                "Test",
                hash,
                &bloom,
                &json!([{"blockHash": hash, "logs": []}]),
                |_| true
            )
            .is_err()
        );
        assert!(
            extract_verified_logs(
                "Test",
                hash,
                &bloom,
                &json!([{"blockHash": hash, "logsBloom": bloom_hex, "logs": null}]),
                |_| true
            )
            .is_err()
        );
        // Empty receipts against non-empty header_bloom -> Ok(None) (retry).
        assert!(
            extract_verified_logs("Test", hash, &bloom, &json!([]), |_| true)
                .unwrap()
                .is_none()
        );
        // Partial bloom -> Ok(None) (retry).
        assert!(
            extract_verified_logs(
                "Test",
                hash,
                &bloom,
                &json!([{"blockHash": hash, "logsBloom": empty_hex, "logs": []}]),
                |_| true
            )
            .unwrap()
            .is_none()
        );
        // Matching `removed: true` log is forwarded so venue decoders fail on reorg.
        let removed_log = json!({"address": ADDR, "removed": true});
        let extracted = extract_verified_logs(
            "Test",
            hash,
            &bloom,
            &json!([{"blockHash": hash, "logsBloom": bloom_hex, "logs": [removed_log]}]),
            |log| log["address"].as_str() == Some(ADDR),
        )
        .unwrap()
        .unwrap();
        assert_eq!(extracted.len(), 1);
        assert_eq!(extracted[0]["removed"], true);
    }
}
