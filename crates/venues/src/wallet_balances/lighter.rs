use super::{Result, WalletBalance, decimal_amount, decimal_units};
use crate::evm::EvmError;
use num_bigint::{BigInt, Sign};
use serde_json::Value;
use std::time::Duration;

pub(super) fn read_lighter_balances(
    rest_url: &str,
    owner: &str,
    market_index: i64,
    instrument: &str,
) -> Result<Vec<WalletBalance>> {
    let response: Value = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .and_then(|client| {
            client
                .get(format!("{}/api/v1/account", rest_url.trim_end_matches('/')))
                .query(&[("by", "index"), ("value", owner)])
                .send()
        })
        .and_then(reqwest::blocking::Response::error_for_status)
        .and_then(reqwest::blocking::Response::json)
        .map_err(|e| EvmError::new(format!("Lighter balance request: {}", e.without_url())))?;
    lighter_balances(&response, market_index, instrument)
}

/// A Lighter `account`: its USDC collateral, and market `market_index`'s
/// signed position (a `sign` and a magnitude), named for its symbol.
pub(super) fn lighter_balances(
    response: &Value,
    market_index: i64,
    instrument: &str,
) -> Result<Vec<WalletBalance>> {
    let account = response["accounts"]
        .as_array()
        .and_then(|accounts| accounts.first())
        .ok_or_else(|| EvmError::new("Lighter account missing"))?;
    let collateral = account["collateral"]
        .as_str()
        .filter(|text| text.parse::<f64>().is_ok_and(f64::is_finite))
        .ok_or_else(|| EvmError::new("Lighter collateral invalid"))?;
    let positions = account["positions"]
        .as_array()
        .ok_or_else(|| EvmError::new("Lighter positions missing"))?;
    let mut size = BigInt::from(0);
    let mut asset = instrument.to_owned();
    for position in positions {
        if position["market_id"].as_i64() != Some(market_index) {
            continue;
        }
        if let Some(symbol) = position["symbol"].as_str() {
            asset = symbol.to_owned();
        }
        let magnitude = position["position"]
            .as_str()
            .ok_or_else(|| EvmError::new("Lighter position invalid"))?;
        let magnitude = decimal_units(magnitude.trim_start_matches('-'))?;
        size += if position["sign"].as_i64() == Some(-1) {
            -magnitude
        } else {
            magnitude
        };
    }
    let amount = decimal_amount(size.magnitude().clone(), 36)?;
    Ok(vec![
        WalletBalance {
            asset: "USDC".into(),
            amount: collateral.to_owned(),
            kind: "deposited collateral".into(),
        },
        WalletBalance {
            asset,
            amount: if size.sign() == Sign::Minus {
                format!("-{amount}")
            } else {
                amount
            },
            kind: "position".into(),
        },
    ])
}
