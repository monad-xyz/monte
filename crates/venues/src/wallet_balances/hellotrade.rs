use super::{Result, WalletBalance, decimal_amount, decimal_units};
use crate::evm::EvmError;
use num_bigint::{BigInt, Sign};
use serde_json::Value;
use std::time::Duration;

pub(super) fn read_hellotrade_balances(
    api_url: &str,
    owner: &str,
    native_id: &str,
) -> Result<Vec<WalletBalance>> {
    let response: Value = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .and_then(|client| {
            client
                .get(format!("{}/account_summary", api_url.trim_end_matches('/')))
                .query(&[("wallet", owner)])
                .send()
        })
        .and_then(reqwest::blocking::Response::error_for_status)
        .and_then(reqwest::blocking::Response::json)
        .map_err(|e| EvmError::new(format!("HelloTrade balance request: {}", e.without_url())))?;
    hello_balances(&response, native_id)
}

pub(super) fn hello_balances(response: &Value, native_id: &str) -> Result<Vec<WalletBalance>> {
    let numeric = |value: &Value| -> Result<String> {
        let text = value
            .as_str()
            .ok_or_else(|| EvmError::new("HelloTrade balance missing"))?;
        if !text.parse::<f64>().is_ok_and(f64::is_finite) {
            return Err(EvmError::new("HelloTrade balance invalid"));
        }
        Ok(text.into())
    };
    let positions = response["assetPositions"]
        .as_array()
        .ok_or_else(|| EvmError::new("HelloTrade positions missing"))?;
    let mut size = BigInt::from(0);
    for position in positions.iter().filter(|p| p["instrument"] == native_id) {
        size += decimal_units(&numeric(&position["szi"])?)?;
    }
    Ok(vec![
        WalletBalance {
            asset: "USDC".into(),
            amount: numeric(&response["marginSummary"]["totalRawUsd"])?,
            kind: "deposited collateral".into(),
        },
        WalletBalance {
            asset: native_id.into(),
            amount: {
                let amount = decimal_amount(size.magnitude().clone(), 36)?;
                if size.sign() == Sign::Minus {
                    format!("-{amount}")
                } else {
                    amount
                }
            },
            kind: "position".into(),
        },
    ])
}
