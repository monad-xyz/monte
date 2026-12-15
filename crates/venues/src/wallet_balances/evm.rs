use super::{BalanceReader, Result, WalletBalance, decimal_amount};
use crate::crystal::definition::get_market;
use crate::evm::{
    EvmError,
    abi::{Word, address_word, encode_call, uint_word},
    hex::{address_hex, parse_address},
    market_definition::{self, NATIVE_DECIMALS, NATIVE_SYMBOL, decode_string},
};
use num_bigint::BigUint;

impl BalanceReader {
    pub(super) fn read_kuru2_balances(
        &self,
        owner: &str,
        market: &str,
        account_id: Option<u64>,
    ) -> Result<Vec<WalletBalance>> {
        self.rpc
            .as_ref()
            .ok_or_else(|| EvmError::new("Balance RPC is not configured"))?;
        let owner = address_word(&parse_address(owner)?);
        let core = self.address(market, "accountCore()")?;
        let account = match account_id {
            Some(id) => uint_word(id.into()),
            None => word(&self.call(&core, "rootAccountIdOf(address)", &[owner])?, 0)?
                .try_into()
                .unwrap(),
        };
        let mut balances = Vec::new();
        for name in ["baseToken()", "quoteToken()"] {
            let token = self.address(market, name)?;
            let args = [account, address_word(&parse_address(&token)?)];
            let free = self.call(&core, "getBalance(uint40,address)", &args)?;
            // getBalance is the free balance; reserved funds remain deposited.
            let reserved = self.call(&core, "getSpotReservedBalance(uint40,address)", &args)?;
            let total = BigUint::from_bytes_be(word(&free, 0)?)
                + BigUint::from_bytes_be(word(&reserved, 0)?);
            balances.push(self.token_amount(&token, total, "deposited")?);
        }
        Ok(balances)
    }

    pub(super) fn read_crystal_balances(
        &self,
        owner: &str,
        market: &str,
        router: &str,
        deposited: bool,
    ) -> Result<Vec<WalletBalance>> {
        self.rpc
            .as_ref()
            .ok_or_else(|| EvmError::new("Balance RPC is not configured"))?;
        let owner = address_word(&parse_address(owner)?);
        let params = self.call(
            router,
            get_market::SIGNATURE,
            &[address_word(&parse_address(market)?)],
        )?;
        let mut balances = Vec::new();
        for index in [get_market::BASE_TOKEN, get_market::QUOTE_TOKEN] {
            let token = word_address(&params, index)?;
            let raw = if deposited {
                self.call(
                    router,
                    "getDepositedBalance(address,address)",
                    &[owner, address_word(&parse_address(&token)?)],
                )?
            } else {
                self.call(&token, "balanceOf(address)", &[owner])?
            };
            balances.push(self.token_balance(
                &token,
                &raw,
                if deposited { "deposited" } else { "wallet" },
            )?);
        }
        Ok(balances)
    }

    fn call(&self, contract: &str, signature: &str, args: &[Word]) -> Result<Vec<u8>> {
        self.rpc
            .as_ref()
            .ok_or_else(|| EvmError::new("Balance RPC is not configured"))?
            .eth_call(contract, &encode_call(signature, args))
    }
    fn address(&self, contract: &str, signature: &str) -> Result<String> {
        word_address(&self.call(contract, signature, &[])?, 0)
    }
    fn symbol(&self, token: &str) -> Result<String> {
        if parse_address(token)? == [0; 20] {
            return Ok(NATIVE_SYMBOL.into());
        }
        decode_string(&self.call(token, "symbol()", &[])?)
            .map_err(|error| EvmError::new(format!("Invalid token symbol: {error}")))
    }
    fn token_balance(&self, token: &str, raw: &[u8], kind: &str) -> Result<WalletBalance> {
        self.token_amount(token, BigUint::from_bytes_be(word(raw, 0)?), kind)
    }
    fn token_amount(&self, token: &str, raw: BigUint, kind: &str) -> Result<WalletBalance> {
        let decimals = if parse_address(token)? == [0; 20] {
            NATIVE_DECIMALS
        } else {
            small_uint(word(&self.call(token, "decimals()", &[])?, 0)?)?
        };
        Ok(WalletBalance {
            asset: self.symbol(token)?,
            amount: decimal_amount(raw, decimals)?,
            kind: kind.into(),
        })
    }
}

pub(super) fn word(bytes: &[u8], index: usize) -> Result<&[u8]> {
    bytes
        .get(index * 32..(index + 1) * 32)
        .ok_or_else(|| EvmError::new("Balance response ABI mismatch"))
}

fn word_address(bytes: &[u8], index: usize) -> Result<String> {
    market_definition::word_address(bytes, index, "address")
        .map(|address| address_hex(&address))
        .map_err(|error| EvmError::new(format!("Balance response {error}")))
}

pub(super) fn small_uint(word: &[u8]) -> Result<u32> {
    if word.len() != 32 || word[..28].iter().any(|b| *b != 0) {
        return Err(EvmError::new("Balance response integer out of range"));
    }
    Ok(u32::from_be_bytes(word[28..].try_into().unwrap()))
}
