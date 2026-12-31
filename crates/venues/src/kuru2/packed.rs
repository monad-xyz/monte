//! KURU2 OrderBook event payloads.
//!
//! The orderbook reports book changes and fills in two packed events, each a
//! concatenation of fixed-width records:
//!
//! - `BookUpdatesPacked`: 39-byte records. A *live* record is an order now
//!   resting; a *delete* removes an order's remaining size without a trade; a
//!   *sentinel* (not live, `userId = 0`) only reports an operation outcome.
//! - `TradesPacked`: 64-byte records, one per maker fill, active or passive.
//!
//! Layouts follow the Kuru indexing reference (contract revision `cdac5ae1`,
//! deployed unchanged in record width at `bcf0b7c8`).

/// `BookUpdatesPacked(uint40 indexed accountId, address indexed executor, bytes32 clientOrderId, bytes packedUpdates)`
pub const BOOK_UPDATES_PACKED_TOPIC0: &str =
    "0x6e2244ce87961f72e8c2ee9b591b21e76de1f24c3bea5f2a46f4220b0b33b696";
/// `TradesPacked(uint40 indexed accountId, address indexed executor, bytes32 clientOrderId, uint24 effectiveTakerFeePps, address builder, uint24 builderFeePps, bytes packedTrades)`
pub const TRADES_PACKED_TOPIC0: &str =
    "0xd126230928993abffb76b037ac3715a8c9048d698c12fc0b17b0bc7647c81b79";
/// `PassiveBandUpdated(uint32 indexed lowPrice, uint128 baseAtHigh, uint128 quoteAtLow, uint128 totalShares)`
pub const PASSIVE_BAND_UPDATED_TOPIC0: &str =
    "0xa09abb59f91c24fe2d0168e22f37e1753dea9034387bbec333a589f9f26f2e04";

const BOOK_RECORD_BYTES: usize = 39;
const TRADE_RECORD_BYTES: usize = 64;
/// Fee rates are parts per `PPS_DENOMINATOR`: 1 bps is 1_000.
pub const PPS_DENOMINATOR: u128 = 10_000_000;
/// `replacementSlot` and sentinel `slotIdx` for a native `batch` order.
pub const NATIVE_ORDER_SLOT: u8 = 0xff;

/// Terminal result of one submitted operation, carried on its tagged record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    None,
    Filled,
    Rested,
    CompletedNoRest,
    IocPartial,
    IocUnfilled,
    PostOnlyNotPlaced,
    Cancelled,
    ProtocolCancelled,
    CancelNoop,
    DustRemainderDiscarded,
    /// A code this decoder does not know. Kept rather than rejected, so a new
    /// outcome cannot stop recording; the book effect never depends on it.
    Unknown(u8),
}

impl Outcome {
    pub fn from_code(code: u8) -> Self {
        match code {
            0 => Self::None,
            1 => Self::Filled,
            2 => Self::Rested,
            3 => Self::CompletedNoRest,
            4 => Self::IocPartial,
            5 => Self::IocUnfilled,
            6 => Self::PostOnlyNotPlaced,
            7 => Self::Cancelled,
            8 => Self::ProtocolCancelled,
            9 => Self::CancelNoop,
            10 => Self::DustRemainderDiscarded,
            other => Self::Unknown(other),
        }
    }

    pub fn code(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Filled => 1,
            Self::Rested => 2,
            Self::CompletedNoRest => 3,
            Self::IocPartial => 4,
            Self::IocUnfilled => 5,
            Self::PostOnlyNotPlaced => 6,
            Self::Cancelled => 7,
            Self::ProtocolCancelled => 8,
            Self::CancelNoop => 9,
            Self::DustRemainderDiscarded => 10,
            Self::Unknown(code) => code,
        }
    }
}

/// What a book record does to the book.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BookRecordKind {
    /// An order rests with `size`; it is new, or replaced its slot.
    Live,
    /// `size` left the book without trading, and the slot is empty.
    Delete,
    /// No book change: only the operation outcome.
    Sentinel,
}

/// One 39-byte `BookUpdatesPacked` record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BookRecord {
    pub user_id: u64,
    pub slot_idx: u8,
    pub is_buy: bool,
    pub kind: BookRecordKind,
    pub outcome: Outcome,
    pub price: u32,
    pub size: u128,
    pub order_id: u64,
    pub operation_index: u8,
    pub min_size_after_block: u32,
    pub maker_fee_pps: u32,
}

/// One 64-byte `TradesPacked` record: a maker fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TradeRecord {
    /// Maker account; zero for a passive-band fill.
    pub user_id: u64,
    /// Maker slot; for a passive fill, 0 for the bid and 1 for the ask.
    pub slot_idx: u8,
    /// The maker was buying, so the taker sold.
    pub maker_is_buy: bool,
    /// Filled from a passive band rather than a resting order.
    pub passive: bool,
    /// The last fill of one match. Fees are rounded once per match.
    pub match_end: bool,
    pub outcome: Outcome,
    pub price: u32,
    pub fill_size: u128,
    /// Maker order id; the band's `lowPrice` for a passive fill.
    pub order_id: u64,
    pub operation_index: u8,
    /// Maker size left after the fill; zero when the order left the book.
    pub updated_size: u128,
    pub maker_fee_pps: u32,
    pub replacement_slot: u8,
    /// Market-local fill id, monotonic and unique within the market.
    pub trade_id: u64,
}

/// The non-record fields of a `BookUpdatesPacked` log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookUpdates {
    pub client_order_id: [u8; 32],
    pub records: Vec<BookRecord>,
}

/// The non-record fields of a `TradesPacked` log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trades {
    pub client_order_id: [u8; 32],
    pub effective_taker_fee_pps: u32,
    pub builder: [u8; 20],
    pub builder_fee_pps: u32,
    pub records: Vec<TradeRecord>,
}

/// A `PassiveBandUpdated` log: the band's inventory after the change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PassiveBand {
    pub low_price: u32,
    /// Normalized base size, the same unit as an order size.
    pub base_at_high: u128,
    /// Raw quote token atoms.
    pub quote_at_low: u128,
    pub total_shares: u128,
}

fn bits(word: &[u8; 32], high: u32, low: u32) -> u128 {
    // Every field spans at most 96 bits, so the 128 bits ending at `low`
    // hold it whole.
    let width = high - low + 1;
    debug_assert!(width <= 96);
    let mut value = [0u8; 32];
    value.copy_from_slice(word);
    let shifted = shift_right(&value, low);
    let low_128 = u128::from_be_bytes(shifted[16..].try_into().expect("16 bytes"));
    low_128 & ((1u128 << width) - 1)
}

fn shift_right(word: &[u8; 32], shift: u32) -> [u8; 32] {
    let bytes = (shift / 8) as usize;
    let rem = shift % 8;
    let mut out = [0u8; 32];
    for index in (bytes..32).rev() {
        let source = index - bytes;
        let mut byte = word[source] >> rem;
        if rem > 0 && source > 0 {
            byte |= word[source - 1] << (8 - rem);
        }
        out[index] = byte;
    }
    out
}

fn word_at(bytes: &[u8], offset: usize) -> Result<[u8; 32], String> {
    let end = offset
        .checked_add(32)
        .ok_or_else(|| format!("ABI word offset {offset} overflows"))?;
    bytes
        .get(offset..end)
        .map(|slice| slice.try_into().expect("32 bytes"))
        .ok_or_else(|| format!("ABI data too short for a word at {offset}"))
}

fn usize_word(bytes: &[u8], offset: usize) -> Result<usize, String> {
    let word = word_at(bytes, offset)?;
    if word[..24].iter().any(|byte| *byte != 0) {
        return Err(format!("ABI offset or length at {offset} is out of range"));
    }
    Ok(u64::from_be_bytes(word[24..].try_into().expect("8 bytes")) as usize)
}

/// The ABI `bytes` argument whose head is word `index` of `data`.
fn dynamic_bytes(data: &[u8], index: usize) -> Result<&[u8], String> {
    let head = index
        .checked_mul(32)
        .ok_or_else(|| format!("ABI head index {index} overflows"))?;
    let offset = usize_word(data, head)?;
    let length = usize_word(data, offset)?;
    let start = offset
        .checked_add(32)
        .ok_or_else(|| format!("ABI bytes offset {offset} overflows"))?;
    let end = start
        .checked_add(length)
        .ok_or_else(|| format!("ABI bytes length {length} at {offset} overflows"))?;
    data.get(start..end)
        .ok_or_else(|| format!("ABI bytes at {offset} overrun the data"))
}

fn u32_word(word: &[u8; 32]) -> u32 {
    bits(word, 31, 0) as u32
}

/// Decode a `BookUpdatesPacked` log's data.
pub fn decode_book_updates(data: &[u8]) -> Result<BookUpdates, String> {
    let client_order_id = word_at(data, 0)?;
    let payload = dynamic_bytes(data, 1)?;
    if payload.len() % BOOK_RECORD_BYTES != 0 {
        return Err(format!(
            "BookUpdatesPacked payload is {} bytes, not a multiple of {BOOK_RECORD_BYTES}",
            payload.len()
        ));
    }
    let records = payload
        .chunks(BOOK_RECORD_BYTES)
        .map(decode_book_record)
        .collect();
    Ok(BookUpdates {
        client_order_id,
        records,
    })
}

fn decode_book_record(record: &[u8]) -> BookRecord {
    let header: [u8; 32] = record[..32].try_into().expect("32-byte header");
    let flags = bits(&header, 207, 200) as u8;
    let user_id = bits(&header, 255, 216) as u64;
    let live = flags & 0x80 != 0;
    let kind = match (live, user_id) {
        (true, _) => BookRecordKind::Live,
        (false, 0) => BookRecordKind::Sentinel,
        (false, _) => BookRecordKind::Delete,
    };
    BookRecord {
        user_id,
        slot_idx: bits(&header, 215, 208) as u8,
        is_buy: flags & 1 == 1,
        kind,
        outcome: Outcome::from_code((flags >> 1) & 0x1f),
        price: bits(&header, 199, 168) as u32,
        size: bits(&header, 167, 72),
        order_id: bits(&header, 71, 8) as u64,
        operation_index: bits(&header, 7, 0) as u8,
        min_size_after_block: u32::from_be_bytes(record[32..36].try_into().expect("4 bytes")),
        maker_fee_pps: u32::from_be_bytes([0, record[36], record[37], record[38]]),
    }
}

/// Decode a `TradesPacked` log's data.
pub fn decode_trades(data: &[u8]) -> Result<Trades, String> {
    let client_order_id = word_at(data, 0)?;
    let effective_taker_fee_pps = u32_word(&word_at(data, 32)?);
    let builder_word = word_at(data, 64)?;
    let builder_fee_pps = u32_word(&word_at(data, 96)?);
    let payload = dynamic_bytes(data, 4)?;
    if payload.len() % TRADE_RECORD_BYTES != 0 {
        return Err(format!(
            "TradesPacked payload is {} bytes, not a multiple of {TRADE_RECORD_BYTES}",
            payload.len()
        ));
    }
    let records = payload
        .chunks(TRADE_RECORD_BYTES)
        .map(decode_trade_record)
        .collect();
    Ok(Trades {
        client_order_id,
        effective_taker_fee_pps,
        builder: builder_word[12..].try_into().expect("20 bytes"),
        builder_fee_pps,
        records,
    })
}

fn decode_trade_record(record: &[u8]) -> TradeRecord {
    let first: [u8; 32] = record[..32].try_into().expect("32 bytes");
    let second: [u8; 32] = record[32..].try_into().expect("32 bytes");
    let flags = bits(&first, 207, 200) as u8;
    TradeRecord {
        user_id: bits(&first, 255, 216) as u64,
        slot_idx: bits(&first, 215, 208) as u8,
        maker_is_buy: flags & 1 == 1,
        passive: flags & 2 != 0,
        match_end: flags & 4 != 0,
        outcome: Outcome::from_code((flags >> 3) & 0x1f),
        price: bits(&first, 199, 168) as u32,
        fill_size: bits(&first, 167, 72),
        order_id: bits(&first, 71, 8) as u64,
        operation_index: bits(&first, 7, 0) as u8,
        updated_size: bits(&second, 255, 160),
        maker_fee_pps: bits(&second, 159, 136) as u32,
        replacement_slot: bits(&second, 135, 128) as u8,
        trade_id: bits(&second, 63, 0) as u64,
    }
}

/// Decode a `PassiveBandUpdated` log; `low_price_topic` is its first indexed
/// topic.
pub fn decode_passive_band(low_price_topic: &[u8; 32], data: &[u8]) -> Result<PassiveBand, String> {
    let word = |index: usize| -> Result<u128, String> {
        let word = word_at(data, index * 32)?;
        if word[..16].iter().any(|byte| *byte != 0) {
            return Err("PassiveBandUpdated amount exceeds uint128".to_owned());
        }
        Ok(u128::from_be_bytes(
            word[16..].try_into().expect("16 bytes"),
        ))
    };
    Ok(PassiveBand {
        low_price: u32_word(low_price_topic),
        base_at_high: word(0)?,
        quote_at_low: word(1)?,
        total_shares: word(2)?,
    })
}

#[cfg(test)]
#[path = "packed_tests.rs"]
mod tests;
