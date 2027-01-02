//! Archive rows for `PENDLELOB` (`schemas/pendle_lob_event.avsc`).

use super::fills::OrderFilledV2;
use super::parse::{Book, BookEntry};
use apache_avro::types::Value;
use num_bigint::BigUint;

/// The fields every row carries.
pub(super) struct RowHeader {
    pub(super) sequence_number: i64,
    pub(super) timestamp_ns: i64,
    pub(super) received_ns: i64,
    pub(super) symbol: String,
    pub(super) precision_decimal: i8,
}

pub(super) enum Payload {
    Book(Book),
    Fill {
        fill: OrderFilledV2,
        py_index: BigUint,
    },
}

pub(super) fn row(header: RowHeader, payload: Payload) -> Value {
    let (event_type, payload) = match payload {
        Payload::Book(book) => (
            Value::Enum(1, "Book".to_owned()),
            Value::Union(0, Box::new(book_value(book))),
        ),
        Payload::Fill { fill, py_index } => (
            Value::Enum(2, "Fill".to_owned()),
            Value::Union(1, Box::new(fill_value(fill, &py_index))),
        ),
    };
    record([
        ("eventType", event_type),
        ("sequenceNumber", Value::Long(header.sequence_number)),
        ("timestampNs", Value::Long(header.timestamp_ns)),
        ("receivedTimestampNs", Value::Long(header.received_ns)),
        ("symbol", Value::String(header.symbol)),
        (
            "precisionDecimal",
            Value::Int(i32::from(header.precision_decimal)),
        ),
        ("payload", payload),
    ])
}

fn book_value(book: Book) -> Value {
    let side = |entries: Option<Vec<BookEntry>>| {
        nullable(
            entries.map(|entries| Value::Array(entries.into_iter().map(entry_value).collect())),
        )
    };
    record([
        ("longYieldEntries", side(book.long_yield_entries)),
        ("shortYieldEntries", side(book.short_yield_entries)),
    ])
}

fn entry_value(entry: BookEntry) -> Value {
    record([
        ("impliedApy", nullable(entry.implied_apy.map(Value::Double))),
        ("pySize", Value::String(entry.py_size)),
        ("notionalSize", Value::String(entry.notional_size)),
        (
            "incentiveQualifiedPySize",
            nullable(entry.incentive_qualified_py_size.map(Value::String)),
        ),
    ])
}

fn fill_value(fill: OrderFilledV2, py_index: &BigUint) -> Value {
    let amount = |raw: &BigUint| Value::String(raw.to_string());
    // Block, transaction and log positions are far below `i64::MAX`.
    let position = |raw: u64| Value::Long(raw as i64);
    record([
        ("orderHash", Value::String(fill.order_hash)),
        ("orderType", Value::Int(i32::from(fill.order_type))),
        ("token", Value::String(fill.token)),
        ("netInputFromMaker", amount(&fill.net_input_from_maker)),
        ("netOutputToMaker", amount(&fill.net_output_to_maker)),
        ("feeAmount", amount(&fill.fee_amount)),
        ("notionalVolume", amount(&fill.notional_volume)),
        ("maker", Value::String(fill.maker)),
        ("taker", Value::String(fill.taker)),
        ("pyIndex", amount(py_index)),
        ("blockNumber", position(fill.block_number)),
        ("transactionIndex", position(fill.transaction_index)),
        ("logIndex", position(fill.log_index)),
        ("transactionHash", Value::String(fill.transaction_hash)),
    ])
}

fn record<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Record(
        fields
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect(),
    )
}

fn nullable(value: Option<Value>) -> Value {
    match value {
        None => Value::Union(0, Box::new(Value::Null)),
        Some(value) => Value::Union(1, Box::new(value)),
    }
}
