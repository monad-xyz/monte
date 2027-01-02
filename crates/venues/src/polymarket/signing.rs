//! Polymarket CLOB V2/V3 EIP-712 order signing, L1 ClobAuth signing, and L2
//! HMAC-SHA256 request authentication.
//!
//! Reference implementation: `Polymarket/rs-clob-client-v2` and
//! `Polymarket/py-clob-client-v2`.
//!
//! - **EIP-712 Order V2/V3**: domain name `"Polymarket CTF Exchange"`, version
//!   `"2"` for CTF Exchange V2 (`0xE111180000d2663C0091e4f400237545B87B996B`)
//!   and NegRisk CTF Exchange V2 (`0xe2222d279d744050d28e00520010520000310F59`),
//!   or `"3"` for ExchangeV3 (`0xe3333700cA9d93003F00f0F71f8515005F6c00Aa`).
//!   `expiration` is carried in the JSON body and is NOT part of the signed
//!   struct.
//! - **Signature types**: `Eoa = 0`, `Proxy = 1`, `GnosisSafe = 2`, and
//!   `Poly1271 = 3` (Deposit Wallet ERC-7739 / Solady wrapped signature).
//! - **L2 HMAC-SHA256**: signs `{timestamp}{METHOD}{path}{body}` with the
//!   URL-safe base64-decoded API secret and encodes the MAC as URL-safe base64.

use crate::evm::abi::{Word, address_word, keccak_signature, uint_word};
use crate::evm::eip712::{struct_hash_with_type_hash, typed_data_digest};
use crate::evm::signer::EvmLocalSigner;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sha3::Keccak256;
use std::sync::Arc;
use zeroize::Zeroizing;

/// Polygon mainnet chain ID.
pub const POLYGON_CHAIN_ID: u64 = 137;
/// Polygon Amoy testnet chain ID.
pub const AMOY_CHAIN_ID: u64 = 80002;

/// Polymarket CTF Exchange V2 contract address (Polygon & Amoy).
pub const CTF_EXCHANGE_V2: [u8; 20] = [
    0xE1, 0x11, 0x18, 0x00, 0x00, 0xd2, 0x66, 0x3C, 0x00, 0x91, 0xe4, 0xf4, 0x00, 0x23, 0x75, 0x45,
    0xB8, 0x7B, 0x99, 0x6B,
];

/// Polymarket NegRisk CTF Exchange V2 contract address (Polygon & Amoy).
pub const NEG_RISK_EXCHANGE_V2: [u8; 20] = [
    0xe2, 0x22, 0x2d, 0x27, 0x9d, 0x74, 0x40, 0x50, 0xd2, 0x8e, 0x00, 0x52, 0x00, 0x10, 0x52, 0x00,
    0x00, 0x31, 0x0F, 0x59,
];

/// Polymarket Protocol V2 ExchangeV3 contract address (Polygon & Amoy).
pub const EXCHANGE_V3: [u8; 20] = [
    0xe3, 0x33, 0x37, 0x00, 0xca, 0x9d, 0x93, 0x00, 0x3F, 0x00, 0xf0, 0xF7, 0x1f, 0x85, 0x15, 0x00,
    0x5F, 0x6c, 0x00, 0xaa,
];

const ORDER_DOMAIN_NAME: &str = "Polymarket CTF Exchange";
const ORDER_DOMAIN_VERSION_V2: &str = "2";
const ORDER_DOMAIN_VERSION_V3: &str = "3";
const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";
const ORDER_DOMAIN_TYPE: &str =
    "EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)";
const POW10_U64: [u64; 20] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
    10_000_000_000,
    100_000_000_000,
    1_000_000_000_000,
    10_000_000_000_000,
    100_000_000_000_000,
    1_000_000_000_000_000,
    10_000_000_000_000_000,
    100_000_000_000_000_000,
    1_000_000_000_000_000_000,
    10_000_000_000_000_000_000,
];

/// Pre-seeded RFC 2104 HMAC-SHA256 state holding pre-absorbed `ipad`/`opad`
/// `Sha256` contexts. Cloning and signing avoids re-hashing the key block and
/// performs zero heap allocations; `Drop` resets both contexts back to the
/// public SHA-256 IV so secret-derived chaining state does not linger.
struct PreparedHmacSha256 {
    inner: Sha256,
    outer: Sha256,
}

impl PreparedHmacSha256 {
    fn new(key: &[u8]) -> Self {
        let mut key_block = Zeroizing::new([0u8; 64]);
        if key.len() > 64 {
            let hashed: Zeroizing<[u8; 32]> = Zeroizing::new(Sha256::digest(key).into());
            key_block[..32].copy_from_slice(&*hashed);
        } else {
            key_block[..key.len()].copy_from_slice(key);
        }
        let mut ipad = Zeroizing::new([0u8; 64]);
        let mut opad = Zeroizing::new([0u8; 64]);
        for i in 0..64 {
            ipad[i] = key_block[i] ^ 0x36;
            opad[i] = key_block[i] ^ 0x5c;
        }
        let mut inner = Sha256::new();
        inner.update(ipad.as_slice());
        let mut outer = Sha256::new();
        outer.update(opad.as_slice());
        Self { inner, outer }
    }

    #[inline]
    fn sign_l2(&self, timestamp_secs: i64, method: &str, path: &str, body: &str) -> [u8; 32] {
        let mut inner = self.inner.clone();
        let mut ts_buf = [0u8; 20];
        let ts_len = format_i64_stack(timestamp_secs, &mut ts_buf);
        inner.update(&ts_buf[..ts_len]);
        inner.update(method.as_bytes());
        inner.update(path.as_bytes());
        update_sha256_normalized_body(&mut inner, body);
        let inner_digest: Zeroizing<[u8; 32]> = Zeroizing::new(inner.finalize_reset().into());
        std::hint::black_box(&inner);

        let mut outer = self.outer.clone();
        outer.update(inner_digest.as_slice());
        let mac: [u8; 32] = outer.finalize_reset().into();
        std::hint::black_box(&outer);
        mac
    }
}

impl Drop for PreparedHmacSha256 {
    fn drop(&mut self) {
        self.inner.reset();
        self.outer.reset();
        std::hint::black_box((&self.inner, &self.outer));
    }
}

fn compute_order_domain_separator(
    name: &str,
    version: &str,
    chain_id: u64,
    verifying_contract: &[u8; 20],
) -> Word {
    struct_hash_with_type_hash(
        &keccak_signature(ORDER_DOMAIN_TYPE),
        &[
            keccak_signature(name),
            keccak_signature(version),
            uint_word(u128::from(chain_id)),
            address_word(verifying_contract),
        ],
    )
}

const ORDER_V2_TYPE: &str = concat!(
    "Order(uint256 salt,address maker,address signer,uint256 tokenId,",
    "uint256 makerAmount,uint256 takerAmount,uint8 side,uint8 signatureType,",
    "uint256 timestamp,bytes32 metadata,bytes32 builder)"
);

const DEPOSIT_WALLET_NAME: &str = "DepositWallet";
const DEPOSIT_WALLET_VERSION: &str = "1";
const SOLADY_TYPE_STRING: &str = concat!(
    "TypedDataSign(Order contents,string name,string version,uint256 chainId,",
    "address verifyingContract,bytes32 salt)",
    "Order(uint256 salt,address maker,address signer,uint256 tokenId,",
    "uint256 makerAmount,uint256 takerAmount,uint8 side,uint8 signatureType,",
    "uint256 timestamp,bytes32 metadata,bytes32 builder)"
);

const CLOB_AUTH_DOMAIN_TYPE: &str = "EIP712Domain(string name,string version,uint256 chainId)";
const CLOB_AUTH_DOMAIN_NAME: &str = "ClobAuthDomain";
const CLOB_AUTH_DOMAIN_VERSION: &str = "1";
const CLOB_AUTH_TYPE: &str =
    "ClobAuth(address address,string timestamp,uint256 nonce,string message)";
const CLOB_AUTH_MESSAGE: &str = "This message attests that I control the given wallet";

/// Wallet signature type for Polymarket CLOB orders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum PolymarketSignatureType {
    /// Direct EOA trading (`funder == signer`).
    #[default]
    Eoa = 0,
    /// Legacy Polymarket proxy wallet (`funder` required).
    Proxy = 1,
    /// Legacy Gnosis Safe wallet (`funder` required).
    GnosisSafe = 2,
    /// ERC-1271 / ERC-7739 Deposit Wallet (`funder` required; V2/V3 orders only).
    Poly1271 = 3,
}

impl PolymarketSignatureType {
    pub fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Polymarket L2 API credentials (key UUID, URL-safe base64 secret, passphrase).
#[derive(Clone)]
pub struct PolymarketApiCredentials {
    pub api_key: String,
    api_secret: Zeroizing<String>,
    passphrase: Zeroizing<String>,
    /// Precomputed HMAC-SHA256 key schedule (ipad/opad) derived from `api_secret`.
    hmac_state: Arc<PreparedHmacSha256>,
}

impl PolymarketApiCredentials {
    pub fn new(api_key: String, api_secret: String, passphrase: String) -> Result<Self, String> {
        let api_key = api_key.trim().to_owned();
        let api_secret = api_secret.trim().to_owned();
        let passphrase = passphrase.trim().to_owned();
        if api_key.is_empty() {
            return Err("Polymarket API key is empty".to_owned());
        }
        if api_secret.is_empty() {
            return Err("Polymarket API secret is empty".to_owned());
        }
        if passphrase.is_empty() {
            return Err("Polymarket API passphrase is empty".to_owned());
        }
        // Validate base64 secret up front so signing cannot fail mid-session.
        let hmac_state = decode_api_secret_with(&api_secret, |decoded| {
            Arc::new(PreparedHmacSha256::new(decoded))
        })?;
        Ok(Self {
            api_key,
            api_secret: Zeroizing::new(api_secret),
            passphrase: Zeroizing::new(passphrase),
            hmac_state,
        })
    }

    pub fn secret(&self) -> &str {
        &self.api_secret
    }

    pub fn passphrase(&self) -> &str {
        &self.passphrase
    }

    /// Computes the URL-safe base64 L2 HMAC-SHA256 `POLY_SIGNATURE` using the
    /// pre-decoded API secret without intermediate heap allocations.
    pub fn l2_hmac_signature(
        &self,
        timestamp_secs: i64,
        method: &str,
        path: &str,
        body: &str,
    ) -> String {
        let mac = self.hmac_state.sign_l2(timestamp_secs, method, path, body);
        encode_url_safe_base64_32(&mac)
    }

    /// Builds L2 authentication headers using the pre-decoded HMAC key and a
    /// precomputed EIP-55 checksummed `POLY_ADDRESS`.
    pub fn l2_headers(
        &self,
        checksummed_signer_address: &str,
        timestamp_secs: i64,
        method: &str,
        path: &str,
        body: &str,
    ) -> [(&'static str, String); 5] {
        let mut ts_buf = [0u8; 20];
        let ts_len = format_i64_stack(timestamp_secs, &mut ts_buf);
        let timestamp = std::str::from_utf8(&ts_buf[..ts_len])
            .expect("formatted i64 is ASCII")
            .to_owned();
        let mac = self.hmac_state.sign_l2(timestamp_secs, method, path, body);
        let signature = encode_url_safe_base64_32(&mac);
        [
            ("POLY_ADDRESS", checksummed_signer_address.to_owned()),
            ("POLY_SIGNATURE", signature),
            ("POLY_TIMESTAMP", timestamp),
            ("POLY_API_KEY", self.api_key.clone()),
            ("POLY_PASSPHRASE", self.passphrase().to_owned()),
        ]
    }
}

impl std::fmt::Debug for PolymarketApiCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PolymarketApiCredentials")
            .field("api_key", &self.api_key)
            .field("api_secret", &"[REDACTED]")
            .field("passphrase", &"[REDACTED]")
            .finish()
    }
}

/// Decodes a Polymarket API secret (URL-safe base64, with or without padding,
/// accepting standard base64 `+`/`/` variants as well).
///
/// Uses a stack buffer for secrets up to 128 encoded bytes (all standard
/// Polymarket secrets) so normalization and decoding do not allocate on the heap.
fn decode_api_secret_with<T>(secret: &str, f: impl FnOnce(&[u8]) -> T) -> Result<T, String> {
    let trimmed = secret.trim().as_bytes();
    if trimmed.len() <= 128 {
        let mut normalized = Zeroizing::new([0u8; 128]);
        for (dst, &src) in normalized.iter_mut().zip(trimmed.iter()) {
            *dst = match src {
                b'+' => b'-',
                b'/' => b'_',
                other => other,
            };
        }
        let mut out = Zeroizing::new([0u8; 96]);
        let decoded_len = URL_SAFE
            .decode_slice(&normalized[..trimmed.len()], &mut *out)
            .or_else(|_| {
                base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode_slice(&normalized[..trimmed.len()], &mut *out)
            })
            .map_err(|e| format!("invalid Polymarket API secret (base64): {e}"))?;
        Ok(f(&out[..decoded_len]))
    } else {
        let normalized: Zeroizing<Vec<u8>> = Zeroizing::new(
            trimmed
                .iter()
                .map(|&b| match b {
                    b'+' => b'-',
                    b'/' => b'_',
                    other => other,
                })
                .collect(),
        );
        let decoded = Zeroizing::new(
            URL_SAFE
                .decode(&*normalized)
                .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&*normalized))
                .map_err(|e| format!("invalid Polymarket API secret (base64): {e}"))?,
        );
        Ok(f(&decoded))
    }
}

/// Formats `value` as base-10 ASCII into `buf` without heap allocation,
/// returning the byte length written at the start of `buf`.
#[inline]
pub(crate) fn format_i64_stack(value: i64, buf: &mut [u8; 20]) -> usize {
    let mut n = value.unsigned_abs();
    let mut rev = [0u8; 20];
    let mut len = 0usize;
    if n == 0 {
        rev[0] = b'0';
        len = 1;
    } else {
        while n > 0 {
            rev[len] = b'0' + (n % 10) as u8;
            n /= 10;
            len += 1;
        }
    }
    let mut pos = 0usize;
    if value < 0 {
        buf[0] = b'-';
        pos = 1;
    }
    for i in 0..len {
        buf[pos + i] = rev[len - 1 - i];
    }
    pos + len
}

/// Formats `value: u64` as base-10 ASCII into `buf` without heap allocation.
#[inline]
fn format_u64_stack(value: u64, buf: &mut [u8; 20]) -> usize {
    let mut n = value;
    let mut rev = [0u8; 20];
    let mut len = 0usize;
    if n == 0 {
        rev[0] = b'0';
        len = 1;
    } else {
        while n > 0 {
            rev[len] = b'0' + (n % 10) as u8;
            n /= 10;
            len += 1;
        }
    }
    for i in 0..len {
        buf[i] = rev[len - 1 - i];
    }
    len
}

/// Formats `value: u128` as base-10 ASCII into `buf` without heap allocation.
#[inline]
fn format_u128_stack(value: u128, buf: &mut [u8; 39]) -> usize {
    let mut n = value;
    let mut rev = [0u8; 39];
    let mut len = 0usize;
    if n == 0 {
        rev[0] = b'0';
        len = 1;
    } else {
        while n > 0 {
            rev[len] = b'0' + (n % 10) as u8;
            n /= 10;
            len += 1;
        }
    }
    for i in 0..len {
        buf[i] = rev[len - 1 - i];
    }
    len
}

#[inline]
fn encode_url_safe_base64_32(mac: &[u8; 32]) -> String {
    let mut encoded = [0u8; 44];
    let written = URL_SAFE
        .encode_slice(mac, &mut encoded)
        .expect("32-byte MAC encodes to 44 base64 bytes");
    std::str::from_utf8(&encoded[..written])
        .expect("base64 output is ASCII")
        .to_owned()
}

#[inline]
fn update_sha256_normalized_body(hasher: &mut Sha256, body: &str) {
    let body_bytes = body.as_bytes();
    if !body_bytes.contains(&b'\'') {
        hasher.update(body_bytes);
    } else {
        let mut first = true;
        for chunk in body.split('\'') {
            if !first {
                hasher.update(b"\"");
            }
            first = false;
            hasher.update(chunk.as_bytes());
        }
    }
}

#[inline]
fn encode_hex_0x(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 + bytes.len() * 2);
    out.push_str("0x");
    push_hex(&mut out, bytes);
    out
}

#[inline]
fn push_hex(out: &mut String, bytes: &[u8]) {
    for &b in bytes {
        out.push(HEX_LOWER[(b >> 4) as usize] as char);
        out.push(HEX_LOWER[(b & 0x0f) as usize] as char);
    }
}

#[inline]
fn format_hex_lower_40(bytes: &[u8; 20]) -> [u8; 40] {
    let mut out = [0u8; 40];
    for (i, &b) in bytes.iter().enumerate() {
        out[i * 2] = HEX_LOWER[(b >> 4) as usize];
        out[i * 2 + 1] = HEX_LOWER[(b & 0x0f) as usize];
    }
    out
}

/// Polymarket L2 HMAC-SHA256 signature for `POLY_SIGNATURE`.
pub fn l2_hmac_signature(
    api_secret: &str,
    timestamp_secs: i64,
    method: &str,
    path: &str,
    body: &str,
) -> Result<String, String> {
    decode_api_secret_with(api_secret, |decoded| {
        let hmac_state = PreparedHmacSha256::new(decoded);
        encode_url_safe_base64_32(&hmac_state.sign_l2(timestamp_secs, method, path, body))
    })
}

/// L2 authentication headers for authenticated Polymarket CLOB REST calls.
pub fn l2_headers(
    signer_address: &[u8; 20],
    creds: &PolymarketApiCredentials,
    timestamp_secs: i64,
    method: &str,
    path: &str,
    body: &str,
) -> Result<[(&'static str, String); 5], String> {
    let mut ts_buf = [0u8; 20];
    let ts_len = format_i64_stack(timestamp_secs, &mut ts_buf);
    let timestamp = std::str::from_utf8(&ts_buf[..ts_len])
        .expect("formatted i64 is ASCII")
        .to_owned();
    let signature = creds.l2_hmac_signature(timestamp_secs, method, path, body);
    Ok([
        ("POLY_ADDRESS", checksum_address(signer_address)),
        ("POLY_SIGNATURE", signature),
        ("POLY_TIMESTAMP", timestamp),
        ("POLY_API_KEY", creds.api_key.clone()),
        ("POLY_PASSPHRASE", creds.passphrase().to_owned()),
    ])
}

/// EIP-55 mixed-case checksummed `0x`-prefixed Ethereum address.
pub fn checksum_address(address: &[u8; 20]) -> String {
    let lower = format_hex_lower_40(address);
    let hash = Keccak256::digest(lower);
    let mut out = String::with_capacity(42);
    out.push_str("0x");
    for (pair, &hb) in lower.chunks_exact(2).zip(hash.iter()) {
        let c0 = pair[0];
        let c1 = pair[1];
        out.push(if c0 >= b'a' && (hb >> 4) >= 8 {
            (c0 - 32) as char
        } else {
            c0 as char
        });
        out.push(if c1 >= b'a' && (hb & 0x0f) >= 8 {
            (c1 - 32) as char
        } else {
            c1 as char
        });
    }
    out
}

/// Parse a `0x`-prefixed 20-byte hex address.
pub fn parse_address(raw: &str) -> Result<[u8; 20], String> {
    let trimmed = raw.trim();
    let hex_str = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .ok_or_else(|| format!("address {raw:?} must start with 0x"))?;
    let bytes = hex::decode(hex_str).map_err(|e| format!("invalid hex address {raw:?}: {e}"))?;
    bytes
        .try_into()
        .map_err(|_| format!("address {raw:?} must be 20 bytes"))
}

/// Parse a `0x`-prefixed 32-byte (`bytes32`) Polymarket builder attribution code.
pub fn parse_builder_code(raw: &str) -> Result<Word, String> {
    let trimmed = raw.trim();
    let hex_str = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .ok_or_else(|| format!("builder_code {raw:?} must start with 0x"))?;
    let bytes =
        hex::decode(hex_str).map_err(|e| format!("invalid hex builder_code {raw:?}: {e}"))?;
    bytes
        .try_into()
        .map_err(|_| format!("builder_code {raw:?} must be 32 bytes"))
}

/// Parse a decimal `uint256` string (such as a Polymarket `token_id`) into a
/// big-endian 32-byte ABI word.
pub fn decimal_u256_to_word(raw: &str) -> Result<Word, String> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty() {
        return Err(format!("invalid uint256 decimal {raw:?}"));
    }

    // Validate and parse 19 decimal digits per chunk (10^19 < u64::MAX) in a
    // single pass into a little-endian `[u64; 4]` limb array on the stack.
    // Defer returning overflow until every byte is validated as an ASCII digit
    // so long inputs with trailing non-digits report the same invalid-decimal
    // error as `BigUint`.
    let mut limbs = [0u64; 4];
    let mut overflow = false;
    let mut idx = 0;
    while idx < bytes.len() {
        let chunk_len = (bytes.len() - idx).min(19);
        let mut chunk_val: u64 = 0;
        for &b in &bytes[idx..idx + chunk_len] {
            let digit = b.wrapping_sub(b'0');
            if digit > 9 {
                return Err(format!("invalid uint256 decimal {raw:?}"));
            }
            chunk_val = chunk_val * 10 + u64::from(digit);
        }
        idx += chunk_len;

        if !overflow {
            let mut carry = u128::from(chunk_val);
            let pow = u128::from(POW10_U64[chunk_len]);
            for limb in &mut limbs {
                let prod = u128::from(*limb) * pow + carry;
                *limb = prod as u64;
                carry = prod >> 64;
            }
            overflow = carry != 0;
        }
    }
    if overflow {
        return Err(format!("uint256 overflow for {raw:?}"));
    }

    let mut word = [0u8; 32];
    word[0..8].copy_from_slice(&limbs[3].to_be_bytes());
    word[8..16].copy_from_slice(&limbs[2].to_be_bytes());
    word[16..24].copy_from_slice(&limbs[1].to_be_bytes());
    word[24..32].copy_from_slice(&limbs[0].to_be_bytes());
    Ok(word)
}

/// Side encoded in Polymarket EIP-712 orders (`0 = BUY`, `1 = SELL`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OrderSide {
    Buy = 0,
    Sell = 1,
}

impl OrderSide {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Buy => "BUY",
            Self::Sell => "SELL",
        }
    }
}

/// Unsigned Polymarket CLOB V2/V3 order fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsignedOrderV2 {
    pub salt: u64,
    pub maker: [u8; 20],
    pub signer: [u8; 20],
    pub token_id: String,
    pub maker_amount: u128,
    pub taker_amount: u128,
    pub side: OrderSide,
    pub signature_type: PolymarketSignatureType,
    pub timestamp_ms: u64,
    pub metadata: Word,
    pub builder: Word,
    /// Out-of-struct expiration (seconds; `0` for GTC/FAK/FOK).
    pub expiration: u64,
}

/// Wire body for the inner `order` object of `POST /order` (CLOB V2/V3).
#[derive(Clone, Debug, Serialize)]
pub struct SignedOrderWire {
    pub salt: u64,
    pub maker: String,
    pub signer: String,
    #[serde(rename = "tokenId")]
    pub token_id: String,
    #[serde(rename = "makerAmount")]
    pub maker_amount: String,
    #[serde(rename = "takerAmount")]
    pub taker_amount: String,
    pub side: &'static str,
    pub expiration: String,
    #[serde(rename = "signatureType")]
    pub signature_type: u8,
    pub timestamp: String,
    pub metadata: String,
    pub builder: String,
    pub signature: String,
}

/// Complete `POST /order` request body.
#[derive(Clone, Debug, Serialize)]
pub struct PostOrderBody {
    pub order: SignedOrderWire,
    #[serde(rename = "orderType")]
    pub order_type: &'static str,
    pub owner: String,
    #[serde(rename = "postOnly", skip_serializing_if = "Option::is_none")]
    pub post_only: Option<bool>,
    #[serde(rename = "deferExec", skip_serializing_if = "Option::is_none")]
    pub defer_exec: Option<bool>,
}

/// Polymarket CLOB signer: holds the strategy's secp256k1 key, funder address,
/// signature type, chain ID, precomputed EIP-712 domain separators and type
/// hashes, and cached EIP-55 checksum addresses.
#[derive(Clone)]
pub struct PolymarketSigner {
    key: EvmLocalSigner,
    funder: [u8; 20],
    funder_checksum: String,
    signer_checksum: String,
    signature_type: PolymarketSignatureType,
    chain_id: u64,
    order_v2_type_hash: Word,
    ctf_v2_domain_sep: Word,
    neg_risk_v2_domain_sep: Word,
    exchange_v3_domain_sep: Word,
    clob_auth_domain_sep: Word,
    clob_auth_type_hash: Word,
    clob_auth_message_hash: Word,
    solady_type_hash: Word,
    deposit_wallet_name_hash: Word,
    deposit_wallet_version_hash: Word,
}

impl PolymarketSigner {
    pub fn new(
        private_key_hex: &str,
        funder: Option<&str>,
        signature_type: PolymarketSignatureType,
        chain_id: u64,
    ) -> Result<Self, String> {
        let key = EvmLocalSigner::from_private_key_hex(private_key_hex)
            .map_err(|e| format!("invalid Polymarket private key: {e}"))?;
        let key_addr = key.address();
        let funder = funder.map(str::trim).filter(|s| !s.is_empty());
        let funder_addr = match (funder, signature_type) {
            (None, PolymarketSignatureType::Eoa) => key_addr,
            (Some(raw), PolymarketSignatureType::Eoa) => {
                let parsed = parse_address(raw)?;
                if parsed != key_addr {
                    return Err(format!(
                        "funder_address {} differs from EOA signer {} (set signature_type to proxy, gnosis_safe, or poly1271 for smart wallets)",
                        checksum_address(&parsed),
                        checksum_address(&key_addr),
                    ));
                }
                parsed
            }
            (Some(raw), _) => {
                let parsed = parse_address(raw)?;
                if parsed == key_addr {
                    return Err(format!(
                        "smart-wallet signature_type {signature_type:?} requires funder_address distinct from signer {}",
                        checksum_address(&key_addr),
                    ));
                }
                parsed
            }
            (None, _) => {
                return Err(format!(
                    "funder_address is required for signature_type {signature_type:?}"
                ));
            }
        };
        let funder_checksum = checksum_address(&funder_addr);
        let signer_checksum = checksum_address(&key_addr);
        let ctf_v2_domain_sep = compute_order_domain_separator(
            ORDER_DOMAIN_NAME,
            ORDER_DOMAIN_VERSION_V2,
            chain_id,
            &CTF_EXCHANGE_V2,
        );
        let neg_risk_v2_domain_sep = compute_order_domain_separator(
            ORDER_DOMAIN_NAME,
            ORDER_DOMAIN_VERSION_V2,
            chain_id,
            &NEG_RISK_EXCHANGE_V2,
        );
        let exchange_v3_domain_sep = compute_order_domain_separator(
            ORDER_DOMAIN_NAME,
            ORDER_DOMAIN_VERSION_V3,
            chain_id,
            &EXCHANGE_V3,
        );
        let clob_auth_domain_sep = struct_hash_with_type_hash(
            &keccak_signature(CLOB_AUTH_DOMAIN_TYPE),
            &[
                keccak_signature(CLOB_AUTH_DOMAIN_NAME),
                keccak_signature(CLOB_AUTH_DOMAIN_VERSION),
                uint_word(u128::from(chain_id)),
            ],
        );
        Ok(Self {
            key,
            funder: funder_addr,
            funder_checksum,
            signer_checksum,
            signature_type,
            chain_id,
            order_v2_type_hash: keccak_signature(ORDER_V2_TYPE),
            ctf_v2_domain_sep,
            neg_risk_v2_domain_sep,
            exchange_v3_domain_sep,
            clob_auth_domain_sep,
            clob_auth_type_hash: keccak_signature(CLOB_AUTH_TYPE),
            clob_auth_message_hash: keccak_signature(CLOB_AUTH_MESSAGE),
            solady_type_hash: keccak_signature(SOLADY_TYPE_STRING),
            deposit_wallet_name_hash: keccak_signature(DEPOSIT_WALLET_NAME),
            deposit_wallet_version_hash: keccak_signature(DEPOSIT_WALLET_VERSION),
        })
    }

    /// The EOA signing key's 20-byte address (used for `POLY_ADDRESS` L2 header).
    pub fn signer_address(&self) -> [u8; 20] {
        self.key.address()
    }

    /// The funder / maker address that holds collateral and outcome shares.
    pub fn funder_address(&self) -> [u8; 20] {
        self.funder
    }

    /// Cached EIP-55 checksummed EOA signing address (for `POLY_ADDRESS`).
    pub fn checksum_signer_address(&self) -> &str {
        &self.signer_checksum
    }

    /// Cached EIP-55 checksummed funder / maker address.
    pub fn checksum_funder_address(&self) -> &str {
        &self.funder_checksum
    }

    pub fn signature_type(&self) -> PolymarketSignatureType {
        self.signature_type
    }

    pub fn chain_id(&self) -> u64 {
        self.chain_id
    }

    /// Address placed in the V2/V3 `Order.signer` field. For `Poly1271` deposit
    /// wallets this is the deposit wallet (`funder`); otherwise the EOA signer.
    pub fn order_signer_address(&self) -> [u8; 20] {
        match self.signature_type {
            PolymarketSignatureType::Poly1271 => self.funder,
            _ => self.key.address(),
        }
    }

    /// L1 EIP-712 `ClobAuth` signature (`0x`-prefixed 65-byte hex).
    pub fn sign_clob_auth(&self, timestamp_secs: i64, nonce: u64) -> Result<String, String> {
        let mut ts_buf = [0u8; 20];
        let ts_len = format_i64_stack(timestamp_secs, &mut ts_buf);
        let struct_h = struct_hash_with_type_hash(
            &self.clob_auth_type_hash,
            &[
                address_word(&self.key.address()),
                Keccak256::digest(&ts_buf[..ts_len]).into(),
                uint_word(u128::from(nonce)),
                self.clob_auth_message_hash,
            ],
        );
        let digest = typed_data_digest(&self.clob_auth_domain_sep, &struct_h);
        let sig = self
            .key
            .sign_digest(&digest)
            .map_err(|e| format!("failed to sign ClobAuth: {e}"))?;
        Ok(encode_hex_0x(&sig))
    }

    /// Sign a Polymarket V2 (CTF Exchange V2 / NegRisk V2) or V3 (ExchangeV3) order.
    pub fn sign_order_v2(
        &self,
        order: &UnsignedOrderV2,
        neg_risk: bool,
        use_v3: bool,
    ) -> Result<SignedOrderWire, String> {
        let domain_sep = if use_v3 {
            &self.exchange_v3_domain_sep
        } else if neg_risk {
            &self.neg_risk_v2_domain_sep
        } else {
            &self.ctf_v2_domain_sep
        };
        let token_id_word = decimal_u256_to_word(&order.token_id)?;
        let contents_hash = struct_hash_with_type_hash(
            &self.order_v2_type_hash,
            &[
                uint_word(u128::from(order.salt)),
                address_word(&order.maker),
                address_word(&order.signer),
                token_id_word,
                uint_word(order.maker_amount),
                uint_word(order.taker_amount),
                uint_word(u128::from(order.side as u8)),
                uint_word(u128::from(order.signature_type.as_u8())),
                uint_word(u128::from(order.timestamp_ms)),
                order.metadata,
                order.builder,
            ],
        );

        let signature = if order.signature_type == PolymarketSignatureType::Poly1271 {
            self.sign_poly1271(domain_sep, &contents_hash, &order.signer)?
        } else {
            let digest = typed_data_digest(domain_sep, &contents_hash);
            let sig = self
                .key
                .sign_digest(&digest)
                .map_err(|e| format!("failed to sign Polymarket order: {e}"))?;
            encode_hex_0x(&sig)
        };

        let maker = if order.maker == self.funder {
            self.funder_checksum.clone()
        } else {
            checksum_address(&order.maker)
        };
        let signer = if order.signer == self.key.address() {
            self.signer_checksum.clone()
        } else if order.signer == self.funder {
            self.funder_checksum.clone()
        } else {
            checksum_address(&order.signer)
        };
        let mut u64_buf = [0u8; 20];
        let exp_len = format_u64_stack(order.expiration, &mut u64_buf);
        let expiration = std::str::from_utf8(&u64_buf[..exp_len])
            .expect("formatted u64 is ASCII")
            .to_owned();
        let ts_ms_len = format_u64_stack(order.timestamp_ms, &mut u64_buf);
        let timestamp = std::str::from_utf8(&u64_buf[..ts_ms_len])
            .expect("formatted u64 is ASCII")
            .to_owned();
        let mut u128_buf = [0u8; 39];
        let maker_amt_len = format_u128_stack(order.maker_amount, &mut u128_buf);
        let maker_amount = std::str::from_utf8(&u128_buf[..maker_amt_len])
            .expect("formatted u128 is ASCII")
            .to_owned();
        let taker_amt_len = format_u128_stack(order.taker_amount, &mut u128_buf);
        let taker_amount = std::str::from_utf8(&u128_buf[..taker_amt_len])
            .expect("formatted u128 is ASCII")
            .to_owned();

        Ok(SignedOrderWire {
            salt: order.salt,
            maker,
            signer,
            token_id: order.token_id.clone(),
            maker_amount,
            taker_amount,
            side: order.side.as_str(),
            expiration,
            signature_type: order.signature_type.as_u8(),
            timestamp,
            metadata: encode_hex_0x(&order.metadata),
            builder: encode_hex_0x(&order.builder),
            signature,
        })
    }

    /// ERC-7739 / Solady wrapped signature for Polymarket Deposit Wallets (`Poly1271`).
    fn sign_poly1271(
        &self,
        app_domain_sep: &Word,
        contents_hash: &Word,
        deposit_wallet: &[u8; 20],
    ) -> Result<String, String> {
        let typed_data_sign_hash = struct_hash_with_type_hash(
            &self.solady_type_hash,
            &[
                *contents_hash,
                self.deposit_wallet_name_hash,
                self.deposit_wallet_version_hash,
                uint_word(u128::from(self.chain_id)),
                address_word(deposit_wallet),
                [0u8; 32],
            ],
        );
        let digest = typed_data_digest(app_domain_sep, &typed_data_sign_hash);
        let inner = self
            .key
            .sign_digest(&digest)
            .map_err(|e| format!("failed to sign Poly1271 order: {e}"))?;
        let type_bytes = ORDER_V2_TYPE.as_bytes();
        let type_len = u16::try_from(type_bytes.len())
            .map_err(|_| "ORDER_V2_TYPE exceeds u16 length".to_owned())?;
        let mut out = String::with_capacity(2 + 130 + 64 + 64 + type_bytes.len() * 2 + 4);
        out.push_str("0x");
        push_hex(&mut out, &inner);
        push_hex(&mut out, app_domain_sep);
        push_hex(&mut out, contents_hash);
        push_hex(&mut out, type_bytes);
        push_hex(&mut out, &type_len.to_be_bytes());
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Well-known Hardhat/Anvil account #0 private key used in `rs-clob-client-v2` tests.
    const TEST_PRIVATE_KEY: &str =
        "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

    /// Byte-for-byte parity against `Polymarket/rs-clob-client-v2` `auth::tests::l1_headers_should_succeed`.
    #[test]
    fn l1_clob_auth_matches_rs_clob_client_v2_vector() {
        let signer = PolymarketSigner::new(
            TEST_PRIVATE_KEY,
            None,
            PolymarketSignatureType::Eoa,
            AMOY_CHAIN_ID,
        )
        .unwrap();
        assert_eq!(
            checksum_address(&signer.signer_address()),
            "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"
        );
        let sig = signer.sign_clob_auth(10_000_000, 23).unwrap();
        assert_eq!(
            sig,
            "0xf62319a987514da40e57e2f4d7529f7bac38f0355bd88bb5adbb3768d80de6c1682518e0af677d5260366425f4361e7b70c25ae232aff0ab2331e2b164a1aedc1b"
        );
    }

    /// Byte-for-byte parity against `Polymarket/rs-clob-client-v2` `auth::tests::l2_headers_should_succeed`
    /// and `auth::tests::hmac_succeeds`.
    #[test]
    fn l2_hmac_matches_rs_clob_client_v2_vectors() {
        let secret = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        let sig_get = l2_hmac_signature(secret, 1, "GET", "/", "").unwrap();
        assert_eq!(sig_get, "eHaylCwqRSOa2LFD77Nt_SaTpbsxzN8eTEI3LryhEj4=");

        let sig_post = l2_hmac_signature(
            secret,
            1_000_000,
            "test-sign",
            "/orders",
            r#"{"hash":"0x123"}"#,
        )
        .unwrap();
        assert_eq!(sig_post, "4gJVbox-R6XlDK4nlaicig0_ANVL1qdcahiL8CXfXLM=");
    }

    #[test]
    fn signs_v2_order_deterministically_and_formats_wire_json() {
        let signer = PolymarketSigner::new(
            TEST_PRIVATE_KEY,
            None,
            PolymarketSignatureType::Eoa,
            POLYGON_CHAIN_ID,
        )
        .unwrap();
        let order = UnsignedOrderV2 {
            salt: 123456789,
            maker: signer.funder_address(),
            signer: signer.order_signer_address(),
            token_id: "680365523289402212777539161929193033256950430613224179496882687630311948288"
                .to_owned(),
            maker_amount: 5_000_000,
            taker_amount: 10_000_000,
            side: OrderSide::Buy,
            signature_type: PolymarketSignatureType::Eoa,
            timestamp_ms: 1_796_977_860_000,
            metadata: [0u8; 32],
            builder: [0u8; 32],
            expiration: 0,
        };
        let signed_std = signer.sign_order_v2(&order, false, false).unwrap();
        let signed_neg = signer.sign_order_v2(&order, true, false).unwrap();
        let signed_v3 = signer.sign_order_v2(&order, false, true).unwrap();

        // Different verifying contracts / versions must produce distinct signatures,
        // and each signature must match signing the independently-computed raw
        // EIP-712 Keccak256 digest byte-for-byte.
        let raw_key = EvmLocalSigner::from_private_key_hex(TEST_PRIVATE_KEY).unwrap();
        let expected_signer = signer.signer_address();
        let sign_raw = |digest: [u8; 32]| -> String {
            format!("0x{}", hex::encode(raw_key.sign_digest(&digest).unwrap()))
        };
        let raw_domain = |ver: &str, contract: [u8; 20]| -> [u8; 32] {
            let mut buf = Vec::with_capacity(5 * 32);
            buf.extend_from_slice(&Keccak256::digest(
                b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)",
            ));
            buf.extend_from_slice(&Keccak256::digest(b"Polymarket CTF Exchange"));
            buf.extend_from_slice(&Keccak256::digest(ver.as_bytes()));
            buf.extend_from_slice(&uint_word(u128::from(POLYGON_CHAIN_ID)));
            buf.extend_from_slice(&address_word(&contract));
            Keccak256::digest(&buf).into()
        };
        let raw_order_hash: [u8; 32] = {
            let mut buf = Vec::with_capacity(12 * 32);
            buf.extend_from_slice(&Keccak256::digest(ORDER_V2_TYPE.as_bytes()));
            buf.extend_from_slice(&uint_word(123456789));
            buf.extend_from_slice(&address_word(&expected_signer));
            buf.extend_from_slice(&address_word(&expected_signer));
            buf.extend_from_slice(&decimal_u256_to_word(&order.token_id).unwrap());
            buf.extend_from_slice(&uint_word(5_000_000));
            buf.extend_from_slice(&uint_word(10_000_000));
            buf.extend_from_slice(&uint_word(0)); // BUY
            buf.extend_from_slice(&uint_word(0)); // EOA
            buf.extend_from_slice(&uint_word(1_796_977_860_000));
            buf.extend_from_slice(&[0u8; 32]);
            buf.extend_from_slice(&[0u8; 32]);
            Keccak256::digest(&buf).into()
        };
        let raw_eip712 = |dom: [u8; 32], st: [u8; 32]| -> [u8; 32] {
            let mut buf = [0u8; 66];
            buf[0] = 0x19;
            buf[1] = 0x01;
            buf[2..34].copy_from_slice(&dom);
            buf[34..66].copy_from_slice(&st);
            Keccak256::digest(buf).into()
        };

        assert_eq!(
            signed_std.signature,
            sign_raw(raw_eip712(raw_domain("2", CTF_EXCHANGE_V2), raw_order_hash))
        );
        assert_eq!(
            signed_neg.signature,
            sign_raw(raw_eip712(
                raw_domain("2", NEG_RISK_EXCHANGE_V2),
                raw_order_hash
            ))
        );
        assert_eq!(
            signed_v3.signature,
            sign_raw(raw_eip712(raw_domain("3", EXCHANGE_V3), raw_order_hash))
        );
        assert_ne!(signed_std.signature, signed_neg.signature);
        assert_ne!(signed_std.signature, signed_v3.signature);
        assert_eq!(signed_std.salt, 123456789);
        assert_eq!(signed_std.side, "BUY");
        assert_eq!(signed_std.signature_type, 0);

        // Verify JSON serialization matches Polymarket CLOB V2 wire schema.
        let body = PostOrderBody {
            order: signed_std,
            order_type: "GTC",
            owner: "00000000-0000-0000-0000-000000000000".to_owned(),
            post_only: Some(true),
            defer_exec: None,
        };
        let val = serde_json::to_value(&body).unwrap();
        assert_eq!(val["orderType"], "GTC");
        assert_eq!(val["postOnly"], true);
        assert!(val.get("deferExec").is_none());
        assert_eq!(val["order"]["salt"], 123456789);
        assert_eq!(val["order"]["makerAmount"], "5000000");
        assert_eq!(val["order"]["takerAmount"], "10000000");
        assert_eq!(val["order"]["expiration"], "0");
    }

    #[test]
    fn signs_poly1271_deposit_wallet_order() {
        let funder = "0x1111111111111111111111111111111111111111";
        let signer = PolymarketSigner::new(
            TEST_PRIVATE_KEY,
            Some(funder),
            PolymarketSignatureType::Poly1271,
            POLYGON_CHAIN_ID,
        )
        .unwrap();
        assert_eq!(signer.order_signer_address(), signer.funder_address());
        let order = UnsignedOrderV2 {
            salt: 42,
            maker: signer.funder_address(),
            signer: signer.order_signer_address(),
            token_id: "12345".to_owned(),
            maker_amount: 1_000_000,
            taker_amount: 2_000_000,
            side: OrderSide::Sell,
            signature_type: PolymarketSignatureType::Poly1271,
            timestamp_ms: 1_796_977_860_000,
            metadata: [0u8; 32],
            builder: [0u8; 32],
            expiration: 0,
        };
        let signed = signer.sign_order_v2(&order, false, false).unwrap();
        assert_eq!(signed.signature_type, 3);
        // Verify exact Solady ERC-7739 binary layout:
        //   inner_sig(65) || app_domain_sep(32) || contents_hash(32) || ORDER_V2_TYPE || len_u16_be(2)
        let raw = hex::decode(signed.signature.strip_prefix("0x").unwrap()).unwrap();
        let type_bytes = ORDER_V2_TYPE.as_bytes();
        assert_eq!(raw.len(), 65 + 32 + 32 + type_bytes.len() + 2);
        let embedded_app_dom = &raw[65..97];
        let embedded_contents = &raw[97..129];
        assert_eq!(&raw[129..129 + type_bytes.len()], type_bytes);
        let tail_len = u16::from_be_bytes([raw[raw.len() - 2], raw[raw.len() - 1]]) as usize;
        assert_eq!(tail_len, type_bytes.len());

        // Independently recompute ERC-7739 TypedDataSign digest and verify inner signature.
        let mut tds_buf = Vec::with_capacity(7 * 32);
        tds_buf.extend_from_slice(&Keccak256::digest(SOLADY_TYPE_STRING.as_bytes()));
        tds_buf.extend_from_slice(embedded_contents);
        tds_buf.extend_from_slice(&Keccak256::digest(b"DepositWallet"));
        tds_buf.extend_from_slice(&Keccak256::digest(b"1"));
        tds_buf.extend_from_slice(&uint_word(u128::from(POLYGON_CHAIN_ID)));
        tds_buf.extend_from_slice(&address_word(&signer.funder_address()));
        tds_buf.extend_from_slice(&[0u8; 32]);
        let tds_hash: [u8; 32] = Keccak256::digest(&tds_buf).into();

        let mut preimage = [0u8; 66];
        preimage[0] = 0x19;
        preimage[1] = 0x01;
        preimage[2..34].copy_from_slice(embedded_app_dom);
        preimage[34..66].copy_from_slice(&tds_hash);
        let digest: [u8; 32] = Keccak256::digest(preimage).into();

        let raw_key = EvmLocalSigner::from_private_key_hex(TEST_PRIVATE_KEY).unwrap();
        let expected_inner = raw_key.sign_digest(&digest).unwrap();
        assert_eq!(&raw[..65], expected_inner.as_slice());
    }

    #[test]
    fn rejects_invalid_funder_and_signature_type_combinations() {
        assert!(
            PolymarketSigner::new(
                TEST_PRIVATE_KEY,
                Some("0x1111111111111111111111111111111111111111"),
                PolymarketSignatureType::Eoa,
                POLYGON_CHAIN_ID,
            )
            .is_err()
        );
        assert!(
            PolymarketSigner::new(
                TEST_PRIVATE_KEY,
                None,
                PolymarketSignatureType::GnosisSafe,
                POLYGON_CHAIN_ID,
            )
            .is_err()
        );
        assert!(
            PolymarketSigner::new(
                TEST_PRIVATE_KEY,
                Some("0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"),
                PolymarketSignatureType::Proxy,
                POLYGON_CHAIN_ID,
            )
            .is_err()
        );
    }

    #[test]
    fn credentials_debug_redacts_secrets() {
        let creds = PolymarketApiCredentials::new(
            "00000000-0000-0000-0000-000000000000".to_owned(),
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned(),
            "super-secret-passphrase".to_owned(),
        )
        .unwrap();
        let dbg = format!("{creds:?}");
        assert!(!dbg.contains("AAAA"));
        assert!(!dbg.contains("super-secret-passphrase"));
    }

    #[test]
    fn parse_builder_code_accepts_valid_hex_and_rejects_malformed() {
        let lower = "0x0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let upper_ws = "  0X0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF \n";
        let expected: Word = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab,
            0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67,
            0x89, 0xab, 0xcd, 0xef,
        ];
        assert_eq!(parse_builder_code(lower).unwrap(), expected);
        assert_eq!(parse_builder_code(upper_ws).unwrap(), expected);
        assert_eq!(
            parse_builder_code(&format!("0x{}", "00".repeat(32))).unwrap(),
            [0u8; 32]
        );

        for bad in [
            "",
            "   ",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "0x1111111111111111111111111111111111111111",
            &format!("0x{}", "aa".repeat(31)),
            &format!("0x{}", "aa".repeat(33)),
            &format!("0x{}zz", "aa".repeat(31)),
        ] {
            assert!(parse_builder_code(bad).is_err(), "expected err for {bad:?}");
        }
    }

    #[test]
    fn signs_v2_order_with_non_zero_builder_code() {
        let builder_hex = "0x0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let builder_word = parse_builder_code(builder_hex).unwrap();
        let signer = PolymarketSigner::new(
            TEST_PRIVATE_KEY,
            None,
            PolymarketSignatureType::Eoa,
            POLYGON_CHAIN_ID,
        )
        .unwrap();
        let token_id =
            "680365523289402212777539161929193033256950430613224179496882687630311948288"
                .to_owned();
        let zero_order = UnsignedOrderV2 {
            salt: 123456789,
            maker: signer.funder_address(),
            signer: signer.order_signer_address(),
            token_id: token_id.clone(),
            maker_amount: 5_000_000,
            taker_amount: 10_000_000,
            side: OrderSide::Buy,
            signature_type: PolymarketSignatureType::Eoa,
            timestamp_ms: 1_796_977_860_000,
            metadata: [0u8; 32],
            builder: [0u8; 32],
            expiration: 0,
        };
        let mut attributed_order = zero_order.clone();
        attributed_order.builder = builder_word;

        let signed_zero = signer.sign_order_v2(&zero_order, false, false).unwrap();
        let signed_attr = signer
            .sign_order_v2(&attributed_order, false, false)
            .unwrap();

        assert_eq!(signed_attr.builder, builder_hex);
        assert_ne!(signed_attr.signature, signed_zero.signature);

        let expected_signer = signer.signer_address();
        let mut buf = Vec::with_capacity(12 * 32);
        buf.extend_from_slice(&Keccak256::digest(ORDER_V2_TYPE.as_bytes()));
        buf.extend_from_slice(&uint_word(123456789));
        buf.extend_from_slice(&address_word(&expected_signer));
        buf.extend_from_slice(&address_word(&expected_signer));
        buf.extend_from_slice(&decimal_u256_to_word(&token_id).unwrap());
        buf.extend_from_slice(&uint_word(5_000_000));
        buf.extend_from_slice(&uint_word(10_000_000));
        buf.extend_from_slice(&uint_word(0));
        buf.extend_from_slice(&uint_word(0));
        buf.extend_from_slice(&uint_word(1_796_977_860_000));
        buf.extend_from_slice(&[0u8; 32]);
        buf.extend_from_slice(&builder_word);
        let raw_order_hash: [u8; 32] = Keccak256::digest(&buf).into();

        let mut dom_buf = Vec::with_capacity(5 * 32);
        dom_buf.extend_from_slice(&Keccak256::digest(
            b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)",
        ));
        dom_buf.extend_from_slice(&Keccak256::digest(b"Polymarket CTF Exchange"));
        dom_buf.extend_from_slice(&Keccak256::digest(b"2"));
        dom_buf.extend_from_slice(&uint_word(u128::from(POLYGON_CHAIN_ID)));
        dom_buf.extend_from_slice(&address_word(&CTF_EXCHANGE_V2));
        let dom_sep: [u8; 32] = Keccak256::digest(&dom_buf).into();

        let mut preimage = [0u8; 66];
        preimage[0] = 0x19;
        preimage[1] = 0x01;
        preimage[2..34].copy_from_slice(&dom_sep);
        preimage[34..66].copy_from_slice(&raw_order_hash);
        let digest: [u8; 32] = Keccak256::digest(preimage).into();
        let raw_key = EvmLocalSigner::from_private_key_hex(TEST_PRIVATE_KEY).unwrap();
        let expected_sig = format!("0x{}", hex::encode(raw_key.sign_digest(&digest).unwrap()));
        assert_eq!(signed_attr.signature, expected_sig);
    }

    #[test]
    fn decimal_u256_to_word_matches_biguint_across_boundaries() {
        use num_bigint::BigUint;
        use std::str::FromStr;

        let cases = [
            "0",
            "1",
            "9",
            "10",
            "42",
            "18446744073709551615",
            "18446744073709551616",
            "340282366920938463463374607431768211455",
            "340282366920938463463374607431768211456",
            "6277101735386680763835789423207666416102355444464034512896",
            "680365523289402212777539161929193033256950430613224179496882687630311948288",
            "115792089237316195423570985008687907853269984665640564039457584007913129639935",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000123",
            "  00042  ",
        ];
        for raw in cases {
            let expected_big = BigUint::from_str(raw.trim()).unwrap();
            let expected_bytes = expected_big.to_bytes_be();
            let mut expected = [0u8; 32];
            expected[32 - expected_bytes.len()..].copy_from_slice(&expected_bytes);
            assert_eq!(
                decimal_u256_to_word(raw).unwrap(),
                expected,
                "mismatch for {raw:?}"
            );
        }

        // 2^256 and malformed inputs must fail.
        for bad in [
            "",
            "   ",
            "-1",
            "+1",
            "12a",
            "12.34",
            "115792089237316195423570985008687907853269984665640564039457584007913129639936",
            "9999999999999999999999999999999999999999999999999999999999999999999999999999999999",
        ] {
            assert!(
                decimal_u256_to_word(bad).is_err(),
                "expected err for {bad:?}"
            );
        }

        // Long inputs with trailing non-digits must report invalid decimal rather than
        // overflow (matching the original `BigUint` validation order).
        let long_non_digit = format!("{}a", "9".repeat(80));
        assert!(
            decimal_u256_to_word(&long_non_digit)
                .unwrap_err()
                .starts_with("invalid uint256 decimal")
        );
        let long_overflow = "9".repeat(80);
        assert!(
            decimal_u256_to_word(&long_overflow)
                .unwrap_err()
                .starts_with("uint256 overflow")
        );
    }

    #[test]
    fn poly1271_sign_order_matches_checksum_for_default_and_custom_addresses() {
        let funder_hex = "0x1111111111111111111111111111111111111111";
        let signer = PolymarketSigner::new(
            TEST_PRIVATE_KEY,
            Some(funder_hex),
            PolymarketSignatureType::Poly1271,
            POLYGON_CHAIN_ID,
        )
        .unwrap();
        assert_ne!(signer.funder_address(), signer.signer_address());
        assert_eq!(signer.order_signer_address(), signer.funder_address());

        let base_order = UnsignedOrderV2 {
            salt: 77,
            maker: signer.funder_address(),
            signer: signer.order_signer_address(),
            token_id: "12345".to_owned(),
            maker_amount: 1_000_000,
            taker_amount: 2_000_000,
            side: OrderSide::Buy,
            signature_type: PolymarketSignatureType::Poly1271,
            timestamp_ms: 1_796_977_860_000,
            metadata: [0u8; 32],
            builder: [0u8; 32],
            expiration: 0,
        };
        let signed_default = signer.sign_order_v2(&base_order, false, false).unwrap();
        assert_eq!(signed_default.maker, checksum_address(&base_order.maker));
        assert_eq!(signed_default.signer, checksum_address(&base_order.signer));
        assert_eq!(signed_default.signer, signer.checksum_funder_address());
        assert_ne!(signed_default.signer, signer.checksum_signer_address());

        let mut eoa_signer_order = base_order.clone();
        eoa_signer_order.signer = signer.signer_address();
        let signed_eoa = signer
            .sign_order_v2(&eoa_signer_order, false, false)
            .unwrap();
        assert_eq!(signed_eoa.maker, checksum_address(&eoa_signer_order.maker));
        assert_eq!(
            signed_eoa.signer,
            checksum_address(&eoa_signer_order.signer)
        );
        assert_eq!(signed_eoa.signer, signer.checksum_signer_address());

        let alt_addr = parse_address("0x3333333333333333333333333333333333333333").unwrap();
        let mut alt_order = base_order;
        alt_order.maker = alt_addr;
        alt_order.signer = alt_addr;
        let signed_alt = signer.sign_order_v2(&alt_order, false, false).unwrap();
        assert_eq!(signed_alt.maker, checksum_address(&alt_addr));
        assert_eq!(signed_alt.signer, checksum_address(&alt_addr));
    }

    #[test]
    fn l2_hmac_variants_headers_and_custom_order_addresses_match_reference() {
        use crate::signing::hmac;
        use base64::engine::general_purpose::URL_SAFE;

        // 1. Standard base64 (+/), unpadded, and >96-byte secrets match generic HMAC-SHA256.
        let long_secret = URL_SAFE.encode(vec![0x5a; 96]);
        let heap_secret = URL_SAFE.encode(vec![0x5a; 99]);
        let std_b64_secret = base64::engine::general_purpose::STANDARD.encode([
            0xfb, 0xff, 0xfe, 0xbf, 0xbe, 0x7e, 0x3f, 0x3e, 0x3f, 0x3e, 0xfb, 0xff, 0xfe, 0xbf,
            0xbe, 0x7e, 0x3f, 0x3e, 0x3f, 0x3e,
        ]);
        assert!(std_b64_secret.contains('+') && std_b64_secret.contains('/'));
        let secrets = [
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            std_b64_secret.as_str(),
            long_secret.as_str(),
            heap_secret.as_str(),
        ];
        let bodies = [
            "",
            r#"{"order":{"salt":42,"side":"BUY"}}"#,
            "{'order':{'salt':42,'side':'BUY'}}",
            "'",
            "''",
        ];
        for secret in secrets {
            let creds = PolymarketApiCredentials::new(
                "key-1".to_owned(),
                secret.to_owned(),
                "pass-1".to_owned(),
            )
            .unwrap();
            for body in bodies {
                for ts in [0i64, 1, -1, 1_796_977_860, i64::MIN] {
                    let expected = URL_SAFE.encode(hmac::<Sha256>(
                        &decode_api_secret_with(secret, |b| b.to_vec()).unwrap(),
                        format!("{ts}POST/order{}", body.replace('\'', "\"")).as_bytes(),
                    ));
                    assert_eq!(
                        l2_hmac_signature(secret, ts, "POST", "/order", body).unwrap(),
                        expected
                    );
                    assert_eq!(
                        creds.l2_hmac_signature(ts, "POST", "/order", body),
                        expected
                    );
                }
            }
        }

        // 2. `l2_headers` and `PolymarketApiCredentials::l2_headers` agree byte-for-byte.
        let creds = PolymarketApiCredentials::new(
            "00000000-0000-0000-0000-000000000000".to_owned(),
            secrets[0].to_owned(),
            "passphrase-1".to_owned(),
        )
        .unwrap();
        let addr = [0xab; 20];
        let h1 = l2_headers(&addr, &creds, 1_796_977_860, "GET", "/book", "{'a':1}").unwrap();
        let h2 = creds.l2_headers(
            &checksum_address(&addr),
            1_796_977_860,
            "GET",
            "/book",
            "{'a':1}",
        );
        assert_eq!(h1, h2);

        // 3. `sign_order_v2` with non-default maker/signer matches direct checksum computation.
        let signer = PolymarketSigner::new(
            TEST_PRIVATE_KEY,
            Some("0x1111111111111111111111111111111111111111"),
            PolymarketSignatureType::Poly1271,
            POLYGON_CHAIN_ID,
        )
        .unwrap();
        let alt_addr = parse_address("0x2222222222222222222222222222222222222222").unwrap();
        let order = UnsignedOrderV2 {
            salt: 99,
            maker: alt_addr,
            signer: alt_addr,
            token_id: "42".to_owned(),
            maker_amount: 1_000_000,
            taker_amount: 2_000_000,
            side: OrderSide::Sell,
            signature_type: PolymarketSignatureType::Poly1271,
            timestamp_ms: 1_796_977_860_123,
            metadata: [0x11; 32],
            builder: [0x22; 32],
            expiration: 1_900_000_000,
        };
        let signed = signer.sign_order_v2(&order, true, true).unwrap();
        assert_eq!(signed.maker, checksum_address(&alt_addr));
        assert_eq!(signed.signer, checksum_address(&alt_addr));
        assert_eq!(signed.expiration, "1900000000");
        assert_eq!(signed.timestamp, "1796977860123");
        assert_eq!(signed.maker_amount, "1000000");
        assert_eq!(signed.taker_amount, "2000000");
        assert_eq!(signed.metadata, format!("0x{}", hex::encode([0x11; 32])));
        assert_eq!(signed.builder, format!("0x{}", hex::encode([0x22; 32])));
    }
}
