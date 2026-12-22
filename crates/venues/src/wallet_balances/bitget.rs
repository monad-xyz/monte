use super::{Result, WalletBalance};
use crate::bitget::{BitgetCredentials, BitgetRest, block_on, scalar};
use crate::evm::EvmError;

const QUOTE: &str = "USDT";

/// Read a Bitget unified trading account's balances: its collateral, the base
/// coin when it holds any, its total equity in USD, and `symbol`'s signed
/// position in base units, read as order entry reads it.
pub(super) fn read_bitget_balances(
    rest_url: &str,
    symbol: &str,
    credentials: &BitgetCredentials,
) -> Result<Vec<WalletBalance>> {
    let rest = BitgetRest::new(rest_url, credentials.clone()).map_err(EvmError::new)?;
    let read = block_on(async {
        let assets = rest.get("/api/v3/account/assets").await?;
        Ok::<_, String>((assets, rest.position_sizes(symbol).await?))
    });
    let (data, sizes) = read.flatten().map_err(EvmError::new)?;
    if !data.is_object() {
        return Err(EvmError::new("Bitget account assets carry no data"));
    }
    let held = |coin: &str| {
        let mut rows = data["assets"].as_array().into_iter().flatten();
        let row = rows.find(|row| row["coin"] == coin)?;
        scalar(row, "equity").or_else(|| scalar(row, "balance"))
    };
    let (mut position, invalid) = (0.0, |_| EvmError::new("invalid Bitget position"));
    for size in sizes {
        position += size.parse::<f64>().map_err(invalid)?;
    }
    let base = symbol.strip_suffix(QUOTE).unwrap_or(symbol);
    let collateral = held(QUOTE).unwrap_or_else(|| "0".to_owned());
    let balances = [
        (QUOTE, Some(collateral), "deposited collateral"),
        (base, held(base), "deposited"),
        ("USD", scalar(&data, "accountEquity"), "account equity"),
        (base, Some(position.to_string()), "position"),
    ];
    let balance = |(asset, amount, kind): (&str, Option<String>, &str)| {
        Some(WalletBalance {
            asset: asset.to_owned(),
            amount: amount?,
            kind: kind.to_owned(),
        })
    };
    Ok(balances.into_iter().filter_map(balance).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitget::live_tests::Fake;
    use serde_json::{Value, json};

    /// The shape of mainnet's `account/assets`, and its position row for a
    /// short; an empty account reads zero collateral, and a refusal is an
    /// error, never an empty account.
    #[test]
    fn reads_collateral_base_equity_and_the_signed_position() {
        let venue = Fake::start(|_| {});
        let read = || {
            let credentials = BitgetCredentials::default();
            let rows = read_bitget_balances(&venue.network.rest_url, "ETHUSDT", &credentials)?;
            let text = |row: WalletBalance| format!("{} {} {}", row.asset, row.amount, row.kind);
            Ok::<_, EvmError>(rows.into_iter().map(text).collect::<Vec<_>>())
        };
        let short = json!([{"symbol": "ETHUSDT", "posSide": "short", "total": "0.03"}]);
        venue.state().position = short;
        let assets = json!({"accountEquity": "1234.5", "assets": [
            {"coin": "USDT", "available": "1000", "balance": "1100", "equity": "1100.25"},
            {"coin": "ETH", "available": "0.5", "balance": "0.5"}
        ]});
        venue.answer("account/assets", 200, "00000", assets);
        let (usdt, eth) = ("USDT 1100.25 deposited collateral", "ETH 0.5 deposited");
        let (equity, short) = ("USD 1234.5 account equity", "ETH -0.03 position");
        let want = [usdt, eth, equity, short];
        assert_eq!(read().unwrap(), want);
        venue.state().position = Value::Null;
        let empty = json!({"accountEquity": 0, "assets": null});
        venue.answer("account/assets", 200, "00000", empty);
        let collateral = "USDT 0 deposited collateral";
        let want = [collateral, "USD 0 account equity", "ETH 0 position"];
        assert_eq!(read().unwrap(), want);
        venue.answer("account/assets", 400, "40009", Value::Null);
        assert!(read().is_err());
    }
}
