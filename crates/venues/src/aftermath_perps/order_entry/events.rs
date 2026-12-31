//! The events that answer an order request, decoded from BCS.
//!
//! `PostedOrder` is the ack of a resting order and carries its venue order
//! ID; `CanceledOrder` is the ack of a cancel; `FilledMakerOrders` lists the
//! resting orders an incoming order met, including those it removed without
//! trading (an expired order, or one of the taker's own account: see
//! [`super::adapter`] on self-matching). The layouts are the `events`
//! module's structs as published on mainnet; `ifixed_to_f64` and the order-ID
//! bit-packing helpers in [`super::ids`] are shared with
//! `crates/market_data/src/aftermath_perps/`.

use crate::sui::exec::bcs;
use serde::Deserialize;

/// An order's remaining size now rests on the book.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct PostedOrder {
    /// The market: its clearing house object ID.
    pub ch_id: [u8; 32],
    pub account_id: u64,
    pub order_id: u128,
    pub client_order_id: Option<u64>,
    pub order_size: u64,
    pub reduce_only: bool,
    pub expiration_timestamp_ms: Option<u64>,
    pub integrator_id: Option<u32>,
    pub integrator_fee_rate: u32,
    /// A signed 18-decimal value as a little-endian `u256`.
    pub mark_price: [u8; 32],
    pub book_price: Option<u64>,
}

/// A resting order left the book without trading.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CanceledOrder {
    pub ch_id: [u8; 32],
    pub account_id: u64,
    pub size: u64,
    pub order_id: u128,
    pub client_order_id: Option<u64>,
    pub cancelation_reason: u8,
    pub book_price: Option<u64>,
}

/// One resting order a taker's order met.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct FilledMakerOrder {
    pub ch_id: [u8; 32],
    pub maker_account_id: u64,
    pub taker_account_id: u64,
    pub order_id: u128,
    pub client_order_id: Option<u64>,
    pub filled_size: u64,
    /// What still rests after the match; zero when the order left the book.
    pub remaining_size: u64,
    /// Size the match removed without trading it: an order that had
    /// expired, or one the taker's own account was resting.
    pub canceled_size: u64,
    pub cancelation_reason: Option<u8>,
    pub pnl: [u8; 32],
    pub maker_fees: [u8; 32],
    pub mark_price: [u8; 32],
    pub integrator_id: Option<u32>,
    pub integrator_fee_paid_usd: [u8; 32],
}

/// Every resting order one incoming order met, in match order.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct FilledMakerOrders {
    pub fills: Vec<FilledMakerOrder>,
    pub book_price: Option<u64>,
}

/// The taker's side of a match: aggregate base/quote deltas, PnL, and fees.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct FilledTakerOrder {
    pub ch_id: [u8; 32],
    pub taker_account_id: u64,
    /// Signed 18-decimal fixed-point (little-endian two's complement `u256`).
    pub taker_pnl: [u8; 32],
    pub taker_fees: [u8; 32],
    pub integrator_id: Option<u32>,
    pub integrator_fee_paid_usd: [u8; 32],
    /// Base the taker sold into bids.
    pub base_asset_delta_ask: [u8; 32],
    pub quote_asset_delta_ask: [u8; 32],
    /// Base the taker bought from asks.
    pub base_asset_delta_bid: [u8; 32],
    pub quote_asset_delta_bid: [u8; 32],
    pub mark_price: [u8; 32],
}

/// Decodes an Aftermath signed 18-decimal `IFixed` (little-endian two's
/// complement 256-bit integer) to `f64`.
pub fn ifixed_to_f64(bytes: &[u8; 32]) -> f64 {
    let mut limbs = [0u64; 4];
    for (limb, chunk) in limbs.iter_mut().zip(bytes.chunks_exact(8)) {
        *limb = u64::from_le_bytes(chunk.try_into().expect("chunk of 8"));
    }
    let negative = bytes[31] & 0x80 != 0;
    if negative {
        let mut carry = true;
        for limb in &mut limbs {
            let (value, overflowed) = (!*limb).overflowing_add(u64::from(carry));
            *limb = value;
            carry = overflowed;
        }
    }
    let magnitude = limbs.iter().rev().fold(0.0, |acc, limb| {
        acc * 18_446_744_073_709_551_616.0 + *limb as f64
    });
    let value = magnitude / 1e18;
    if negative { -value } else { value }
}

/// Decodes an event, refusing leftover bytes: a layout that grew in a
/// package upgrade must stop order entry, not be misread.
pub fn decode<'a, T: Deserialize<'a>>(contents: &'a [u8]) -> Result<T, String> {
    bcs::from_bytes(contents).map_err(|err| err.to_string())
}

#[cfg(test)]
pub(crate) mod testing {
    /// A `PostedOrder`'s BCS, field by field.
    pub(crate) fn posted_order(
        market: [u8; 32],
        account_id: u64,
        order_id: u128,
        client_order_id: Option<u64>,
        size: u64,
    ) -> Vec<u8> {
        let mut bytes = market.to_vec();
        bytes.extend(account_id.to_le_bytes());
        bytes.extend(order_id.to_le_bytes());
        match client_order_id {
            Some(id) => {
                bytes.push(1);
                bytes.extend(id.to_le_bytes());
            }
            None => bytes.push(0),
        }
        bytes.extend(size.to_le_bytes());
        bytes.push(0); // reduce_only
        bytes.push(1); // expiration_timestamp_ms: Some
        bytes.extend(1_796_792_597_381u64.to_le_bytes());
        bytes.push(0); // integrator_id: None
        bytes.extend(0u32.to_le_bytes()); // integrator_fee_rate
        bytes.extend([7u8; 32]); // mark_price
        bytes.push(1); // book_price: Some
        bytes.extend(1_327_935_000u64.to_le_bytes());
        bytes
    }

    /// One `FilledMakerOrder` entry, as the test describes it.
    pub(crate) struct MakerEntry {
        pub(crate) maker_account_id: u64,
        pub(crate) taker_account_id: u64,
        pub(crate) order_id: u128,
        pub(crate) client_order_id: Option<u64>,
        pub(crate) filled_size: u64,
        pub(crate) remaining_size: u64,
        pub(crate) canceled_size: u64,
        pub(crate) cancelation_reason: Option<u8>,
    }

    /// A `FilledMakerOrders` event's BCS, field by field.
    pub(crate) fn filled_maker_orders(market: [u8; 32], entries: &[MakerEntry]) -> Vec<u8> {
        let mut bytes = Vec::new();
        // The vector's length, as ULEB128: one byte below 128.
        bytes.push(u8::try_from(entries.len()).expect("under 128 entries"));
        for entry in entries {
            bytes.extend(market);
            bytes.extend(entry.maker_account_id.to_le_bytes());
            bytes.extend(entry.taker_account_id.to_le_bytes());
            bytes.extend(entry.order_id.to_le_bytes());
            match entry.client_order_id {
                Some(id) => {
                    bytes.push(1);
                    bytes.extend(id.to_le_bytes());
                }
                None => bytes.push(0),
            }
            bytes.extend(entry.filled_size.to_le_bytes());
            bytes.extend(entry.remaining_size.to_le_bytes());
            bytes.extend(entry.canceled_size.to_le_bytes());
            match entry.cancelation_reason {
                Some(reason) => bytes.extend([1, reason]),
                None => bytes.push(0),
            }
            bytes.extend([0u8; 32]); // pnl
            bytes.extend([0u8; 32]); // maker_fees
            bytes.extend([7u8; 32]); // mark_price
            bytes.push(0); // integrator_id: None
            bytes.extend([0u8; 32]); // integrator_fee_paid_usd
        }
        bytes.push(1); // book_price: Some
        bytes.extend(1_327_935_000u64.to_le_bytes());
        bytes
    }

    /// A `CanceledOrder`'s BCS, field by field.
    pub(crate) fn canceled_order(market: [u8; 32], account_id: u64, order_id: u128) -> Vec<u8> {
        let mut bytes = market.to_vec();
        bytes.extend(account_id.to_le_bytes());
        bytes.extend(36_883_500_000u64.to_le_bytes());
        bytes.extend(order_id.to_le_bytes());
        bytes.push(0); // client_order_id: None
        bytes.push(0); // cancelation_reason
        bytes.push(0); // book_price: None
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    #[test]
    fn a_posted_order_decodes_field_by_field() {
        let bytes = posted_order(
            [0xc1; 32],
            7,
            25_006_775_201_202_142_361_684_389_843,
            Some(77),
            36_883_500_000,
        );
        let event: PostedOrder = decode(&bytes).unwrap();
        assert_eq!(
            event,
            PostedOrder {
                ch_id: [0xc1; 32],
                account_id: 7,
                order_id: 25_006_775_201_202_142_361_684_389_843,
                client_order_id: Some(77),
                order_size: 36_883_500_000,
                reduce_only: false,
                expiration_timestamp_ms: Some(1_796_792_597_381),
                integrator_id: None,
                integrator_fee_rate: 0,
                mark_price: [7; 32],
                book_price: Some(1_327_935_000),
            }
        );
    }

    #[test]
    fn a_canceled_order_decodes_field_by_field() {
        let bytes = canceled_order([0xc1; 32], 7, 99);
        let event: CanceledOrder = decode(&bytes).unwrap();
        assert_eq!(event.order_id, 99);
        assert_eq!(event.account_id, 7);
        assert_eq!(event.size, 36_883_500_000);
        assert_eq!(event.client_order_id, None);
    }

    #[test]
    fn filled_maker_orders_decode_entry_by_entry() {
        let bytes = filled_maker_orders(
            [0xc1; 32],
            &[MakerEntry {
                maker_account_id: 7,
                taker_account_id: 7,
                order_id: 99,
                client_order_id: Some(5_000),
                filled_size: 0,
                remaining_size: 0,
                canceled_size: 36_883_500_000,
                cancelation_reason: Some(6),
            }],
        );
        let event: FilledMakerOrders = decode(&bytes).unwrap();
        assert_eq!(event.fills.len(), 1);
        let fill = &event.fills[0];
        assert_eq!((fill.maker_account_id, fill.taker_account_id), (7, 7));
        assert_eq!(fill.order_id, 99);
        assert_eq!(fill.client_order_id, Some(5_000));
        assert_eq!(
            (fill.filled_size, fill.remaining_size, fill.canceled_size),
            (0, 0, 36_883_500_000)
        );
        assert_eq!(fill.cancelation_reason, Some(6));
        assert_eq!(event.book_price, Some(1_327_935_000));
    }

    #[test]
    fn leftover_or_missing_bytes_are_an_error() {
        let mut bytes = canceled_order([0xc1; 32], 7, 99);
        bytes.push(0);
        assert!(decode::<CanceledOrder>(&bytes).is_err());
        bytes.truncate(10);
        assert!(decode::<CanceledOrder>(&bytes).is_err());
    }
}
