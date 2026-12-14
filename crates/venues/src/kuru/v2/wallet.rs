//! The trading wallet a KURU2 strategy key must be to trade through Kuru
//! Relay: an EOA delegated by EIP-7702 to Kuru's `KuruTradingWallet`, with
//! `TRADE` on the account it trades. Startup checks it; `kuru2_onboard` sets
//! it up.

use super::*;
use crate::evm::abi::{address_word, encode_call, uint_word};
use crate::evm::hex::{address_hex, parse_address};

/// EIP-7702 delegated code: this prefix, then the 20-byte delegate.
const DELEGATION_PREFIX: [u8; 3] = [0xef, 0x01, 0x00];
/// AccountCore's `TRADE` permission bit.
pub(crate) const TRADE_PERMISSION: u32 = 1;

/// Kuru's contracts on a chain (docs.kuru.io deployments).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Deployment {
    pub account_core: [u8; 20],
    pub trading_wallet: [u8; 20],
}

impl Deployment {
    /// The deployment on `chain_id`. `KURU_ACCOUNT_CORE` and
    /// `KURU_TRADING_WALLET_DELEGATE` override either address, and are
    /// required on a chain not listed here.
    pub(crate) fn for_chain(chain_id: u64) -> Result<Self, KuruClientError> {
        let known = match chain_id {
            crate::evm::chains::MONAD_CHAIN_ID => Some((
                "0x264123a9B96Cc1193944cC25C188f1bD3dFa670e",
                "0xa478b5a38aabDf8b31f0ec7443a274162214Cd18",
            )),
            crate::evm::chains::MONAD_TESTNET_CHAIN_ID => Some((
                "0xe08573a1Ecc4aa507c9626071fA0c4513caf7906",
                "0xC400874c327eD8f2d6933d77e98b3a358D79ab96",
            )),
            _ => None,
        };
        let address = |name: &str, default: Option<&str>| -> Result<[u8; 20], KuruClientError> {
            let configured = env::var(name).ok().filter(|value| !value.trim().is_empty());
            match configured.as_deref().or(default) {
                Some(value) => Ok(parse_address(value.trim())?),
                None => Err(KuruClientError::new(format!(
                    "no Kuru deployment is known for chain {chain_id}; set {name}"
                ))),
            }
        };
        Ok(Self {
            account_core: address("KURU_ACCOUNT_CORE", known.map(|(core, _)| core))?,
            trading_wallet: address(
                "KURU_TRADING_WALLET_DELEGATE",
                known.map(|(_, wallet)| wallet),
            )?,
        })
    }
}

/// What an address's code says about delegation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Delegation {
    /// No code: a plain EOA.
    None,
    /// EIP-7702 delegated to this contract.
    To([u8; 20]),
    /// Other code: a contract, not an EOA.
    Contract,
}

impl Delegation {
    pub(crate) fn from_code(code: &[u8]) -> Self {
        if code.is_empty() {
            Self::None
        } else if code.len() == 23 && code[..3] == DELEGATION_PREFIX {
            let mut delegate = [0; 20];
            delegate.copy_from_slice(&code[3..]);
            Self::To(delegate)
        } else {
            Self::Contract
        }
    }

    pub(crate) fn read(rpc: &JsonRpc, address: &str) -> Result<Self, KuruClientError> {
        let code: String = rpc.call("eth_getCode", json!([address, "latest"]))?;
        Ok(Self::from_code(&decode_hex_data(&code)?))
    }

    /// Why `wallet` cannot trade through Relay as `expected`'s trading
    /// wallet, if it cannot.
    pub(crate) fn problem(self, wallet: &str, expected: [u8; 20]) -> Option<String> {
        let expected_hex = address_hex(&expected);
        match self {
            Self::To(delegate) if delegate == expected => None,
            Self::None => Some(format!(
                "signer {wallet} is not delegated to KuruTradingWallet {expected_hex}; onboard it \
                 with kuru2_onboard"
            )),
            Self::To(delegate) => Some(format!(
                "signer {wallet} is delegated to {}, not KuruTradingWallet {expected_hex}; use a \
                 fresh trading key, since re-delegating one moves its wallet storage",
                address_hex(&delegate)
            )),
            Self::Contract => Some(format!(
                "signer {wallet} has contract code, so it cannot be an EIP-7702 trading wallet"
            )),
        }
    }
}

/// AccountCore reads the trading-wallet checks and onboarding need.
pub(crate) struct AccountCoreReader<'a> {
    pub rpc: &'a JsonRpc,
    pub account_core: String,
}

impl AccountCoreReader<'_> {
    fn word(&self, signature: &str, args: &[[u8; 32]]) -> Result<u128, KuruClientError> {
        self.rpc
            .eth_call(&self.account_core, &encode_call(signature, args))?
            .get(..32)
            .and_then(word_to_u128)
            .ok_or_else(|| {
                KuruClientError::new(format!("AccountCore {signature} is missing or too large"))
            })
    }

    pub(crate) fn root_account_of(&self, owner: &[u8; 20]) -> Result<u64, KuruClientError> {
        Ok(self.word("rootAccountIdOf(address)", &[address_word(owner)])? as u64)
    }

    pub(crate) fn can_trade(
        &self,
        account_id: u64,
        signer: &[u8; 20],
    ) -> Result<bool, KuruClientError> {
        Ok(self.word(
            "isAuthorizedAccountSignerById(uint40,address,uint32)",
            &[
                uint_word(u128::from(account_id)),
                address_word(signer),
                uint_word(u128::from(TRADE_PERMISSION)),
            ],
        )? != 0)
    }

    /// The nonce an owner's next signer grant signs.
    pub(crate) fn signer_authorization_nonce(
        &self,
        owner: &[u8; 20],
    ) -> Result<u128, KuruClientError> {
        self.word(
            "accountSignerAuthorizationNonces(address)",
            &[address_word(owner)],
        )
    }

    pub(crate) fn authorization_epoch(&self, account_id: u64) -> Result<u128, KuruClientError> {
        self.word(
            "accountAuthorizationEpoch(uint40)",
            &[uint_word(u128::from(account_id))],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegation_is_read_from_the_code_prefix() {
        let delegate = [0xa4; 20];
        let mut code = DELEGATION_PREFIX.to_vec();
        code.extend_from_slice(&delegate);
        assert_eq!(Delegation::from_code(&code), Delegation::To(delegate));
        assert_eq!(Delegation::from_code(&[]), Delegation::None);
        assert_eq!(Delegation::from_code(&[0x60, 0x80]), Delegation::Contract);

        assert_eq!(Delegation::To(delegate).problem("0x1", delegate), None);
        let wrong = Delegation::To([0x11; 20]).problem("0x1", delegate).unwrap();
        assert!(wrong.contains("fresh trading key"), "{wrong}");
        let none = Delegation::None.problem("0x1", delegate).unwrap();
        assert!(none.contains("kuru2_onboard"), "{none}");
    }
}
