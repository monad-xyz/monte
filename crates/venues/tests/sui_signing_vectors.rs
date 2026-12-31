//! The Ed25519 signer and Sui's intent hashing against independently
//! computed vectors.
//!
//! Every expected value below was computed outside Rust, by a Python script
//! that uses only `hashlib` (BLAKE2b-256) and the `cryptography` package
//! (Ed25519), and writes the transaction's BCS by hand from the layout in
//! `sui-sdk-types` 0.5.0. The script first reproduces RFC 8032's own test
//! vector from the RFC text, so its Ed25519 is checked too; it is
//! `tests/vectors/gen_signing_vectors.py`. Pinned here:
//!
//! - the address: BLAKE2b-256 of the Ed25519 flag `0x00` and the public key;
//! - the transaction's BCS bytes, as the builder writes them;
//! - the transaction digest: BLAKE2b-256 of `"TransactionData::"` and the BCS;
//! - the signing digest: BLAKE2b-256 of the intent `[0, 0, 0]` (transaction
//!   data, version 0, Sui) and the BCS;
//! - the signature: Ed25519 over the signing digest, and its wire form
//!   `0x00 || signature || public key`.

use monte_venues::sui::exec::sui_sdk_types::SimpleSignature;
use monte_venues::sui::exec::{
    Address, Digest, Ed25519Signer, GasPaymentSource, GasSettings, MoveTarget, ObjectReference,
    Ptb, Signer, Transaction, UserSignature, ValidDuring, assemble, transaction_bytes,
};
use sui_crypto::SuiVerifier;
use sui_crypto::ed25519::Ed25519Verifier;

/// RFC 8032 section 7.1, TEST 1: a published test key. It holds nothing and
/// must never be funded.
const RFC8032_TEST1_SEED: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
const RFC8032_TEST1_PUBLIC_KEY: &str =
    "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
const ADDRESS: &str = "0x304af458e90e97c841685b8cbbc59b909f3e2cf150df590ada4c81452c29737d";

struct Vector {
    bcs: &'static str,
    digest: &'static str,
    signing_digest: &'static str,
    signature: &'static str,
}

const ADDRESS_BALANCE: Vector = Vector {
    bcs: "000001000807000000000000000100000000000000000000000000000000000000000000000000000000000000000204636f696e047a65726f0001010000304af458e90e97c841685b8cbbc59b909f3e2cf150df590ada4c81452c29737d00304af458e90e97c841685b8cbbc59b909f3e2cf150df590ada4c81452c29737d640000000000000040787d010000000002013905000000000000013905000000000000000020090909090909090909090909090909090909090909090909090909090909090905000000",
    digest: "3uHRp2uQNPXwoVbiAg13c8bri4L6j7sZwxi1UGVG3WRr",
    signing_digest: "6959af48425fb11e0438e0551f5769f3cab3045040d4b224b74cbcbc988e3978",
    signature: "799a99fff913cf3efde9b4e55a7264f37abb1d99313d04033e375fbf6acae7379a54fec4ba65f96dcf64f18ed4d86dd36c5cc1afd30b0d38da58e7ab8b510b04",
};

const COINS: Vector = Vector {
    bcs: "000001000807000000000000000100000000000000000000000000000000000000000000000000000000000000000204636f696e047a65726f0001010000304af458e90e97c841685b8cbbc59b909f3e2cf150df590ada4c81452c29737d0107070707070707070707070707070707070707070707070707070707070707070c00000000000000200808080808080808080808080808080808080808080808080808080808080808304af458e90e97c841685b8cbbc59b909f3e2cf150df590ada4c81452c29737d640000000000000040787d0100000000013905000000000000",
    digest: "5vzNjeuWd6hkBxZ9XZWJiQ31Qi2AuwEQTsiW46TLkQma",
    signing_digest: "97a121a65f902c8648b496870b9ee3e5dcbe97806178e42559dbcfce189c980b",
    signature: "bf7c1d695ff9a8f72fe35e526d7b41d10248a76574cbeac41bbf1e2091e1d3cfdcc60c9c25c0d51ff59051f8cb48dacbf82fde51acb1f4b1e3b518778ff9d608",
};

fn unhex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2), "{text}");
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn signer() -> Ed25519Signer {
    Ed25519Signer::from_secret_key(unhex(RFC8032_TEST1_SEED).try_into().unwrap())
}

/// One pure `u64` input and one call of `0x2::coin::zero` taking it. What
/// the call means does not matter: only the bytes are under test.
fn transaction(payment: GasPaymentSource) -> Transaction {
    let mut ptb = Ptb::new();
    let input = ptb.pure(&7u64).unwrap();
    ptb.move_call(
        &MoveTarget::new(Address::from_static("0x2"), "coin", "zero"),
        vec![],
        vec![input],
    )
    .unwrap();
    let gas = GasSettings {
        price: 100,
        budget: 25_000_000,
        payment,
        sponsor: None,
    };
    assemble(signer().address(), ptb.finish(), &gas)
}

fn check(transaction: &Transaction, vector: &Vector) {
    assert_eq!(hex(&transaction_bytes(transaction)), vector.bcs);
    assert_eq!(transaction.digest().to_string(), vector.digest);
    assert_eq!(
        hex(transaction.signing_digest().as_ref()),
        vector.signing_digest
    );

    let signature = signer().sign_transaction(transaction).unwrap();
    let UserSignature::Simple(SimpleSignature::Ed25519 {
        signature: raw,
        public_key,
    }) = &signature
    else {
        panic!("an Ed25519 signature, got {signature:?}");
    };
    assert_eq!(hex(raw.as_bytes()), vector.signature);
    assert_eq!(hex(public_key.as_bytes()), RFC8032_TEST1_PUBLIC_KEY);
    // The wire form: flag, signature, public key.
    let wire = format!("00{}{RFC8032_TEST1_PUBLIC_KEY}", vector.signature);
    assert_eq!(hex(&signature.to_bytes()), wire);
    Ed25519Verifier::new()
        .verify_transaction(transaction, &signature)
        .unwrap();
}

#[test]
fn the_rfc8032_test_key_has_the_independently_computed_address() {
    let signer = signer();
    assert_eq!(signer.address(), Address::from_static(ADDRESS));
    // Debug shows the address, never the key.
    let debug = format!("{signer:?}");
    assert!(debug.contains(&ADDRESS[2..]), "{debug}");
    assert!(!debug.contains(RFC8032_TEST1_SEED), "{debug}");
}

#[test]
fn an_address_balance_transaction_signs_to_the_independent_vector() {
    let transaction = transaction(GasPaymentSource::AddressBalance(ValidDuring {
        epoch: 1337,
        through_next_epoch: false,
        chain: Digest::new([9; 32]),
        nonce: 5,
    }));
    check(&transaction, &ADDRESS_BALANCE);
}

#[test]
fn a_coin_paid_transaction_signs_to_the_independent_vector() {
    let transaction = transaction(GasPaymentSource::Coins {
        objects: vec![ObjectReference::new(
            Address::new([7; 32]),
            12,
            Digest::new([8; 32]),
        )],
        epoch: 1337,
    });
    check(&transaction, &COINS);
}

#[test]
fn a_signature_does_not_verify_for_a_transaction_one_byte_away() {
    let signed = transaction(GasPaymentSource::Coins {
        objects: vec![],
        epoch: 1337,
    });
    let signature = signer().sign_transaction(&signed).unwrap();
    let mut other = signed.clone();
    other.gas_payment.budget += 1;
    assert!(
        Ed25519Verifier::new()
            .verify_transaction(&other, &signature)
            .is_err()
    );
}
