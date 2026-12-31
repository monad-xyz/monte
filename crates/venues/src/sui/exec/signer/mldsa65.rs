use super::{OsRng, SignError, Signer};
use std::fmt;
use sui_crypto::SuiRandomizedSigner;
use sui_crypto::mldsa65::MlDsa65PrivateKey;
use sui_sdk_types::{Address, MlDsa65PublicKey, SignatureScheme, Transaction, UserSignature};

/// A post-quantum ML-DSA-65 (NIST FIPS 204, Category 3) signing key held in
/// memory (Sui scheme flag `0x07`, Mainnet Protocol Version 145+).
///
/// Key material sizes on Sui:
/// - 32-byte seed ($\xi$), zeroized on drop inside `MlDsa65PrivateKey`
/// - 1,952-byte public key
/// - 3,309-byte signature
/// - 5,262-byte serialized wire format (`0x07 || signature || public_key`)
///
/// Every signature is hedged with 32 bytes of fresh OS entropy per FIPS 204.
pub struct MlDsa65Signer {
    key: MlDsa65PrivateKey,
    key_address: Address,
    sender: Address,
}

impl MlDsa65Signer {
    /// Generate a fresh ML-DSA-65 key from 32 bytes of OS CSPRNG entropy.
    pub fn generate() -> Result<Self, SignError> {
        let mut seed = zeroize::Zeroizing::new([0u8; MlDsa65PrivateKey::LENGTH]);
        OsRng::fill_bytes_checked(&mut *seed)?;
        Ok(Self::from_seed(*seed))
    }

    /// Construct an ML-DSA-65 signer from its 32-byte FIPS 204 seed ($\xi$).
    pub fn from_seed(mut seed: [u8; 32]) -> Self {
        let key = MlDsa65PrivateKey::new(seed);
        zeroize::Zeroize::zeroize(&mut seed);
        Self::from_private_key(key)
    }

    /// Decode a Bech32 `suiprivkey` string (`0x07 || seed`).
    pub fn from_suiprivkey(s: &str) -> Result<Self, SignError> {
        let key = MlDsa65PrivateKey::from_suiprivkey(s)
            .map_err(|err| SignError(format!("invalid mldsa65 suiprivkey: {err}")))?;
        Ok(Self::from_private_key(key))
    }

    /// Encode this private key seed as a Bech32 `suiprivkey` string (`0x07 || seed`).
    pub fn to_suiprivkey(&self) -> Result<String, SignError> {
        self.key
            .to_suiprivkey()
            .map_err(|err| SignError(format!("cannot encode mldsa65 suiprivkey: {err}")))
    }

    /// Decode a legacy `sui.keystore` Base64 string (`0x07 || seed`).
    pub fn from_base64(s: &str) -> Result<Self, SignError> {
        let key = MlDsa65PrivateKey::from_base64(s)
            .map_err(|err| SignError(format!("invalid mldsa65 base64 key: {err}")))?;
        Ok(Self::from_private_key(key))
    }

    /// Encode this private key seed as a legacy `sui.keystore` Base64 string (`0x07 || seed`).
    pub fn to_base64(&self) -> String {
        self.key.to_base64()
    }

    /// The 1,952-byte ML-DSA-65 public key.
    pub fn public_key(&self) -> MlDsa65PublicKey {
        self.key.public_key()
    }

    /// The Sui address derived directly from this ML-DSA-65 public key
    /// (`BLAKE2b-256(0x07 || pk)`).
    pub fn key_address(&self) -> Address {
        self.key_address
    }

    /// Configure Address Alias rotation: keep an existing Sui account address
    /// `sender` (`A`) while signing with this post-quantum key `P`.
    ///
    /// After calling this, [`Signer::address`] returns `sender` (`A`), while
    /// [`MlDsa65Signer::key_address`] continues to return `P`. The address `P`
    /// must be authorized in Sui's on-chain `AddressAliases` object for `A`.
    pub fn with_sender_address(mut self, sender: Address) -> Self {
        self.sender = sender;
        self
    }

    /// Whether this signer signs for an aliased sender address distinct from
    /// its own derived key address.
    pub fn is_aliased(&self) -> bool {
        self.sender != self.key_address
    }

    pub(crate) fn sign_transaction_with_rng(
        &self,
        rng: &mut dyn rand_core::CryptoRngCore,
        transaction: &Transaction,
    ) -> Result<UserSignature, SignError> {
        SuiRandomizedSigner::sign_transaction_with_rng(&self.key, rng, transaction)
            .map_err(|err| SignError(format!("mldsa65 signing failed: {err}")))
    }

    fn from_private_key(key: MlDsa65PrivateKey) -> Self {
        let key_address = key.public_key().derive_address();
        Self {
            key,
            key_address,
            sender: key_address,
        }
    }
}

/// The address(es) only: a signer must never print its seed or expanded key.
impl fmt::Debug for MlDsa65Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("MlDsa65Signer");
        s.field("address", &self.sender);
        if self.sender != self.key_address {
            s.field("key_address", &self.key_address);
        }
        s.finish_non_exhaustive()
    }
}

impl Signer for MlDsa65Signer {
    fn address(&self) -> Address {
        self.sender
    }

    fn scheme(&self) -> SignatureScheme {
        SignatureScheme::MlDsa65
    }

    fn sign_transaction(&self, transaction: &Transaction) -> Result<UserSignature, SignError> {
        let mut rng = OsRng;
        self.sign_transaction_with_rng(&mut rng, transaction)
    }
}
