use super::{OsRng, SignError, Signer};
use std::fmt;
use sui_crypto::SuiSigner;
use sui_crypto::ed25519::Ed25519PrivateKey;
use sui_sdk_types::{Address, Ed25519PublicKey, SignatureScheme, Transaction, UserSignature};

/// A classical Ed25519 signing key held in memory (scheme flag `0x00`).
pub struct Ed25519Signer {
    key: Ed25519PrivateKey,
    key_address: Address,
    sender: Address,
}

impl Ed25519Signer {
    /// Generate a fresh Ed25519 key from the operating system CSPRNG.
    pub fn generate() -> Result<Self, SignError> {
        let mut seed = zeroize::Zeroizing::new([0u8; Ed25519PrivateKey::LENGTH]);
        OsRng::fill_bytes_checked(&mut *seed)?;
        Ok(Self::from_secret_key(*seed))
    }

    /// A signer for the 32-byte secret key the caller supplies.
    pub fn from_secret_key(mut secret_key: [u8; 32]) -> Self {
        let key = Ed25519PrivateKey::new(secret_key);
        zeroize::Zeroize::zeroize(&mut secret_key);
        Self::from_private_key(key)
    }

    /// Decode a Bech32 `suiprivkey` string (`0x00 || secret_key`).
    pub fn from_suiprivkey(s: &str) -> Result<Self, SignError> {
        let key = Ed25519PrivateKey::from_suiprivkey(s)
            .map_err(|err| SignError(format!("invalid ed25519 suiprivkey: {err}")))?;
        Ok(Self::from_private_key(key))
    }

    /// Encode this private key as a Bech32 `suiprivkey` string (`0x00 || secret_key`).
    pub fn to_suiprivkey(&self) -> Result<String, SignError> {
        self.key
            .to_suiprivkey()
            .map_err(|err| SignError(format!("cannot encode ed25519 suiprivkey: {err}")))
    }

    /// Decode a legacy `sui.keystore` Base64 string (`0x00 || secret_key`).
    pub fn from_base64(s: &str) -> Result<Self, SignError> {
        let key = Ed25519PrivateKey::from_base64(s)
            .map_err(|err| SignError(format!("invalid ed25519 base64 key: {err}")))?;
        Ok(Self::from_private_key(key))
    }

    /// Encode this private key as a legacy `sui.keystore` Base64 string (`0x00 || secret_key`).
    pub fn to_base64(&self) -> String {
        self.key.to_base64()
    }

    /// The 32-byte Ed25519 public key.
    pub fn public_key(&self) -> Ed25519PublicKey {
        self.key.public_key()
    }

    /// The Sui address derived directly from this Ed25519 key (`BLAKE2b-256(0x00 || pk)`).
    pub fn key_address(&self) -> Address {
        self.key_address
    }

    /// Sign for an existing Sui account address `sender` when this key's derived
    /// address is authorized on-chain as an Address Alias for `sender`.
    pub fn with_sender_address(mut self, sender: Address) -> Self {
        self.sender = sender;
        self
    }

    fn from_private_key(key: Ed25519PrivateKey) -> Self {
        let key_address = key.public_key().derive_address();
        Self {
            key,
            key_address,
            sender: key_address,
        }
    }
}

/// The address only: a signer must never print its key.
impl fmt::Debug for Ed25519Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("Ed25519Signer");
        s.field("address", &self.sender);
        if self.sender != self.key_address {
            s.field("key_address", &self.key_address);
        }
        s.finish_non_exhaustive()
    }
}

impl Signer for Ed25519Signer {
    fn address(&self) -> Address {
        self.sender
    }

    fn scheme(&self) -> SignatureScheme {
        SignatureScheme::Ed25519
    }

    fn sign_transaction(&self, transaction: &Transaction) -> Result<UserSignature, SignError> {
        SuiSigner::sign_transaction(&self.key, transaction)
            .map_err(|err| SignError(err.to_string()))
    }
}
