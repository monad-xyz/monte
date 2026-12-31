//! Avro schemas and encoders for Aftermath Perpetuals archive segments.
//!
//! Two datasets live under `afperps/`:
//! - `order_events`: one row per `PostedOrder`, `CanceledOrder`, or entry of
//!   `FilledMakerOrders`, carrying every field needed for lossless book and
//!   trade replay. The shared `sui_onchain` engine stamps `checkpoint`,
//!   `eventIndex`, `eventSubIndex`, and `receivedTimestampNs` onto each row.
//! - `orderbook_snapshots`: one-minute full L3 order book snapshots carrying
//!   every resting order (`orderId`, `accountId`, `sizeRaw`) and the exact
//!   checkpoint sequence and digest they are valid as of.

use std::sync::LazyLock;

use anyhow::{Context, Result};
use apache_avro::{Schema, types::Value};
use monte_core::Side;

use crate::onchain::unreceived_field;
use crate::sui_onchain::{
    CHECKPOINT_FIELD, CheckpointRef, EVENT_INDEX_FIELD, EVENT_SUB_INDEX_FIELD,
};

use super::book::{EventContext, OrderChange, PerpsBook};
use super::events::{
    CanceledOrder, FilledMakerOrder, IFixed, PostedOrder, order_price_raw, order_side,
};

static ORDER_EVENT_SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
    Schema::parse_str(include_str!(
        "../../schemas/aftermath_perps_order_event.avsc"
    ))
    .expect("valid Aftermath Perps order event schema")
});

static SNAPSHOT_SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
    Schema::parse_str(include_str!("../../schemas/aftermath_perps_snapshot.avsc"))
        .expect("valid Aftermath Perps snapshot schema")
});

pub fn order_event_schema() -> &'static Schema {
    &ORDER_EVENT_SCHEMA
}

pub fn snapshot_schema() -> &'static Schema {
    &SNAPSHOT_SCHEMA
}

fn to_long(value: u64, field: &str) -> Result<i64> {
    i64::try_from(value).with_context(|| format!("{field} ({value}) exceeds Avro long range"))
}

fn side_enum(side: Side) -> Value {
    match side {
        Side::Buy => Value::Enum(0, "Buy".to_owned()),
        Side::Sell => Value::Enum(1, "Sell".to_owned()),
    }
}

fn opt_long(value: Option<u64>, field: &str) -> Result<Value> {
    match value {
        Some(v) => Ok(Value::Union(1, Box::new(Value::Long(to_long(v, field)?)))),
        None => Ok(Value::Union(0, Box::new(Value::Null))),
    }
}

fn opt_u32_as_long(value: Option<u32>) -> Value {
    match value {
        Some(v) => Value::Union(1, Box::new(Value::Long(i64::from(v)))),
        None => Value::Union(0, Box::new(Value::Null)),
    }
}

fn opt_int(value: Option<u8>) -> Value {
    match value {
        Some(v) => Value::Union(1, Box::new(Value::Int(i32::from(v)))),
        None => Value::Union(0, Box::new(Value::Null)),
    }
}

fn opt_bool(value: Option<bool>) -> Value {
    match value {
        Some(v) => Value::Union(1, Box::new(Value::Boolean(v))),
        None => Value::Union(0, Box::new(Value::Null)),
    }
}

fn opt_string(value: Option<String>) -> Value {
    match value {
        Some(v) => Value::Union(1, Box::new(Value::String(v))),
        None => Value::Union(0, Box::new(Value::Null)),
    }
}

fn opt_ifixed(value: Option<IFixed>) -> Value {
    match value {
        Some(v) => Value::Union(1, Box::new(Value::Fixed(32, v.0.to_vec()))),
        None => Value::Union(0, Box::new(Value::Null)),
    }
}

fn level_fields(change: Option<&OrderChange>) -> (Value, Value) {
    match change {
        Some(change) => (
            opt_string(Some(change.level_before.to_string())),
            opt_string(Some(change.level_after.to_string())),
        ),
        None => (opt_string(None), opt_string(None)),
    }
}

/// Builds an incremental Avro row for a `PostedOrder` event.
pub(crate) fn build_posted_avro(
    ctx: &EventContext,
    event: &PostedOrder,
    change: Option<&OrderChange>,
) -> Result<Value> {
    let (level_before, level_after) = level_fields(change);
    let expiration = event
        .expiration_timestamp_ms
        .map(|ms| ms.min(i64::MAX as u64) as i64);
    Ok(Value::Record(vec![
        (
            "eventType".to_owned(),
            Value::Enum(0, "PostedOrder".to_owned()),
        ),
        (
            "marketId".to_owned(),
            Value::String(event.market.to_string()),
        ),
        (
            "transactionDigest".to_owned(),
            Value::String(ctx.transaction_digest.clone()),
        ),
        (
            "transactionIndex".to_owned(),
            Value::Long(to_long(ctx.transaction_index, "transactionIndex")?),
        ),
        (
            "timestampNs".to_owned(),
            Value::Long(to_long(ctx.timestamp_ns, "timestampNs")?),
        ),
        (
            "orderId".to_owned(),
            Value::String(event.order_id.to_string()),
        ),
        (
            "accountId".to_owned(),
            Value::Long(to_long(event.account_id, "accountId")?),
        ),
        (
            "takerAccountId".to_owned(),
            Value::Union(0, Box::new(Value::Null)),
        ),
        (
            "clientOrderId".to_owned(),
            opt_string(event.client_order_id.map(|id| id.to_string())),
        ),
        ("side".to_owned(), side_enum(order_side(event.order_id))),
        (
            "priceRaw".to_owned(),
            Value::Long(to_long(order_price_raw(event.order_id), "priceRaw")?),
        ),
        (
            "sizeRaw".to_owned(),
            Value::Long(to_long(event.order_size, "sizeRaw")?),
        ),
        (
            "remainingSizeRaw".to_owned(),
            opt_long(Some(event.order_size), "remainingSizeRaw")?,
        ),
        (
            "canceledSizeRaw".to_owned(),
            Value::Union(0, Box::new(Value::Null)),
        ),
        ("levelBeforeRaw".to_owned(), level_before),
        ("levelAfterRaw".to_owned(), level_after),
        ("makerFees".to_owned(), opt_ifixed(None)),
        ("pnl".to_owned(), opt_ifixed(None)),
        ("markPrice".to_owned(), opt_ifixed(Some(event.mark_price))),
        ("integratorFeePaidUsd".to_owned(), opt_ifixed(None)),
        ("cancelationReason".to_owned(), opt_int(None)),
        ("reduceOnly".to_owned(), opt_bool(Some(event.reduce_only))),
        (
            "expirationTimestampMs".to_owned(),
            match expiration {
                Some(ms) => Value::Union(1, Box::new(Value::Long(ms))),
                None => Value::Union(0, Box::new(Value::Null)),
            },
        ),
        (
            "integratorId".to_owned(),
            opt_u32_as_long(event.integrator_id),
        ),
        (
            "integratorFeeRate".to_owned(),
            opt_u32_as_long(Some(event.integrator_fee_rate)),
        ),
        (
            "bookPriceRaw".to_owned(),
            opt_long(event.book_price, "bookPriceRaw")?,
        ),
        (
            CHECKPOINT_FIELD.to_owned(),
            Value::Long(to_long(ctx.checkpoint, CHECKPOINT_FIELD)?),
        ),
        (
            EVENT_INDEX_FIELD.to_owned(),
            Value::Long(to_long(ctx.event_index, EVENT_INDEX_FIELD)?),
        ),
        (EVENT_SUB_INDEX_FIELD.to_owned(), Value::Long(0)),
        unreceived_field(),
    ]))
}

/// Builds an incremental Avro row for a `CanceledOrder` event.
pub(crate) fn build_canceled_avro(
    ctx: &EventContext,
    event: &CanceledOrder,
    change: Option<&OrderChange>,
) -> Result<Value> {
    let (level_before, level_after) = level_fields(change);
    Ok(Value::Record(vec![
        (
            "eventType".to_owned(),
            Value::Enum(1, "CanceledOrder".to_owned()),
        ),
        (
            "marketId".to_owned(),
            Value::String(event.market.to_string()),
        ),
        (
            "transactionDigest".to_owned(),
            Value::String(ctx.transaction_digest.clone()),
        ),
        (
            "transactionIndex".to_owned(),
            Value::Long(to_long(ctx.transaction_index, "transactionIndex")?),
        ),
        (
            "timestampNs".to_owned(),
            Value::Long(to_long(ctx.timestamp_ns, "timestampNs")?),
        ),
        (
            "orderId".to_owned(),
            Value::String(event.order_id.to_string()),
        ),
        (
            "accountId".to_owned(),
            Value::Long(to_long(event.account_id, "accountId")?),
        ),
        (
            "takerAccountId".to_owned(),
            Value::Union(0, Box::new(Value::Null)),
        ),
        (
            "clientOrderId".to_owned(),
            opt_string(event.client_order_id.map(|id| id.to_string())),
        ),
        ("side".to_owned(), side_enum(order_side(event.order_id))),
        (
            "priceRaw".to_owned(),
            Value::Long(to_long(order_price_raw(event.order_id), "priceRaw")?),
        ),
        (
            "sizeRaw".to_owned(),
            Value::Long(to_long(event.size, "sizeRaw")?),
        ),
        (
            "remainingSizeRaw".to_owned(),
            Value::Union(1, Box::new(Value::Long(0))),
        ),
        (
            "canceledSizeRaw".to_owned(),
            opt_long(Some(event.size), "canceledSizeRaw")?,
        ),
        ("levelBeforeRaw".to_owned(), level_before),
        ("levelAfterRaw".to_owned(), level_after),
        ("makerFees".to_owned(), opt_ifixed(None)),
        ("pnl".to_owned(), opt_ifixed(None)),
        ("markPrice".to_owned(), opt_ifixed(None)),
        ("integratorFeePaidUsd".to_owned(), opt_ifixed(None)),
        (
            "cancelationReason".to_owned(),
            opt_int(Some(event.cancelation_reason)),
        ),
        ("reduceOnly".to_owned(), opt_bool(None)),
        (
            "expirationTimestampMs".to_owned(),
            Value::Union(0, Box::new(Value::Null)),
        ),
        ("integratorId".to_owned(), opt_u32_as_long(None)),
        ("integratorFeeRate".to_owned(), opt_u32_as_long(None)),
        (
            "bookPriceRaw".to_owned(),
            opt_long(event.book_price, "bookPriceRaw")?,
        ),
        (
            CHECKPOINT_FIELD.to_owned(),
            Value::Long(to_long(ctx.checkpoint, CHECKPOINT_FIELD)?),
        ),
        (
            EVENT_INDEX_FIELD.to_owned(),
            Value::Long(to_long(ctx.event_index, EVENT_INDEX_FIELD)?),
        ),
        (EVENT_SUB_INDEX_FIELD.to_owned(), Value::Long(0)),
        unreceived_field(),
    ]))
}

/// Builds an incremental Avro row for one `FilledMakerOrder` entry.
pub(crate) fn build_filled_maker_avro(
    ctx: &EventContext,
    sub_index: u32,
    event: &FilledMakerOrder,
    book_price: Option<u64>,
    change: Option<&OrderChange>,
) -> Result<Value> {
    let (level_before, level_after) = level_fields(change);
    Ok(Value::Record(vec![
        (
            "eventType".to_owned(),
            Value::Enum(2, "FilledMakerOrder".to_owned()),
        ),
        (
            "marketId".to_owned(),
            Value::String(event.market.to_string()),
        ),
        (
            "transactionDigest".to_owned(),
            Value::String(ctx.transaction_digest.clone()),
        ),
        (
            "transactionIndex".to_owned(),
            Value::Long(to_long(ctx.transaction_index, "transactionIndex")?),
        ),
        (
            "timestampNs".to_owned(),
            Value::Long(to_long(ctx.timestamp_ns, "timestampNs")?),
        ),
        (
            "orderId".to_owned(),
            Value::String(event.order_id.to_string()),
        ),
        (
            "accountId".to_owned(),
            Value::Long(to_long(event.maker_account_id, "accountId")?),
        ),
        (
            "takerAccountId".to_owned(),
            opt_long(Some(event.taker_account_id), "takerAccountId")?,
        ),
        (
            "clientOrderId".to_owned(),
            opt_string(event.client_order_id.map(|id| id.to_string())),
        ),
        ("side".to_owned(), side_enum(order_side(event.order_id))),
        (
            "priceRaw".to_owned(),
            Value::Long(to_long(order_price_raw(event.order_id), "priceRaw")?),
        ),
        (
            "sizeRaw".to_owned(),
            Value::Long(to_long(event.filled_size, "sizeRaw")?),
        ),
        (
            "remainingSizeRaw".to_owned(),
            opt_long(Some(event.remaining_size), "remainingSizeRaw")?,
        ),
        (
            "canceledSizeRaw".to_owned(),
            opt_long(Some(event.canceled_size), "canceledSizeRaw")?,
        ),
        ("levelBeforeRaw".to_owned(), level_before),
        ("levelAfterRaw".to_owned(), level_after),
        ("makerFees".to_owned(), opt_ifixed(Some(event.maker_fees))),
        ("pnl".to_owned(), opt_ifixed(Some(event.pnl))),
        ("markPrice".to_owned(), opt_ifixed(Some(event.mark_price))),
        (
            "integratorFeePaidUsd".to_owned(),
            opt_ifixed(Some(event.integrator_fee_paid_usd)),
        ),
        (
            "cancelationReason".to_owned(),
            opt_int(event.cancelation_reason),
        ),
        ("reduceOnly".to_owned(), opt_bool(None)),
        (
            "expirationTimestampMs".to_owned(),
            Value::Union(0, Box::new(Value::Null)),
        ),
        (
            "integratorId".to_owned(),
            opt_u32_as_long(event.integrator_id),
        ),
        ("integratorFeeRate".to_owned(), opt_u32_as_long(None)),
        (
            "bookPriceRaw".to_owned(),
            opt_long(book_price, "bookPriceRaw")?,
        ),
        (
            CHECKPOINT_FIELD.to_owned(),
            Value::Long(to_long(ctx.checkpoint, CHECKPOINT_FIELD)?),
        ),
        (
            EVENT_INDEX_FIELD.to_owned(),
            Value::Long(to_long(ctx.event_index, EVENT_INDEX_FIELD)?),
        ),
        (
            EVENT_SUB_INDEX_FIELD.to_owned(),
            Value::Long(i64::from(sub_index)),
        ),
        unreceived_field(),
    ]))
}

/// Builds a 1-minute full L3 order book snapshot Avro row.
pub(crate) fn build_snapshot_avro(
    timestamp_ns: i64,
    at: &CheckpointRef,
    market_id: &str,
    symbol: &str,
    book: &PerpsBook,
) -> Result<Value> {
    let orders = book
        .orders()
        .into_iter()
        .filter(|order| order.size_raw > 0)
        .map(|order| {
            Ok(Value::Record(vec![
                (
                    "orderId".to_owned(),
                    Value::String(order.order_id.to_string()),
                ),
                (
                    "accountId".to_owned(),
                    Value::Long(to_long(order.account_id, "accountId")?),
                ),
                (
                    "sizeRaw".to_owned(),
                    Value::Long(to_long(order.size_raw, "sizeRaw")?),
                ),
            ]))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Value::Record(vec![
        ("snapshotTimestampNs".to_owned(), Value::Long(timestamp_ns)),
        (
            "checkpoint".to_owned(),
            Value::Long(to_long(at.sequence, "checkpoint")?),
        ),
        (
            "checkpointDigest".to_owned(),
            Value::String(at.digest.clone()),
        ),
        unreceived_field(),
        ("marketId".to_owned(), Value::String(market_id.to_owned())),
        ("symbol".to_owned(), Value::String(symbol.to_owned())),
        ("orders".to_owned(), Value::Array(orders)),
    ]))
}
