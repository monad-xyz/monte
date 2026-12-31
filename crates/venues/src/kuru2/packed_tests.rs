use super::*;
use sha3::{Digest, Keccak256};

fn topic(signature: &str) -> String {
    format!("0x{}", hex::encode(Keccak256::digest(signature.as_bytes())))
}

fn data(hex_data: &str) -> Vec<u8> {
    hex::decode(hex_data.trim_start_matches("0x")).unwrap()
}

#[test]
fn topics_are_the_keccak_of_the_event_signatures() {
    assert_eq!(
        topic("BookUpdatesPacked(uint40,address,bytes32,bytes)"),
        BOOK_UPDATES_PACKED_TOPIC0
    );
    assert_eq!(
        topic("TradesPacked(uint40,address,bytes32,uint24,address,uint24,bytes)"),
        TRADES_PACKED_TOPIC0
    );
    assert_eq!(
        topic("PassiveBandUpdated(uint32,uint128,uint128,uint128)"),
        PASSIVE_BAND_UPDATED_TOPIC0
    );
}

/// MON/USDC block 114825862, tx 0xc7267cdc…: account 4 cancels slot 56,
/// and a packed replace moves slot 55 to a new price as operation 6.
#[test]
fn decodes_a_mainnet_book_updates_log() {
    let updates = decode_book_updates(&data(
        "0xfb579916cb8da5b019b857f4b507d6ff4c0996008935791211c8773a276134cb\
         0000000000000000000000000000000000000000000000000000000000000040\
         0000000000000000000000000000000000000000000000000000000000000075\
         00000000043800001f70d400000000000008d3f172ad120000000000060cf500\
         0000000000000000000000043700001f790800000000000008d1a4697c8a0000\
         000000060cf6000000000000000000000000043784001f752000000000000008\
         d2bcc1742e0000000000060d0e06000000000003e80000000000000000000000",
    ))
    .unwrap();
    assert_eq!(updates.records.len(), 3);
    assert_eq!(
        hex::encode(updates.client_order_id),
        "fb579916cb8da5b019b857f4b507d6ff4c0996008935791211c8773a276134cb"
    );
    let delete = updates.records[0];
    assert_eq!(
        delete,
        BookRecord {
            user_id: 4,
            slot_idx: 56,
            is_buy: false,
            kind: BookRecordKind::Delete,
            outcome: Outcome::None,
            price: 2_060_500,
            size: 9_706_381_946_130,
            order_id: 396_533,
            operation_index: 0,
            min_size_after_block: 0,
            maker_fee_pps: 0,
        }
    );
    let live = updates.records[2];
    assert_eq!(live.kind, BookRecordKind::Live);
    assert_eq!(live.outcome, Outcome::Rested);
    assert_eq!((live.user_id, live.slot_idx), (4, 55));
    assert_eq!(live.price, 2_061_600);
    assert_eq!(live.size, 9_701_202_949_166);
    assert_eq!(live.order_id, 396_558);
    assert_eq!(live.operation_index, 6);
    assert_eq!(live.maker_fee_pps, 1_000);
}

/// MON/USDC block 114739553, tx 0x6955e72a…: a taker sells through two bids;
/// the second fill ends the match with outcome FILLED for a native order.
#[test]
fn decodes_a_mainnet_trades_log() {
    let trades = decode_trades(&data(
        "0xb041720fc700e94a28dde29f6f7f1c34d7b6c841d8082a1a3a7a1b7c6ae7cd57\
         00000000000000000000000000000000000000000000000000000000000007d0\
         0000000000000000000000000000000000000000000000000000000000000000\
         0000000000000000000000000000000000000000000000000000000000000000\
         00000000000000000000000000000000000000000000000000000000000000a0\
         0000000000000000000000000000000000000000000000000000000000000080\
         00000000140001001fc6600000000000000497cb74c400000000000004b8b200\
         0000000000000000000000000003e80000000000000000000000000000000821\
         00000000043d0d001fc2dc000000000000002e10419495000000000004b8d100\
         000000000000088f145134ff0003e8ff00000000000000000000000000000822",
    ))
    .unwrap();
    assert_eq!(trades.effective_taker_fee_pps, 2_000);
    assert_eq!(trades.builder, [0; 20]);
    assert_eq!(trades.builder_fee_pps, 0);
    assert_eq!(
        trades.records,
        vec![
            TradeRecord {
                user_id: 20,
                slot_idx: 0,
                maker_is_buy: true,
                passive: false,
                match_end: false,
                outcome: Outcome::None,
                price: 2_082_400,
                fill_size: 5_050_000_000_000,
                order_id: 309_426,
                operation_index: 0,
                updated_size: 0,
                maker_fee_pps: 1_000,
                replacement_slot: 0,
                trade_id: 2_081,
            },
            TradeRecord {
                user_id: 4,
                slot_idx: 61,
                maker_is_buy: true,
                passive: false,
                match_end: true,
                outcome: Outcome::Filled,
                price: 2_081_500,
                fill_size: 197_841_228_949,
                order_id: 309_457,
                operation_index: 0,
                updated_size: 9_410_614_211_839,
                maker_fee_pps: 1_000,
                replacement_slot: NATIVE_ORDER_SLOT,
                trade_id: 2_082,
            },
        ]
    );
}

#[test]
fn a_zero_user_non_live_record_is_a_sentinel() {
    // POST_ONLY_NOT_PLACED (6) on a native order: flags = 6 << 1.
    // Bits 215:208 are byte 5 (the slot), 207:200 byte 6 (the flags).
    let mut header = [0u8; 32];
    header[5] = NATIVE_ORDER_SLOT;
    header[6] = 6 << 1;
    let mut payload = header.to_vec();
    payload.extend_from_slice(&[0; 7]);
    let mut abi = vec![0u8; 32];
    abi.extend_from_slice(&{
        let mut word = [0u8; 32];
        word[31] = 0x40;
        word
    });
    abi.extend_from_slice(&{
        let mut word = [0u8; 32];
        word[31] = payload.len() as u8;
        word
    });
    abi.extend_from_slice(&payload);
    abi.resize(abi.len().div_ceil(32) * 32, 0);
    let record = decode_book_updates(&abi).unwrap().records[0];
    assert_eq!(record.kind, BookRecordKind::Sentinel);
    assert_eq!(record.outcome, Outcome::PostOnlyNotPlaced);
    assert_eq!(record.slot_idx, NATIVE_ORDER_SLOT);
    assert_eq!(record.outcome.code(), 6);
}

#[test]
fn rejects_a_payload_that_is_not_whole_records() {
    let mut abi = vec![0u8; 32];
    abi.extend_from_slice(&{
        let mut word = [0u8; 32];
        word[31] = 0x40;
        word
    });
    abi.extend_from_slice(&{
        let mut word = [0u8; 32];
        word[31] = 38;
        word
    });
    abi.extend_from_slice(&[0u8; 64]);
    assert!(decode_book_updates(&abi).is_err());
}

#[test]
fn decodes_a_passive_band_update() {
    let mut low = [0u8; 32];
    low[28..].copy_from_slice(&2_060_000u32.to_be_bytes());
    let mut abi = Vec::new();
    for value in [5u128, 7, 11] {
        let mut word = [0u8; 32];
        word[16..].copy_from_slice(&value.to_be_bytes());
        abi.extend_from_slice(&word);
    }
    assert_eq!(
        decode_passive_band(&low, &abi).unwrap(),
        PassiveBand {
            low_price: 2_060_000,
            base_at_high: 5,
            quote_at_low: 7,
            total_shares: 11,
        }
    );
}

#[test]
fn rejects_overflowing_abi_offset_and_length_without_panicking() {
    // Offset near u64::MAX would overflow `offset + 32`.
    let mut bad_offset = vec![0u8; 32];
    let mut max_word = [0u8; 32];
    max_word[24..].copy_from_slice(&(u64::MAX - 8).to_be_bytes());
    bad_offset.extend_from_slice(&max_word);
    assert!(decode_book_updates(&bad_offset).is_err());

    // Valid offset (0x40) with length near u64::MAX would overflow `offset + 32 + length`.
    let mut bad_length = vec![0u8; 32];
    let mut offset_word = [0u8; 32];
    offset_word[31] = 0x40;
    bad_length.extend_from_slice(&offset_word);
    bad_length.extend_from_slice(&max_word);
    assert!(decode_book_updates(&bad_length).is_err());
}
