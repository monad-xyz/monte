//! Aftermath Perpetuals funding event BCS decoder and Avro archive codec.
//!
//! Funding lives in its own market-scoped Avro stream
//! (`aftermath_perps_funding.avsc`) so order-book segments remain untouched.
//!
//! Verified mainnet Move event layouts in
//! [`EVENTS_MODULE`](super::events::EVENTS_MODULE):
//! - `UpdatedFunding` (104 bytes BCS):
//!   `ch_id: ID`, `cum_funding_rate_long: u256`, `cum_funding_rate_short: u256`,
//!   `funding_last_upd_ms: u64`.
//! - `SettledFunding` (168 bytes BCS):
//!   `ch_id: ID`, `account_id: u64`, `collateral_change_usd: u256`,
//!   `collateral_after: u256`, `mkt_funding_rate_long: u256`,
//!   `mkt_funding_rate_short: u256`.
//!
//! All `u256` fixed-point fields use Aftermath's signed 18-decimal `IFixed`
//! two's-complement encoding (`1e18 = 1.0`). Cumulative funding rates are
//! denominated in USD per 1 base unit.

use std::io::{Read, Write};
use std::sync::LazyLock;

use anyhow::{Context, Result, anyhow, bail, ensure};
use apache_avro::{Codec, Reader as AvroReader, Schema, Writer as AvroWriter, types::Value};

use crate::sui_bcs::{DecodeError, Reader};

use super::events::{EVENTS_MODULE, IFixed, MarketId};

/// Decimal precision of Aftermath's signed `IFixed` fixed-point type (`10^18`).
pub const IFIXED_DECIMALS: u32 = 18;
/// Scaling factor representing `1.0` in `IFixed` integer units (`10^18`).
pub const IFIXED_ONE: i128 = 1_000_000_000_000_000_000;
const IFIXED_SCALE_F64: f64 = 1e18;

static FUNDING_SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
    Schema::parse_str(include_str!("../../schemas/aftermath_perps_funding.avsc"))
        .expect("valid Aftermath Perps funding schema")
});

/// Returns the parsed Avro schema for `aftermath_perps_funding.avsc`.
pub fn funding_schema() -> &'static Schema {
    &FUNDING_SCHEMA
}

/// Converts a 32-byte little-endian two's-complement `IFixed` into an exact
/// signed `i128`, failing if the 256-bit value overflows `i128`.
pub fn ifixed_to_i128(value: IFixed) -> Result<i128> {
    let low: [u8; 16] = value.0[..16].try_into().expect("16-byte low half");
    let expected_sign_byte = if low[15] & 0x80 != 0 { 0xFF } else { 0x00 };
    if value.0[16..].iter().any(|&b| b != expected_sign_byte) {
        bail!(
            "IFixed value 0x{} overflows signed i128",
            hex::encode(value.0)
        );
    }
    Ok(i128::from_le_bytes(low))
}

/// Converts an exact signed `i128` into a 32-byte little-endian
/// two's-complement `IFixed`.
pub fn i128_to_ifixed(value: i128) -> IFixed {
    let mut bytes = [if value < 0 { 0xFF } else { 0x00 }; 32];
    bytes[..16].copy_from_slice(&value.to_le_bytes());
    IFixed(bytes)
}

/// Converts an 18-decimal signed `i128` fixed-point value to `f64`.
pub fn ifixed_i128_to_f64(value: i128) -> f64 {
    value as f64 / IFIXED_SCALE_F64
}

/// Market-wide funding index update emitted by `market::try_update_fundings`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatedFunding {
    pub market: MarketId,
    pub cum_funding_rate_long: IFixed,
    pub cum_funding_rate_short: IFixed,
    pub funding_last_upd_ms: u64,
}

impl UpdatedFunding {
    /// Exact signed 18-decimal cumulative long funding index.
    pub fn cum_funding_rate_long_i128(&self) -> Result<i128> {
        ifixed_to_i128(self.cum_funding_rate_long)
    }

    /// Exact signed 18-decimal cumulative short funding index.
    pub fn cum_funding_rate_short_i128(&self) -> Result<i128> {
        ifixed_to_i128(self.cum_funding_rate_short)
    }
}

/// Per-account funding settlement emitted by `clearing_house::settle_position_funding_and_emit`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettledFunding {
    pub market: MarketId,
    pub account_id: u64,
    /// Signed USD cash flow applied to the position (`< 0` paid, `> 0` received).
    pub collateral_change_usd: IFixed,
    /// Position collateral balance after settlement (18-decimal fixed-point).
    pub collateral_after: IFixed,
    /// Market cumulative long funding index snapshot at settlement.
    pub mkt_funding_rate_long: IFixed,
    /// Market cumulative short funding index snapshot at settlement.
    pub mkt_funding_rate_short: IFixed,
}

impl SettledFunding {
    /// Exact signed 18-decimal USD settlement cash flow.
    pub fn collateral_change_usd_i128(&self) -> Result<i128> {
        ifixed_to_i128(self.collateral_change_usd)
    }

    /// Exact signed 18-decimal collateral balance after settlement.
    pub fn collateral_after_i128(&self) -> Result<i128> {
        ifixed_to_i128(self.collateral_after)
    }

    /// Exact signed 18-decimal market cumulative long funding index.
    pub fn mkt_funding_rate_long_i128(&self) -> Result<i128> {
        ifixed_to_i128(self.mkt_funding_rate_long)
    }

    /// Exact signed 18-decimal market cumulative short funding index.
    pub fn mkt_funding_rate_short_i128(&self) -> Result<i128> {
        ifixed_to_i128(self.mkt_funding_rate_short)
    }
}

/// Decoded Aftermath Perpetuals funding Move event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FundingEvent {
    UpdatedFunding(UpdatedFunding),
    SettledFunding(SettledFunding),
}

/// Decodes one Move funding event (`UpdatedFunding` or `SettledFunding`) from
/// its full Move type string and raw BCS payload.
///
/// Consumes the entire BCS slice and returns `Err(DecodeError::TrailingBytes)`
/// if the on-chain layout changes. Returns `Ok(None)` for unrelated events or
/// packages.
pub fn decode_funding_event(
    event_type: &str,
    contents: &[u8],
) -> Result<Option<FundingEvent>, DecodeError> {
    let Some(name) = event_type
        .strip_prefix(EVENTS_MODULE)
        .and_then(|rest| rest.strip_prefix("::"))
    else {
        return Ok(None);
    };
    let mut reader = Reader::new(contents);
    let event = match name {
        "UpdatedFunding" => FundingEvent::UpdatedFunding(updated_funding(&mut reader)?),
        "SettledFunding" => FundingEvent::SettledFunding(settled_funding(&mut reader)?),
        _ => return Ok(None),
    };
    reader.finish()?;
    Ok(Some(event))
}

fn updated_funding(reader: &mut Reader<'_>) -> Result<UpdatedFunding, DecodeError> {
    Ok(UpdatedFunding {
        market: MarketId(reader.bytes32()?),
        cum_funding_rate_long: IFixed(reader.bytes32()?),
        cum_funding_rate_short: IFixed(reader.bytes32()?),
        funding_last_upd_ms: reader.u64()?,
    })
}

fn settled_funding(reader: &mut Reader<'_>) -> Result<SettledFunding, DecodeError> {
    Ok(SettledFunding {
        market: MarketId(reader.bytes32()?),
        account_id: reader.u64()?,
        collateral_change_usd: IFixed(reader.bytes32()?),
        collateral_after: IFixed(reader.bytes32()?),
        mkt_funding_rate_long: IFixed(reader.bytes32()?),
        mkt_funding_rate_short: IFixed(reader.bytes32()?),
    })
}

/// Origin kind of a row in `aftermath_perps_funding.avsc`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FundingEventKind {
    SegmentSeed,
    UpdatedFunding,
    SettledFunding,
}

impl FundingEventKind {
    fn as_avro_enum(self) -> (u32, &'static str) {
        match self {
            Self::SegmentSeed => (0, "SegmentSeed"),
            Self::UpdatedFunding => (1, "UpdatedFunding"),
            Self::SettledFunding => (2, "SettledFunding"),
        }
    }

    fn from_avro_symbol(symbol: &str) -> Result<Self> {
        match symbol {
            "SegmentSeed" => Ok(Self::SegmentSeed),
            "UpdatedFunding" => Ok(Self::UpdatedFunding),
            "SettledFunding" => Ok(Self::SettledFunding),
            other => bail!("unknown AftermathPerpsFundingEventKind symbol `{other}`"),
        }
    }

    fn order_rank(self) -> u8 {
        match self {
            Self::SegmentSeed => 0,
            Self::UpdatedFunding => 1,
            Self::SettledFunding => 2,
        }
    }
}

/// Checkpoint and market context shared when constructing [`FundingRecord`]s.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FundingRecordContext {
    pub checkpoint: u64,
    pub tx_digest: String,
    pub event_index: u64,
    pub timestamp_ns: u64,
    pub instrument: String,
    pub index_price_e9: Option<i64>,
    pub mark_price_e9: Option<i64>,
    pub collateral_decimals: u8,
}

/// One typed row of the `aftermath_perps_funding.avsc` archive schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FundingRecord {
    pub checkpoint: u64,
    pub tx_digest: String,
    pub event_index: u64,
    pub timestamp_ns: u64,
    pub clearing_house_id: String,
    pub instrument: String,
    pub cum_funding_rate_long_ifixed: i128,
    pub cum_funding_rate_short_ifixed: i128,
    pub index_price_e9: Option<i64>,
    pub mark_price_e9: Option<i64>,
    pub collateral_decimals: u8,
    pub event_kind: FundingEventKind,
    pub funding_last_upd_ms: Option<u64>,
    pub account_id: Option<u64>,
    pub collateral_change_usd_ifixed: Option<i128>,
    pub collateral_after_ifixed: Option<i128>,
}

impl FundingRecord {
    /// Builds a `FundingRecord` from a decoded `UpdatedFunding` Move event.
    pub fn from_updated_funding(
        ctx: &FundingRecordContext,
        event: &UpdatedFunding,
    ) -> Result<Self> {
        Ok(Self {
            checkpoint: ctx.checkpoint,
            tx_digest: ctx.tx_digest.clone(),
            event_index: ctx.event_index,
            timestamp_ns: ctx.timestamp_ns,
            clearing_house_id: event.market.to_string(),
            instrument: ctx.instrument.clone(),
            cum_funding_rate_long_ifixed: event.cum_funding_rate_long_i128()?,
            cum_funding_rate_short_ifixed: event.cum_funding_rate_short_i128()?,
            index_price_e9: ctx.index_price_e9,
            mark_price_e9: ctx.mark_price_e9,
            collateral_decimals: ctx.collateral_decimals,
            event_kind: FundingEventKind::UpdatedFunding,
            funding_last_upd_ms: Some(event.funding_last_upd_ms),
            account_id: None,
            collateral_change_usd_ifixed: None,
            collateral_after_ifixed: None,
        })
    }

    /// Builds a `FundingRecord` from a decoded `SettledFunding` Move event.
    pub fn from_settled_funding(
        ctx: &FundingRecordContext,
        event: &SettledFunding,
    ) -> Result<Self> {
        Ok(Self {
            checkpoint: ctx.checkpoint,
            tx_digest: ctx.tx_digest.clone(),
            event_index: ctx.event_index,
            timestamp_ns: ctx.timestamp_ns,
            clearing_house_id: event.market.to_string(),
            instrument: ctx.instrument.clone(),
            cum_funding_rate_long_ifixed: event.mkt_funding_rate_long_i128()?,
            cum_funding_rate_short_ifixed: event.mkt_funding_rate_short_i128()?,
            index_price_e9: ctx.index_price_e9,
            mark_price_e9: ctx.mark_price_e9,
            collateral_decimals: ctx.collateral_decimals,
            event_kind: FundingEventKind::SettledFunding,
            funding_last_upd_ms: None,
            account_id: Some(event.account_id),
            collateral_change_usd_ifixed: Some(event.collateral_change_usd_i128()?),
            collateral_after_ifixed: Some(event.collateral_after_i128()?),
        })
    }

    /// Builds a `SegmentSeed` row that carries the last known cumulative
    /// funding indices across a segment or recorder restart boundary.
    pub fn segment_seed(
        checkpoint: u64,
        timestamp_ns: u64,
        clearing_house_id: impl Into<String>,
        instrument: impl Into<String>,
        cum_funding_rate_long_ifixed: i128,
        cum_funding_rate_short_ifixed: i128,
        collateral_decimals: u8,
        funding_last_upd_ms: Option<u64>,
    ) -> Self {
        Self {
            checkpoint,
            tx_digest: String::new(),
            event_index: 0,
            timestamp_ns,
            clearing_house_id: clearing_house_id.into(),
            instrument: instrument.into(),
            cum_funding_rate_long_ifixed,
            cum_funding_rate_short_ifixed,
            index_price_e9: None,
            mark_price_e9: None,
            collateral_decimals,
            event_kind: FundingEventKind::SegmentSeed,
            funding_last_upd_ms,
            account_id: None,
            collateral_change_usd_ifixed: None,
            collateral_after_ifixed: None,
        }
    }

    /// Canonical sort key `(checkpoint, event_index, kind_rank)`.
    pub fn sort_key(&self) -> (u64, u64, u8) {
        (
            self.checkpoint,
            self.event_index,
            self.event_kind.order_rank(),
        )
    }
}

fn u64_to_avro_long(value: u64, field: &str) -> Result<i64> {
    i64::try_from(value).with_context(|| format!("{field} ({value}) exceeds Avro long range"))
}

fn avro_long_to_u64(value: i64, field: &str) -> Result<u64> {
    u64::try_from(value).with_context(|| format!("{field} ({value}) must be non-negative"))
}

fn opt_long(value: Option<i64>) -> Value {
    match value {
        Some(v) => Value::Union(1, Box::new(Value::Long(v))),
        None => Value::Union(0, Box::new(Value::Null)),
    }
}

fn opt_u64_long(value: Option<u64>, field: &str) -> Result<Value> {
    match value {
        Some(v) => Ok(Value::Union(
            1,
            Box::new(Value::Long(u64_to_avro_long(v, field)?)),
        )),
        None => Ok(Value::Union(0, Box::new(Value::Null))),
    }
}

fn opt_i128_string(value: Option<i128>) -> Value {
    match value {
        Some(v) => Value::Union(1, Box::new(Value::String(v.to_string()))),
        None => Value::Union(0, Box::new(Value::Null)),
    }
}

/// Encodes a [`FundingRecord`] into an Avro `Value` matching
/// `aftermath_perps_funding.avsc`.
pub fn funding_record_to_avro(record: &FundingRecord) -> Result<Value> {
    let (kind_idx, kind_name) = record.event_kind.as_avro_enum();
    Ok(Value::Record(vec![
        (
            "checkpoint".to_owned(),
            Value::Long(u64_to_avro_long(record.checkpoint, "checkpoint")?),
        ),
        (
            "tx_digest".to_owned(),
            Value::String(record.tx_digest.clone()),
        ),
        (
            "event_index".to_owned(),
            Value::Long(u64_to_avro_long(record.event_index, "event_index")?),
        ),
        (
            "timestamp_ns".to_owned(),
            Value::Long(u64_to_avro_long(record.timestamp_ns, "timestamp_ns")?),
        ),
        (
            "clearing_house_id".to_owned(),
            Value::String(record.clearing_house_id.clone()),
        ),
        (
            "instrument".to_owned(),
            Value::String(record.instrument.clone()),
        ),
        (
            "cum_funding_rate_long_ifixed".to_owned(),
            Value::String(record.cum_funding_rate_long_ifixed.to_string()),
        ),
        (
            "cum_funding_rate_short_ifixed".to_owned(),
            Value::String(record.cum_funding_rate_short_ifixed.to_string()),
        ),
        ("index_price_e9".to_owned(), opt_long(record.index_price_e9)),
        ("mark_price_e9".to_owned(), opt_long(record.mark_price_e9)),
        (
            "collateral_decimals".to_owned(),
            Value::Int(i32::from(record.collateral_decimals)),
        ),
        (
            "event_kind".to_owned(),
            Value::Enum(kind_idx, kind_name.to_owned()),
        ),
        (
            "funding_last_upd_ms".to_owned(),
            opt_u64_long(record.funding_last_upd_ms, "funding_last_upd_ms")?,
        ),
        (
            "account_id".to_owned(),
            opt_u64_long(record.account_id, "account_id")?,
        ),
        (
            "collateral_change_usd_ifixed".to_owned(),
            opt_i128_string(record.collateral_change_usd_ifixed),
        ),
        (
            "collateral_after_ifixed".to_owned(),
            opt_i128_string(record.collateral_after_ifixed),
        ),
    ]))
}

/// Decodes an Avro `Value` read from `aftermath_perps_funding.avsc` into a
/// [`FundingRecord`], preserving exact `i128` fixed-point precision.
pub fn avro_to_funding_record(value: &Value) -> Result<FundingRecord> {
    let Value::Record(fields) = value else {
        bail!("expected Avro record for FundingRecord");
    };
    let field = |name: &str| -> Result<&Value> {
        fields
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v)
            .ok_or_else(|| anyhow!("missing Avro field `{name}`"))
    };
    let req_long = |name: &str| -> Result<i64> {
        match field(name)? {
            Value::Long(v) => Ok(*v),
            other => bail!("field `{name}` expected long, got {other:?}"),
        }
    };
    let req_str = |name: &str| -> Result<String> {
        match field(name)? {
            Value::String(s) => Ok(s.clone()),
            other => bail!("field `{name}` expected string, got {other:?}"),
        }
    };
    let req_i128 = |name: &str| -> Result<i128> {
        let s = req_str(name)?;
        s.parse::<i128>()
            .with_context(|| format!("field `{name}` invalid i128 `{s}`"))
    };
    let opt_long_val = |name: &str| -> Result<Option<i64>> {
        match field(name)? {
            Value::Union(_, inner) => match inner.as_ref() {
                Value::Null => Ok(None),
                Value::Long(v) => Ok(Some(*v)),
                other => bail!("field `{name}` expected null|long, got {other:?}"),
            },
            Value::Null => Ok(None),
            Value::Long(v) => Ok(Some(*v)),
            other => bail!("field `{name}` expected union(null, long), got {other:?}"),
        }
    };
    let opt_u64_val = |name: &str| -> Result<Option<u64>> {
        opt_long_val(name)?
            .map(|v| avro_long_to_u64(v, name))
            .transpose()
    };
    let opt_i128_val = |name: &str| -> Result<Option<i128>> {
        let text = match field(name)? {
            Value::Union(_, inner) => match inner.as_ref() {
                Value::Null => None,
                Value::String(s) => Some(s.as_str()),
                other => bail!("field `{name}` expected null|string, got {other:?}"),
            },
            Value::Null => None,
            Value::String(s) => Some(s.as_str()),
            other => bail!("field `{name}` expected union(null, string), got {other:?}"),
        };
        text.map(|s| {
            s.parse::<i128>()
                .with_context(|| format!("field `{name}` invalid i128 `{s}`"))
        })
        .transpose()
    };

    let collateral_decimals = match field("collateral_decimals")? {
        Value::Int(v) => u8::try_from(*v)
            .with_context(|| format!("collateral_decimals ({v}) out of u8 range"))?,
        other => bail!("field `collateral_decimals` expected int, got {other:?}"),
    };
    let event_kind = match field("event_kind")? {
        Value::Enum(_, symbol) => FundingEventKind::from_avro_symbol(symbol)?,
        Value::String(symbol) => FundingEventKind::from_avro_symbol(symbol)?,
        other => bail!("field `event_kind` expected enum, got {other:?}"),
    };

    Ok(FundingRecord {
        checkpoint: avro_long_to_u64(req_long("checkpoint")?, "checkpoint")?,
        tx_digest: req_str("tx_digest")?,
        event_index: avro_long_to_u64(req_long("event_index")?, "event_index")?,
        timestamp_ns: avro_long_to_u64(req_long("timestamp_ns")?, "timestamp_ns")?,
        clearing_house_id: req_str("clearing_house_id")?,
        instrument: req_str("instrument")?,
        cum_funding_rate_long_ifixed: req_i128("cum_funding_rate_long_ifixed")?,
        cum_funding_rate_short_ifixed: req_i128("cum_funding_rate_short_ifixed")?,
        index_price_e9: opt_long_val("index_price_e9")?,
        mark_price_e9: opt_long_val("mark_price_e9")?,
        collateral_decimals,
        event_kind,
        funding_last_upd_ms: opt_u64_val("funding_last_upd_ms")?,
        account_id: opt_u64_val("account_id")?,
        collateral_change_usd_ifixed: opt_i128_val("collateral_change_usd_ifixed")?,
        collateral_after_ifixed: opt_i128_val("collateral_after_ifixed")?,
    })
}

/// Validates that funding records belong to a single market and are
/// monotonically ordered by `(checkpoint, event_index)` and `timestamp_ns`.
pub fn validate_checkpoint_order(records: &[FundingRecord]) -> Result<()> {
    let mut prev: Option<&FundingRecord> = None;
    for (idx, rec) in records.iter().enumerate() {
        if let Some(prev) = prev {
            ensure!(
                rec.clearing_house_id == prev.clearing_house_id,
                "funding stream mixed clearing houses at row {idx}: {} vs {}",
                prev.clearing_house_id,
                rec.clearing_house_id
            );
            ensure!(
                rec.checkpoint >= prev.checkpoint,
                "funding checkpoint regression at row {idx}: {} < {}",
                rec.checkpoint,
                prev.checkpoint
            );
            ensure!(
                rec.timestamp_ns >= prev.timestamp_ns,
                "funding timestamp regression at row {idx}: {} < {}",
                rec.timestamp_ns,
                prev.timestamp_ns
            );
            if rec.checkpoint == prev.checkpoint {
                ensure!(
                    rec.sort_key() >= prev.sort_key(),
                    "funding event order regression within checkpoint {} at row {idx}",
                    rec.checkpoint
                );
            }
        }
        prev = Some(rec);
    }
    Ok(())
}

/// Writes funding records to an Avro container stream after verifying
/// checkpoint ordering.
pub fn write_funding_avro<W: Write>(writer: W, records: &[FundingRecord]) -> Result<usize> {
    validate_checkpoint_order(records)?;
    let mut avro_writer = AvroWriter::builder()
        .schema(funding_schema())
        .writer(writer)
        .codec(Codec::Null)
        .build();
    for record in records {
        let value = funding_record_to_avro(record)?;
        avro_writer
            .append(value)
            .context("append funding record to Avro writer")?;
    }
    avro_writer
        .flush()
        .context("flush funding Avro container")?;
    Ok(records.len())
}

/// Reads all [`FundingRecord`] rows from an Avro container stream and validates
/// checkpoint ordering.
pub fn read_funding_avro<R: Read>(reader: R) -> Result<Vec<FundingRecord>> {
    let avro_reader =
        AvroReader::with_schema(funding_schema(), reader).context("open funding Avro reader")?;
    let mut records = Vec::new();
    for item in avro_reader {
        let value = item.context("read funding Avro row")?;
        records.push(avro_to_funding_record(&value)?);
    }
    validate_checkpoint_order(&records)?;
    Ok(records)
}

/// Stitches ordered funding segments across segment/recorder restarts.
///
/// When segment `k + 1` opens with a [`FundingEventKind::SegmentSeed`] row:
/// - If it lands at the exact carried-over checkpoint (`seed.checkpoint == last.checkpoint`),
///   its cumulative long/short funding indices must match the previous segment's
///   final state, and the redundant boundary seed row is deduplicated.
/// - If it lands at a strictly newer checkpoint (`seed.checkpoint > last.checkpoint`)
///   carrying forward the cumulative indices unchanged, it is kept as a valid
///   continuity anchor.
pub fn stitch_funding_segments(segments: &[Vec<FundingRecord>]) -> Result<Vec<FundingRecord>> {
    let mut merged: Vec<FundingRecord> = Vec::new();
    for (seg_idx, segment) in segments.iter().enumerate() {
        validate_checkpoint_order(segment)
            .with_context(|| format!("invalid ordering inside funding segment {seg_idx}"))?;
        for (row_idx, record) in segment.iter().enumerate() {
            if let Some(last) = merged.last() {
                ensure!(
                    record.clearing_house_id == last.clearing_house_id,
                    "segment {seg_idx} row {row_idx} clearing_house_id mismatch: {} vs {}",
                    last.clearing_house_id,
                    record.clearing_house_id
                );
                if row_idx == 0 && record.event_kind == FundingEventKind::SegmentSeed {
                    ensure!(
                        record.checkpoint >= last.checkpoint,
                        "segment {seg_idx} seed checkpoint {} precedes prior checkpoint {}",
                        record.checkpoint,
                        last.checkpoint
                    );
                    if record.checkpoint == last.checkpoint {
                        ensure!(
                            record.cum_funding_rate_long_ifixed
                                == last.cum_funding_rate_long_ifixed
                                && record.cum_funding_rate_short_ifixed
                                    == last.cum_funding_rate_short_ifixed,
                            "segment {seg_idx} seed at checkpoint {} diverged from prior segment cumulative indices",
                            record.checkpoint
                        );
                        continue;
                    }
                }
            }
            merged.push(record.clone());
        }
    }
    validate_checkpoint_order(&merged)?;
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event_type(name: &str) -> String {
        format!("{EVENTS_MODULE}::{name}")
    }

    // Captured from Sui mainnet `UpdatedFunding` event (104 bytes BCS).
    const MAINNET_UPDATED_FUNDING_HEX: &str = concat!(
        "283151e19805b62facea16933bdd61118f99d0ca7881f7a9f4536e77231c12fb",
        "92fd4054a4772d00000000000000000000000000000000000000000000000000",
        "92fd4054a4772d00000000000000000000000000000000000000000000000000",
        "4494bf5ba2010000",
    );

    // Captured from Sui mainnet `SettledFunding` event with positive settlement (168 bytes BCS).
    const MAINNET_SETTLED_POS_HEX: &str = concat!(
        "ad3aba072be413d3fc6acc18547c93cb5bc76f313d45d720622df632223da827",
        "ce06000000000000",
        "f13775c56b8a0000000000000000000000000000000000000000000000000000",
        "b6402374d1b64929010000000000000000000000000000000000000000000000",
        "6c1f015854de0900000000000000000000000000000000000000000000000000",
        "6c1f015854de0900000000000000000000000000000000000000000000000000",
    );

    // Captured from Sui mainnet `SettledFunding` event with negative settlement (168 bytes BCS).
    const MAINNET_SETTLED_NEG_HEX: &str = concat!(
        "5dd43224d7fbf4e726ecd03e4eb620094d7a37d356f85734714ebaceb08211ee",
        "3201000000000000",
        "b5ba0c6a5945ffffffffffffffffffffffffffffffffffffffffffffffffffff",
        "4bb2cb7faec03d12000000000000000000000000000000000000000000000000",
        "a791f382823064b6000000000000000000000000000000000000000000000000",
        "a791f382823064b6000000000000000000000000000000000000000000000000",
    );

    // Captured from Sui mainnet `SettledFunding` with negative cumulative market rates.
    const MAINNET_SETTLED_NEG_RATES_HEX: &str = concat!(
        "db4935f2a4469eadca7a86a382288b919c495287202fae0db224e6555efe1e23",
        "ce06000000000000",
        "0000000000000000000000000000000000000000000000000000000000000000",
        "e0e65622e0d2e800000000000000000000000000000000000000000000000000",
        "1aaa1f31f7f1c7e0ffffffffffffffffffffffffffffffffffffffffffffffff",
        "1aaa1f31f7f1c7e0ffffffffffffffffffffffffffffffffffffffffffffffff",
    );

    #[test]
    fn decodes_mainnet_updated_funding_event() {
        let bytes = hex::decode(MAINNET_UPDATED_FUNDING_HEX).unwrap();
        let Some(FundingEvent::UpdatedFunding(ev)) =
            decode_funding_event(&event_type("UpdatedFunding"), &bytes).unwrap()
        else {
            panic!("expected UpdatedFunding");
        };
        assert_eq!(
            ev.market,
            MarketId::from_hex(
                "0x283151e19805b62facea16933bdd61118f99d0ca7881f7a9f4536e77231c12fb"
            )
            .unwrap()
        );
        assert_eq!(
            ev.cum_funding_rate_long_i128().unwrap(),
            12_797_921_623_866_770
        );
        assert_eq!(
            ev.cum_funding_rate_short_i128().unwrap(),
            12_797_921_623_866_770
        );
        assert_eq!(ev.funding_last_upd_ms, 1_796_835_611_716);
    }

    #[test]
    fn decodes_mainnet_settled_funding_positive_and_negative() {
        let pos_bytes = hex::decode(MAINNET_SETTLED_POS_HEX).unwrap();
        let Some(FundingEvent::SettledFunding(pos)) =
            decode_funding_event(&event_type("SettledFunding"), &pos_bytes).unwrap()
        else {
            panic!("expected SettledFunding");
        };
        assert_eq!(pos.account_id, 1742);
        assert_eq!(
            pos.collateral_change_usd_i128().unwrap(),
            152_195_478_927_345
        );
        assert_eq!(
            pos.collateral_after_i128().unwrap(),
            21_421_854_113_277_362_358
        );
        assert_eq!(
            pos.mkt_funding_rate_long_i128().unwrap(),
            2_777_728_625_483_628
        );
        assert_eq!(
            pos.mkt_funding_rate_short_i128().unwrap(),
            2_777_728_625_483_628
        );

        let neg_bytes = hex::decode(MAINNET_SETTLED_NEG_HEX).unwrap();
        let Some(FundingEvent::SettledFunding(neg)) =
            decode_funding_event(&event_type("SettledFunding"), &neg_bytes).unwrap()
        else {
            panic!("expected SettledFunding");
        };
        assert_eq!(neg.account_id, 306);
        assert_eq!(
            neg.collateral_change_usd_i128().unwrap(),
            -205_224_643_085_643
        );
        assert_eq!(
            neg.collateral_after_i128().unwrap(),
            1_314_418_521_962_951_243
        );
        assert_eq!(
            neg.mkt_funding_rate_long_i128().unwrap(),
            13_142_682_949_674_832_295
        );

        let neg_rates_bytes = hex::decode(MAINNET_SETTLED_NEG_RATES_HEX).unwrap();
        let Some(FundingEvent::SettledFunding(nr)) =
            decode_funding_event(&event_type("SettledFunding"), &neg_rates_bytes).unwrap()
        else {
            panic!("expected SettledFunding");
        };
        assert_eq!(nr.collateral_change_usd_i128().unwrap(), 0);
        assert_eq!(
            nr.mkt_funding_rate_long_i128().unwrap(),
            -2_249_563_444_864_898_534
        );
        assert_eq!(
            nr.mkt_funding_rate_short_i128().unwrap(),
            -2_249_563_444_864_898_534
        );
    }

    #[test]
    fn rejects_invalid_bcs_and_ignores_unrelated_events() {
        assert_eq!(
            decode_funding_event(&event_type("PostedOrder"), &[1, 2, 3]),
            Ok(None)
        );
        assert_eq!(
            decode_funding_event("0x2::events::UpdatedFunding", &[1, 2, 3]),
            Ok(None)
        );

        let mut bytes = hex::decode(MAINNET_UPDATED_FUNDING_HEX).unwrap();
        bytes.push(0);
        assert!(matches!(
            decode_funding_event(&event_type("UpdatedFunding"), &bytes),
            Err(DecodeError::TrailingBytes { remaining: 1 })
        ));
        bytes.truncate(64);
        assert!(matches!(
            decode_funding_event(&event_type("UpdatedFunding"), &bytes),
            Err(DecodeError::Truncated { .. })
        ));
    }

    #[test]
    fn ifixed_i128_round_trip_and_overflow_rejection() {
        for sample in [
            0_i128,
            1,
            -1,
            IFIXED_ONE,
            -IFIXED_ONE,
            123_456_789_012_345_678_901_234_567_i128,
            -123_456_789_012_345_678_901_234_567_i128,
            i128::MAX,
            i128::MIN,
        ] {
            let encoded = i128_to_ifixed(sample);
            assert_eq!(ifixed_to_i128(encoded).unwrap(), sample);
        }

        // Set bit 128 -> value = 2^128, which overflows signed i128.
        let mut overflow = [0u8; 32];
        overflow[16] = 1;
        assert!(ifixed_to_i128(IFixed(overflow)).is_err());
    }

    #[test]
    fn avro_round_trip_preserves_exact_i128_precision() {
        let ch = "0x283151e19805b62facea16933bdd61118f99d0ca7881f7a9f4536e77231c12fb";
        let high_precision_long: i128 = 987_654_321_098_765_432_109_876_543;
        let high_precision_short: i128 = -987_654_321_098_765_432_109_876_541;
        let seed = FundingRecord::segment_seed(
            100,
            1_700_000_000_000_000_000,
            ch,
            "AFPERPS.BTCUSDCP",
            high_precision_long,
            high_precision_short,
            6,
            Some(1_700_000_000_000),
        );

        let updated_ev = UpdatedFunding {
            market: MarketId::from_hex(ch).unwrap(),
            cum_funding_rate_long: i128_to_ifixed(high_precision_long + 1_234_567_890_123_456_789),
            cum_funding_rate_short: i128_to_ifixed(
                high_precision_short + 1_234_567_890_123_456_789,
            ),
            funding_last_upd_ms: 1_700_000_060_000,
        };
        let upd = FundingRecord::from_updated_funding(
            &FundingRecordContext {
                checkpoint: 101,
                tx_digest: "TxDigest1".to_owned(),
                event_index: 3,
                timestamp_ns: 1_700_000_060_000_000_000,
                instrument: "AFPERPS.BTCUSDCP".to_owned(),
                index_price_e9: Some(95_000_000_000_000),
                mark_price_e9: Some(95_010_000_000_000),
                collateral_decimals: 6,
            },
            &updated_ev,
        )
        .unwrap();

        let settled_ev = SettledFunding {
            market: MarketId::from_hex(ch).unwrap(),
            account_id: 42,
            collateral_change_usd: i128_to_ifixed(-5_555_555_555_555_555_555),
            collateral_after: i128_to_ifixed(1_000_000_000_000_000_000_000),
            mkt_funding_rate_long: updated_ev.cum_funding_rate_long,
            mkt_funding_rate_short: updated_ev.cum_funding_rate_short,
        };
        let settled = FundingRecord::from_settled_funding(
            &FundingRecordContext {
                checkpoint: 101,
                tx_digest: "TxDigest1".to_owned(),
                event_index: 4,
                timestamp_ns: 1_700_000_060_000_000_000,
                instrument: "AFPERPS.BTCUSDCP".to_owned(),
                index_price_e9: None,
                mark_price_e9: None,
                collateral_decimals: 6,
            },
            &settled_ev,
        )
        .unwrap();

        let original = vec![seed, upd, settled];
        let mut buf = Vec::new();
        let written = write_funding_avro(&mut buf, &original).unwrap();
        assert_eq!(written, 3);

        let decoded = read_funding_avro(buf.as_slice()).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn validates_checkpoint_ordering_and_rejects_regressions() {
        let ch = "0x283151e19805b62facea16933bdd61118f99d0ca7881f7a9f4536e77231c12fb";
        let r1 = FundingRecord::segment_seed(200, 2_000, ch, "AFPERPS.SUIUSDCP", 10, 10, 6, None);
        let r2 = FundingRecord::segment_seed(199, 2_001, ch, "AFPERPS.SUIUSDCP", 10, 10, 6, None);
        assert!(validate_checkpoint_order(&[r1.clone(), r2]).is_err());

        let r3 = FundingRecord::segment_seed(201, 1_999, ch, "AFPERPS.SUIUSDCP", 10, 10, 6, None);
        assert!(validate_checkpoint_order(&[r1, r3]).is_err());
    }

    #[test]
    fn stitches_segment_restart_seeds_cleanly_and_catches_divergence() {
        let ch = "0x283151e19805b62facea16933bdd61118f99d0ca7881f7a9f4536e77231c12fb";
        let seg1 = vec![
            FundingRecord::segment_seed(100, 1_000, ch, "AFPERPS.SUIUSDCP", 500, 500, 6, None),
            FundingRecord {
                checkpoint: 105,
                tx_digest: "Tx105".to_owned(),
                event_index: 2,
                timestamp_ns: 1_500,
                clearing_house_id: ch.to_owned(),
                instrument: "AFPERPS.SUIUSDCP".to_owned(),
                cum_funding_rate_long_ifixed: 750,
                cum_funding_rate_short_ifixed: 750,
                index_price_e9: None,
                mark_price_e9: None,
                collateral_decimals: 6,
                event_kind: FundingEventKind::UpdatedFunding,
                funding_last_upd_ms: Some(1_500),
                account_id: None,
                collateral_change_usd_ifixed: None,
                collateral_after_ifixed: None,
            },
        ];

        // Segment 2 restarts at the exact boundary checkpoint 105 with identical carried index.
        let seg2 = vec![
            FundingRecord::segment_seed(105, 1_500, ch, "AFPERPS.SUIUSDCP", 750, 750, 6, None),
            FundingRecord {
                checkpoint: 110,
                tx_digest: "Tx110".to_owned(),
                event_index: 1,
                timestamp_ns: 2_000,
                clearing_house_id: ch.to_owned(),
                instrument: "AFPERPS.SUIUSDCP".to_owned(),
                cum_funding_rate_long_ifixed: 900,
                cum_funding_rate_short_ifixed: 900,
                index_price_e9: None,
                mark_price_e9: None,
                collateral_decimals: 6,
                event_kind: FundingEventKind::UpdatedFunding,
                funding_last_upd_ms: Some(2_000),
                account_id: None,
                collateral_change_usd_ifixed: None,
                collateral_after_ifixed: None,
            },
        ];

        let stitched = stitch_funding_segments(&[seg1.clone(), seg2]).unwrap();
        assert_eq!(stitched.len(), 3);
        assert_eq!(stitched[0].checkpoint, 100);
        assert_eq!(stitched[1].checkpoint, 105);
        assert_eq!(stitched[2].checkpoint, 110);
        assert_eq!(stitched[2].cum_funding_rate_long_ifixed, 900);

        // Divergent restart seed at checkpoint 105 must fail loudly.
        let bad_seg2 = vec![FundingRecord::segment_seed(
            105,
            1_500,
            ch,
            "AFPERPS.SUIUSDCP",
            0,
            0,
            6,
            None,
        )];
        assert!(stitch_funding_segments(&[seg1, bad_seg2]).is_err());
    }
}
