//! KURU2 trading-wallet intents: what a delegated trading EOA signs for Kuru
//! Relay to submit on its behalf.
//!
//! The EOA runs `KuruTradingWallet` through EIP-7702 delegation and signs each
//! action as EIP-712 typed data in the `KuruTradingWallet` version-2 domain,
//! with the EOA itself as `verifyingContract`. Relay checks the signature,
//! pays the gas, and calls the wallet, which calls the market. The payloads
//! are the same two calls the venue makes directly: `replaceBySlotPacked` ops
//! and a native `batch` order.

use crate::evm::EvmError;
use crate::evm::abi::{Word, address_word, uint_word};
use crate::evm::eip712::{Eip712Domain, struct_hash, typed_data_digest};
use crate::evm::hex::address_hex;
use crate::evm::signer::EvmLocalSigner;
use serde_json::{Value, json};
use sha3::{Digest, Keccak256};

const HEADER_FIELDS: &str = "uint40 accountId,address market,uint256 authNonce,uint64 nonce,\
                             uint64 deadline,bytes32 clientOrderId,address builder,\
                             uint32 builderFeePps";

/// An `expectedOrderIds` entry that accepts whatever order holds the slot.
/// A direct `replaceBySlotPacked` binds no order ID, so this keeps the relayed
/// call's meaning the same: a cancel of an emptied slot stays a no-op instead
/// of failing every op in the call.
pub(crate) const ANY_ORDER_ID: u64 = u64::MAX;

/// What every immediate intent binds besides its payload. The builder is
/// always zero with no fee.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IntentHeader {
    pub account_id: u64,
    pub market: [u8; 20],
    /// The account root's AccountCore authorization epoch.
    pub auth_nonce: u128,
    /// Milliseconds, strictly increasing per trading EOA.
    pub nonce: u64,
    /// Unix seconds.
    pub deadline: u64,
    pub client_order_id: [u8; 32],
}

impl IntentHeader {
    fn words(&self) -> [Word; 8] {
        [
            uint_word(u128::from(self.account_id)),
            address_word(&self.market),
            uint_word(self.auth_nonce),
            uint_word(u128::from(self.nonce)),
            uint_word(u128::from(self.deadline)),
            self.client_order_id,
            [0; 32],
            [0; 32],
        ]
    }

    fn to_json(&self) -> Value {
        json!({
            "accountId": self.account_id.to_string(),
            "market": address_hex(&self.market),
            "authNonce": self.auth_nonce.to_string(),
            "nonce": self.nonce.to_string(),
            "deadline": self.deadline.to_string(),
            "clientOrderId": format!("0x{}", hex::encode(self.client_order_id)),
            "builder": "0x0000000000000000000000000000000000000000",
            "builderFeePps": "0",
        })
    }
}

/// One native order of a `batch`, in market units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NativeOrder {
    pub is_buy: bool,
    pub quantity: u128,
    pub price: u32,
    pub tif: NativeTif,
    pub post_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeTif {
    #[allow(dead_code)]
    Gtc,
    Ioc,
}

impl NativeOrder {
    fn words(&self) -> [Word; 6] {
        let tif = match self.tif {
            NativeTif::Gtc => 0,
            NativeTif::Ioc => 1,
        };
        [
            uint_word(u128::from(!self.is_buy)),
            uint_word(self.quantity),
            uint_word(u128::from(self.price)),
            uint_word(tif),
            uint_word(u128::from(self.post_only)),
            uint_word(0),
        ]
    }

    fn to_json(self) -> Value {
        json!({
            "side": if self.is_buy { "BUY" } else { "SELL" },
            "quantity": self.quantity.to_string(),
            "price": self.price.to_string(),
            "tif": match self.tif { NativeTif::Gtc => "GTC", NativeTif::Ioc => "IOC" },
            "executionInstruction": if self.post_only { "POST_ONLY" } else { "NONE" },
            "minSizeAfterBlock": "0",
        })
    }
}

/// The payload of a KURU2 action, before it has a header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WalletIntent {
    /// `replaceBySlotPacked` ops, each bound to [`ANY_ORDER_ID`].
    Replace { ops: Vec<[u8; 32]> },
    /// A native `batch` of orders with no cancels.
    Batch { orders: Vec<NativeOrder> },
}

impl WalletIntent {
    pub(crate) fn relay_method(&self) -> &'static str {
        match self {
            Self::Replace { .. } => "wallet.execute_replace_by_slot_packed",
            Self::Batch { .. } => "wallet.execute_batch",
        }
    }

    /// Whether this intent may be re-signed and resent on a pre-broadcast
    /// failure (`CONNECT`, upgrade 401, or allowlisted `RATE_LIMITED`).
    /// `Batch` (IOC) intents are never automatically resent: a duplicate can
    /// execute twice on the book, and a delayed IOC is stale anyway.
    pub(crate) fn may_resend(&self) -> bool {
        matches!(self, Self::Replace { .. })
    }

    fn expected_order_ids(&self) -> Vec<u64> {
        match self {
            Self::Replace { ops } => vec![ANY_ORDER_ID; ops.len()],
            Self::Batch { .. } => Vec::new(),
        }
    }

    /// The EIP-712 digest the trading EOA `wallet` signs on `chain_id`.
    pub(crate) fn digest(&self, wallet: [u8; 20], chain_id: u64, header: &IntentHeader) -> Word {
        let domain = Eip712Domain {
            name: "KuruTradingWallet".into(),
            version: "2".into(),
            chain_id,
            verifying_contract: wallet,
        };
        let mut fields = header.words().to_vec();
        let expected_ids = self.expected_order_ids();
        let expected = hash_dynamic_array(
            expected_ids.len(),
            expected_ids.iter().map(|id| uint_word(u128::from(*id))),
        );
        let type_signature = match self {
            Self::Replace { ops } => {
                let mut hasher = Keccak256::new();
                for op in ops {
                    hasher.update(op);
                }
                fields.push(hasher.finalize().into());
                fields.push(expected);
                format!(
                    "ReplaceBySlotIntent({HEADER_FIELDS},bytes32 packedOpsHash,\
                     bytes32 expectedOrderIdsHash)"
                )
            }
            Self::Batch { orders } => {
                // Static tuples encode inline, one after another.
                fields.push(hash_dynamic_array(
                    orders.len(),
                    orders.iter().flat_map(|order| order.words()),
                ));
                fields.push(hash_dynamic_array(0, []));
                fields.push(expected);
                format!(
                    "BatchIntent({HEADER_FIELDS},bytes32 ordersHash,bytes32 cancelSlotIdxsHash,\
                     bytes32 expectedOrderIdsHash)"
                )
            }
        };
        typed_data_digest(&domain.separator(), &struct_hash(&type_signature, &fields))
    }

    /// Sign as `signer` and build the Relay `payload`.
    pub(crate) fn signed_payload(
        &self,
        signer: &EvmLocalSigner,
        chain_id: u64,
        header: &IntentHeader,
    ) -> Result<Value, EvmError> {
        let signature = signer.sign_digest(&self.digest(signer.address(), chain_id, header))?;
        let expected: Vec<String> = self
            .expected_order_ids()
            .iter()
            .map(u64::to_string)
            .collect();
        let mut payload = json!({
            "header": header.to_json(),
            "expectedOrderIds": expected,
            "signature": format!("0x{}", hex::encode(signature)),
        });
        match self {
            Self::Replace { ops } => {
                payload["packedOps"] = json!(format!("0x{}", hex::encode(ops.concat())));
            }
            Self::Batch { orders } => {
                payload["orders"] = orders.iter().copied().map(NativeOrder::to_json).collect();
                payload["cancelSlotIdxs"] = json!([]);
            }
        }
        Ok(payload)
    }
}

/// `keccak256(abi.encode(T[]))` for a static element type: `len` elements,
/// whose words follow one another inline.
fn hash_dynamic_array(len: usize, words: impl IntoIterator<Item = Word>) -> Word {
    let mut hasher = Keccak256::new();
    hasher.update(uint_word(0x20));
    hasher.update(uint_word(len as u128));
    for word in words {
        hasher.update(word);
    }
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evm::hex::parse_address;

    /// Private key 1, whose address is the wallet (`verifyingContract`).
    fn signer() -> EvmLocalSigner {
        EvmLocalSigner::from_private_key_hex(&format!("{:064x}", 1)).unwrap()
    }

    fn header() -> IntentHeader {
        let mut client_order_id = [0; 32];
        client_order_id[31] = 1;
        IntentHeader {
            account_id: 123,
            market: parse_address("0x8121ee960066e4344a213f9ac7502395502aee7a").unwrap(),
            auth_nonce: 2,
            nonce: 1_720_000_000_123,
            deadline: 1_720_000_030,
            client_order_id,
        }
    }

    // Expected digests and signatures come from viem's `hashTypedData` and
    // `signTypedData` over the Kuru TS SDK's type definitions. The replace
    // vector binds `[ANY_ORDER_ID, 31]` to show both kinds of binding hash the
    // same way, though the venue only sends the wildcard.
    #[test]
    fn replace_intent_matches_the_sdk_typed_data() {
        let intent = WalletIntent::Replace {
            ops: vec![[0x11; 32], [0x22; 32]],
        };
        let mut fields = header().words().to_vec();
        fields.push(Keccak256::digest([[0x11u8; 32], [0x22; 32]].concat()).into());
        fields.push(hash_dynamic_array(
            2,
            [uint_word(u128::from(ANY_ORDER_ID)), uint_word(31)],
        ));
        let domain = Eip712Domain {
            name: "KuruTradingWallet".into(),
            version: "2".into(),
            chain_id: 143,
            verifying_contract: signer().address(),
        };
        let digest = typed_data_digest(
            &domain.separator(),
            &struct_hash(
                &format!(
                    "ReplaceBySlotIntent({HEADER_FIELDS},bytes32 packedOpsHash,\
                     bytes32 expectedOrderIdsHash)"
                ),
                &fields,
            ),
        );
        assert_eq!(
            hex::encode(digest),
            "43beb122a40bac1cc8cec32683940ff08427f78b31248634bb114a5f5fcf74dd"
        );
        assert_eq!(
            hex::encode(signer().sign_digest(&digest).unwrap()),
            "f0dd51be30541321e59275ecdbf70a406aeef2ebc5f4693da98d8e6cf40ec339\
             43ba4572773ba045e4cdf8f7331f95ada433fbe8540534dd5c37ff9224754d961c"
        );
        // The venue's own intent hashes its wildcard bindings the same way.
        let expected_wildcards = {
            let mut fields = header().words().to_vec();
            fields.push(Keccak256::digest([[0x11u8; 32], [0x22; 32]].concat()).into());
            fields.push(hash_dynamic_array(
                2,
                [uint_word(u128::from(ANY_ORDER_ID)); 2],
            ));
            typed_data_digest(
                &domain.separator(),
                &struct_hash(
                    &format!(
                        "ReplaceBySlotIntent({HEADER_FIELDS},bytes32 packedOpsHash,\
                         bytes32 expectedOrderIdsHash)"
                    ),
                    &fields,
                ),
            )
        };
        assert_eq!(
            intent.digest(signer().address(), 143, &header()),
            expected_wildcards
        );
    }

    #[test]
    fn ioc_batch_intent_matches_the_sdk_typed_data() {
        let intent = WalletIntent::Batch {
            orders: vec![NativeOrder {
                is_buy: false,
                quantity: 1_000_000,
                price: 123_400,
                tif: NativeTif::Ioc,
                post_only: false,
            }],
        };
        let digest = intent.digest(signer().address(), 143, &header());
        assert_eq!(
            hex::encode(digest),
            "7346aeaff5310a734ead207e38765688f3ae32c38cd037179b31c186bed465c4"
        );
        let payload = intent.signed_payload(&signer(), 143, &header()).unwrap();
        assert_eq!(
            payload["signature"],
            "0xb265cd59423aa4b509fcbbfa1261720b1018c7b874c5c4f32fa69fecb7a42812\
             74886c94e5a73310ff2b70a5d1c819f5ad1c67bf6409f937d324de457349b5581b"
        );
        assert_eq!(
            payload["orders"],
            json!([{
                "side": "SELL",
                "quantity": "1000000",
                "price": "123400",
                "tif": "IOC",
                "executionInstruction": "NONE",
                "minSizeAfterBlock": "0",
            }])
        );
        assert_eq!(payload["cancelSlotIdxs"], json!([]));
        assert_eq!(payload["expectedOrderIds"], json!([]));
    }

    #[test]
    fn replace_payload_is_the_relay_wire_format() {
        let intent = WalletIntent::Replace {
            ops: vec![[0x11; 32]],
        };
        let payload = intent.signed_payload(&signer(), 143, &header()).unwrap();
        assert_eq!(
            payload["header"],
            json!({
                "accountId": "123",
                "market": "0x8121ee960066e4344a213f9ac7502395502aee7a",
                "authNonce": "2",
                "nonce": "1720000000123",
                "deadline": "1720000030",
                "clientOrderId": format!("0x{}01", "0".repeat(62)),
                "builder": "0x0000000000000000000000000000000000000000",
                "builderFeePps": "0",
            })
        );
        assert_eq!(payload["packedOps"], format!("0x{}", "11".repeat(32)));
        assert_eq!(payload["expectedOrderIds"], json!(["18446744073709551615"]));
        assert_eq!(
            intent.relay_method(),
            "wallet.execute_replace_by_slot_packed"
        );
    }
}
