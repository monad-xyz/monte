//! Market definitions: how a recorded market is resolved and named.
//!
//! A host names a market by its clearing house object ID (`ch_id`). Three
//! sources describe it, read through [`MarketSource`] so resolution needs no
//! network to test:
//!
//! - the clearing house object, whose Move type names the collateral coin and
//!   whose contents hold the lot and tick sizes in force
//!   (`market_params.core_params`);
//! - the market's `CreatedClearingHouse` event, the only place the chain
//!   states the collateral coin's decimals;
//! - the venue's market list, the only place a market has a symbol
//!   (`BTCUSD`): the chain knows its base asset as a price feed number.
//!
//! The naming rule is the base asset, the collateral coin's symbol, `P`. The
//! venue's symbol is the base asset followed by `USD`, the currency its
//! index price is in, so the base is that symbol less its last `USD`:
//! `BTCUSD` with USDC collateral is `BTCUSDCP`, and `USDJPYUSD` is
//! `USDJPYUSDCP`. A symbol that does not end in `USD` is refused rather than
//! named by a rule that was not written for it. The collateral coin's symbol
//! is its Move type's struct name (`...::usdc::USDC`). Parts keep only ASCII
//! letters and digits, uppercased. A test pins the name of every market
//! listed when the rule was written.

use std::future::Future;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::evm::market_definition::{MarketKind, symbol_part};

/// The instrument ID prefix.
pub const VENUE: &str = "AFPERPS";
/// Default Aftermath Perpetuals HTTP API base URL.
pub const DEFAULT_API_URL: &str = "https://aftermath.finance";
/// Bumped when [`MarketDefinition`] changes shape.
pub const DEFINITION_SCHEMA_VERSION: u32 = 1;
/// Decimals of a raw order price and of a raw size, on every market.
pub const RAW_DECIMALS: u32 = 9;
/// A raw 9-decimal price or size as a float.
pub fn raw_to_f64(raw: u64) -> f64 {
    raw as f64 / 1e9
}
/// The clearing house's Move type, less its collateral type parameter. A
/// Move type keeps the package that first defined it through every upgrade.
pub const CLEARING_HOUSE_TYPE: &str = "0x3ec740df8428aa9c93aaef7f8cc1542ac3194fd014826b51bfe245346d64efc7::clearing_house::ClearingHouse";
/// The currency every index price is in, which ends every market's symbol.
const INDEX_CURRENCY: &str = "USD";

/// Everything needed to read one Aftermath Perpetuals market's recording, as
/// the chain and the venue described it when the market was resolved.
/// Recorders write it into each segment's header.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketDefinition {
    pub schema_version: u32,
    /// `AFPERPS.<symbol>`.
    pub instrument: String,
    /// The market's clearing house object ID (`ch_id`): `0x` and 64 hex
    /// digits, lowercase.
    pub clearing_house_id: String,
    pub kind: MarketKind,
    /// The market's symbol as the venue lists it, `BTCUSD`.
    pub market_symbol: String,
    /// The base asset, without the index currency: `BTC`.
    pub base: String,
    /// The collateral coin's symbol, `USDC`. Positions settle in it.
    pub quote: String,
    /// The collateral coin's Move type, `0x`-prefixed.
    pub collateral_coin_type: String,
    /// Decimals of a collateral coin amount.
    pub collateral_decimals: u32,
    /// Decimals of a raw order price.
    pub price_decimals: u32,
    /// Decimals of a raw size.
    pub size_decimals: u32,
    /// The size grid: every order's raw size is a whole multiple of it.
    pub lot_size: u64,
    /// The price grid: every order's raw price is a whole multiple of it.
    pub tick_size: u64,
}

impl MarketDefinition {
    /// The part of the instrument ID after the dot.
    pub fn symbol(&self) -> &str {
        crate::market_rest::instrument_symbol(&self.instrument)
    }

    /// The size grid in base units.
    pub fn lot(&self) -> f64 {
        self.lot_size as f64 / 10f64.powi(self.size_decimals as i32)
    }

    /// The price grid in quote units.
    pub fn tick(&self) -> f64 {
        self.tick_size as f64 / 10f64.powi(self.price_decimals as i32)
    }
}

/// A Move object as a Sui node serves it.
#[derive(Clone, Debug, PartialEq)]
pub struct MoveObject {
    /// The object's Move type with its type parameters, as text.
    pub move_type: String,
    /// The object's contents as JSON.
    pub contents: Value,
}

/// Where a market's facts are read from. A recorder implements it over a Sui
/// node and the venue's API; tests implement it over recorded answers.
///
/// Each method answers `None` when its source does not know the market, which
/// resolution refuses, and an error when the source could not be asked.
pub trait MarketSource {
    /// The object at `clearing_house_id`.
    fn clearing_house(
        &self,
        clearing_house_id: &str,
    ) -> impl Future<Output = Result<Option<MoveObject>, String>>;

    /// The JSON contents of the `CreatedClearingHouse` event whose `ch_id` is
    /// `clearing_house_id`.
    fn created_clearing_house(
        &self,
        clearing_house_id: &str,
    ) -> impl Future<Output = Result<Option<Value>, String>>;

    /// The symbol the venue's market list gives the market, `BTCUSD`.
    fn market_symbol(
        &self,
        clearing_house_id: &str,
    ) -> impl Future<Output = Result<Option<String>, String>>;
}

/// What a clearing house object says about its market.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClearingHouse {
    /// The collateral coin's Move type, `0x`-prefixed.
    pub collateral_coin_type: String,
    pub lot_size: u64,
    pub tick_size: u64,
}

/// What a `CreatedClearingHouse` event says about its market.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedClearingHouse {
    /// The clearing house object ID, normalized.
    pub clearing_house_id: String,
    /// The collateral coin's Move type, `0x`-prefixed.
    pub collateral_coin_type: String,
    pub collateral_decimals: u32,
    /// The lot and tick sizes the market was created with. The object holds
    /// the ones in force.
    pub lot_size: u64,
    pub tick_size: u64,
}

/// `id` as a full object ID: `0x` and 64 hex digits, lowercase. A shortened
/// ID is refused, since two spellings of one market must not become two.
pub fn normalize_object_id(id: &str) -> Result<String, String> {
    let digits = id.strip_prefix("0x").unwrap_or("");
    if digits.len() != 64 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "{id:?} is not an object ID: expected 0x and 64 hex digits"
        ));
    }
    Ok(format!("0x{}", digits.to_ascii_lowercase()))
}

/// A Move type with its address `0x`-prefixed: an event spells the collateral
/// coin without the prefix, an object's type with it.
fn normalize_coin_type(coin_type: &str) -> Result<String, String> {
    let bare = coin_type.strip_prefix("0x").unwrap_or(coin_type);
    let mut parts = bare.split("::");
    let named = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(address), Some(module), Some(name), None) => {
            !address.is_empty()
                && address.bytes().all(|b| b.is_ascii_hexdigit())
                && !module.is_empty()
                && !name.is_empty()
        }
        _ => false,
    };
    if !named {
        return Err(format!(
            "{coin_type:?} is not a coin type: expected address::module::name"
        ));
    }
    Ok(format!("0x{bare}"))
}

/// An unsigned integer a node writes as a JSON string, or as a number.
fn json_u64(value: &Value, field: &str) -> Result<u64, String> {
    match value {
        Value::String(text) => text.parse().ok(),
        Value::Number(number) => number.as_u64(),
        _ => None,
    }
    .ok_or_else(|| format!("{field} is missing or not an unsigned integer"))
}

/// Read a clearing house object. Anything but a clearing house is refused,
/// so a host that lists another object's ID learns it at startup.
pub fn decode_clearing_house(object: &MoveObject) -> Result<ClearingHouse, String> {
    let collateral = object
        .move_type
        .strip_prefix(CLEARING_HOUSE_TYPE)
        .and_then(|rest| rest.strip_prefix('<'))
        .and_then(|rest| rest.strip_suffix('>'))
        .ok_or_else(|| {
            format!(
                "object is a {}, not an Aftermath Perpetuals clearing house",
                object.move_type
            )
        })?;
    let core = &object.contents["market_params"]["core_params"];
    let grid = |name: &str| -> Result<u64, String> {
        let field = format!("market_params.core_params.{name}");
        match json_u64(&core[name], &field)? {
            0 => Err(format!("{field} is zero")),
            size => Ok(size),
        }
    };
    Ok(ClearingHouse {
        collateral_coin_type: normalize_coin_type(collateral)?,
        lot_size: grid("lot_size")?,
        tick_size: grid("tick_size")?,
    })
}

/// Read a `CreatedClearingHouse` event's JSON contents.
pub fn decode_created_clearing_house(event: &Value) -> Result<CreatedClearingHouse, String> {
    let text = |name: &str| -> Result<&str, String> {
        event[name]
            .as_str()
            .ok_or_else(|| format!("CreatedClearingHouse {name} is missing"))
    };
    let number = |name: &str| json_u64(&event[name], &format!("CreatedClearingHouse {name}"));
    Ok(CreatedClearingHouse {
        clearing_house_id: normalize_object_id(text("ch_id")?)?,
        collateral_coin_type: normalize_coin_type(text("collateral")?)?,
        collateral_decimals: u32::try_from(number("coin_decimals")?)
            .map_err(|_| "CreatedClearingHouse coin_decimals is too large".to_owned())?,
        lot_size: number("lot_size")?,
        tick_size: number("tick_size")?,
    })
}

/// The base asset a market symbol names: `BTCUSD` is `BTC`, and `USDJPYUSD`
/// is `USDJPY`.
pub fn base_asset(market_symbol: &str) -> Result<&str, String> {
    match market_symbol.strip_suffix(INDEX_CURRENCY) {
        Some(base) if !base.is_empty() => Ok(base),
        _ => Err(format!(
            "{VENUE} market symbol {market_symbol:?} is not a base asset followed by \
             {INDEX_CURRENCY}; the naming rule does not cover it"
        )),
    }
}

/// The definition of the market at `clearing_house_id`, from what the chain
/// and the venue's market list say about it.
pub fn resolve(
    clearing_house_id: &str,
    clearing_house: &ClearingHouse,
    created: &CreatedClearingHouse,
    market_symbol: &str,
) -> Result<MarketDefinition, String> {
    let clearing_house_id = normalize_object_id(clearing_house_id)?;
    if created.clearing_house_id != clearing_house_id {
        return Err(format!(
            "CreatedClearingHouse event is for {}, not {clearing_house_id}",
            created.clearing_house_id
        ));
    }
    if created.collateral_coin_type != clearing_house.collateral_coin_type {
        return Err(format!(
            "{VENUE} market {clearing_house_id} holds {} but was created with {}",
            clearing_house.collateral_coin_type, created.collateral_coin_type
        ));
    }
    let base = base_asset(market_symbol)?;
    let collateral = clearing_house
        .collateral_coin_type
        .rsplit("::")
        .next()
        .unwrap_or_default();
    let symbol = format!(
        "{}{}P",
        symbol_part(VENUE, base)?,
        symbol_part(VENUE, collateral)?
    );
    Ok(MarketDefinition {
        schema_version: DEFINITION_SCHEMA_VERSION,
        instrument: format!("{VENUE}.{symbol}"),
        clearing_house_id,
        kind: MarketKind::Perp,
        market_symbol: market_symbol.to_owned(),
        base: base.to_owned(),
        quote: collateral.to_owned(),
        collateral_coin_type: clearing_house.collateral_coin_type.clone(),
        collateral_decimals: created.collateral_decimals,
        price_decimals: RAW_DECIMALS,
        size_decimals: RAW_DECIMALS,
        lot_size: clearing_house.lot_size,
        tick_size: clearing_house.tick_size,
    })
}

/// Look the market at `clearing_house_id` up in `source` and resolve it. A
/// market any of the three sources does not know is refused.
pub async fn fetch_definition(
    source: &impl MarketSource,
    clearing_house_id: &str,
) -> Result<MarketDefinition, String> {
    let clearing_house_id = normalize_object_id(clearing_house_id)?;
    let unlisted = |what: &str| format!("{VENUE} lists no market {clearing_house_id}: {what}");
    let object = source
        .clearing_house(&clearing_house_id)
        .await?
        .ok_or_else(|| unlisted("no such object"))?;
    let clearing_house = decode_clearing_house(&object)
        .map_err(|error| format!("{VENUE} market {clearing_house_id}: {error}"))?;
    let event = source
        .created_clearing_house(&clearing_house_id)
        .await?
        .ok_or_else(|| unlisted("no CreatedClearingHouse event"))?;
    let created = decode_created_clearing_house(&event)
        .map_err(|error| format!("{VENUE} market {clearing_house_id}: {error}"))?;
    let market_symbol = source
        .market_symbol(&clearing_house_id)
        .await?
        .ok_or_else(|| unlisted("the venue's market list has no symbol for it"))?;
    resolve(
        &clearing_house_id,
        &clearing_house,
        &created,
        &market_symbol,
    )
}

#[cfg(test)]
#[path = "definition_tests.rs"]
mod tests;
