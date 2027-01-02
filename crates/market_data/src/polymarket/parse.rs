//! Wire-format parsing for Polymarket CLOB public WebSocket `market` channel
//! frames (`book`, `price_change`, `last_trade_price`, `tick_size_change`, and
//! `PONG` keepalive replies).

mod fast;

use crate::level_events::{Level, LevelChange, LevelPayload, TradeExtra};
use crate::recorder_common::{
    optional_string_value, parse_buy_sell_side, parse_non_negative_decimal_f64,
    parse_positive_decimal_f64, timestamp_ms_to_ns,
};
use anyhow::{Context, Result, anyhow, bail};
use apache_avro::types::Value;
use fast::FastParser;
#[cfg(test)]
pub(super) use fast::FastParser as TestFastParser;
use monte_core::Side;
use serde::Deserialize;
use serde::de::{Deserializer as _, SeqAccess, Visitor};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;

/// Switch from linear scan to an index map once a single `price_change` frame
/// touches this many distinct assets.
const LINEAR_ASSET_GROUP_LIMIT: usize = 16;

/// Extra Polymarket-specific trade fields persisted after `tradeId`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PolymarketTradeExtra {
    pub(crate) fee_rate_bps: Option<String>,
}

impl TradeExtra for PolymarketTradeExtra {
    fn avro_fields(self) -> Vec<(String, Value)> {
        vec![(
            "feeRateBps".to_string(),
            optional_string_value(self.fee_rate_bps),
        )]
    }
}

/// Expected best bid or ask reported by a Polymarket `price_change` entry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ReportedBbo {
    /// Field was omitted by the venue.
    Absent,
    /// Field was empty (`""`) or `"0"`, indicating no liquidity on that side.
    Empty,
    /// Positive best price on that side.
    Price(f64),
}

pub(crate) type PolymarketPayload = LevelPayload<PolymarketTradeExtra>;

#[derive(Debug)]
pub(crate) enum ParsedEvent {
    BookSnapshot(BookSnapshotMsg),
    PriceChanges(Vec<AssetPriceChanges>),
    Trade(ParsedTrade),
    TickSizeChange {
        asset_id: String,
        old_tick_size: Option<String>,
        new_tick_size: Option<String>,
    },
    /// Benign event with no book/trade update (for example `best_bid_ask`,
    /// `new_market`, or `market_resolved`).
    Ignored,
}

/// NEX market-feed sequence cursor `(epoch, seq)` carried on `book` snapshots
/// and `price_changes[]` entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FeedSequence {
    pub(crate) epoch: String,
    pub(crate) seq: u64,
}

#[derive(Debug)]
pub(crate) struct BookSnapshotMsg {
    pub(crate) asset_id: String,
    pub(crate) timestamp_ns: i64,
    pub(crate) hash: Option<String>,
    pub(crate) sequence: Option<FeedSequence>,
    pub(crate) tick_size: Option<String>,
    pub(crate) bids: Vec<Level>,
    pub(crate) asks: Vec<Level>,
}

/// Keep each level with its metadata until sequence validation accepts it.
#[derive(Debug)]
pub(crate) struct PriceChange {
    pub(crate) level: LevelChange,
    pub(crate) sequence: Option<FeedSequence>,
    pub(crate) hash: Option<String>,
    pub(crate) reported_best_bid: ReportedBbo,
    pub(crate) reported_best_ask: ReportedBbo,
}

#[derive(Debug)]
pub(crate) struct AssetPriceChanges {
    pub(crate) asset_id: String,
    pub(crate) timestamp_ns: i64,
    pub(crate) changes: Vec<PriceChange>,
}

#[derive(Debug)]
pub(crate) struct ParsedTrade {
    pub(crate) asset_id: String,
    pub(crate) timestamp_ns: i64,
    pub(crate) side: Side,
    pub(crate) price: f64,
    pub(crate) size: f64,
    pub(crate) trade_id: String,
    pub(crate) fee_rate_bps: Option<String>,
}

fn deserialize_opt_u64<'de, D>(deserializer: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct OptU64Visitor;

    impl<'de> serde::de::Visitor<'de> for OptU64Visitor {
        type Value = Option<u64>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("null, unsigned integer, or stringified unsigned integer")
        }

        fn visit_none<E>(self) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2>(self, deserializer: D2) -> std::result::Result<Self::Value, D2::Error>
        where
            D2: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(self)
        }

        fn visit_u64<E>(self, v: u64) -> std::result::Result<Self::Value, E> {
            Ok(Some(v))
        }

        fn visit_str<E>(self, s: &str) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                trimmed.parse::<u64>().map(Some).map_err(E::custom)
            }
        }
    }

    deserializer.deserialize_option(OptU64Visitor)
}

fn parse_feed_sequence(epoch: Option<&str>, seq: Option<u64>) -> Option<FeedSequence> {
    let epoch = epoch.map(str::trim).filter(|e| !e.is_empty())?;
    let seq = seq?;
    Some(FeedSequence {
        epoch: epoch.to_owned(),
        seq,
    })
}

fn parse_timestamp_ms_str(raw: &str, field: &str) -> Result<i64> {
    let trimmed = raw.trim();
    let ms: i64 = trimmed
        .parse()
        .with_context(|| format!("invalid Polymarket {field} timestamp {raw:?}"))?;
    if ms <= 0 {
        bail!("non-positive Polymarket {field} timestamp {ms}");
    }
    timestamp_ms_to_ns("Polymarket", ms)
}

/// Parse an optional `best_bid` or `best_ask` string from `price_change`.
fn parse_reported_bbo(raw: Option<&str>, field: &str) -> Result<ReportedBbo> {
    let Some(raw) = raw else {
        return Ok(ReportedBbo::Absent);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(ReportedBbo::Empty);
    }
    let price = parse_non_negative_decimal_f64("Polymarket", trimmed, field)?;
    if price == 0.0 {
        Ok(ReportedBbo::Empty)
    } else {
        Ok(ReportedBbo::Price(price))
    }
}

/// Accumulator that groups `price_change` entries by `asset_id` while
/// preserving first-seen asset order without `BTreeMap` or duplicate
/// `asset_id` allocations.
pub(super) struct PriceChangeGrouper {
    timestamp_ns: i64,
    groups: Vec<AssetPriceChanges>,
    group_index: Option<HashMap<String, usize>>,
}

impl PriceChangeGrouper {
    pub(super) fn new(timestamp_ns: i64) -> Self {
        Self {
            timestamp_ns,
            groups: Vec::new(),
            group_index: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push(
        &mut self,
        asset_id: &str,
        side: Side,
        price: f64,
        size: f64,
        hash: Option<&str>,
        epoch: Option<&str>,
        seq: Option<u64>,
        best_bid: ReportedBbo,
        best_ask: ReportedBbo,
    ) {
        let hash = hash.filter(|h| !h.is_empty()).map(str::to_owned);
        let sequence = match (epoch.map(str::trim).filter(|e| !e.is_empty()), seq) {
            (Some(epoch_str), Some(seq_val)) => Some(FeedSequence {
                epoch: epoch_str.to_owned(),
                seq: seq_val,
            }),
            _ => None,
        };

        let idx = if let Some(ref mut map) = self.group_index {
            if let Some(&pos) = map.get(asset_id) {
                pos
            } else {
                let pos = self.groups.len();
                let owned = asset_id.to_owned();
                map.insert(owned.clone(), pos);
                self.groups.push(AssetPriceChanges {
                    asset_id: owned,
                    timestamp_ns: self.timestamp_ns,
                    changes: Vec::with_capacity(2),
                });
                pos
            }
        } else if let Some(pos) = self.groups.iter().position(|g| g.asset_id == asset_id) {
            pos
        } else {
            let pos = self.groups.len();
            self.groups.push(AssetPriceChanges {
                asset_id: asset_id.to_owned(),
                timestamp_ns: self.timestamp_ns,
                changes: Vec::with_capacity(2),
            });
            if self.groups.len() == LINEAR_ASSET_GROUP_LIMIT {
                let mut map = HashMap::with_capacity(LINEAR_ASSET_GROUP_LIMIT * 2);
                for (i, g) in self.groups.iter().enumerate() {
                    map.insert(g.asset_id.clone(), i);
                }
                self.group_index = Some(map);
            }
            pos
        };

        self.groups[idx].changes.push(PriceChange {
            level: LevelChange { side, price, size },
            sequence,
            hash,
            reported_best_bid: best_bid,
            reported_best_ask: best_ask,
        });
    }

    pub(super) fn set_timestamp_ns(&mut self, timestamp_ns: i64) {
        self.timestamp_ns = timestamp_ns;
        for group in &mut self.groups {
            group.timestamp_ns = timestamp_ns;
        }
    }

    pub(super) fn finish(self) -> Vec<AssetPriceChanges> {
        self.groups
    }
}

#[derive(Deserialize)]
struct WsEventHeader<'a> {
    #[serde(default, borrow)]
    event_type: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct WsBookLevel<'a> {
    #[serde(borrow)]
    price: Cow<'a, str>,
    #[serde(borrow)]
    size: Cow<'a, str>,
}

#[derive(Deserialize)]
struct WsBookMsg<'a> {
    #[serde(borrow)]
    asset_id: Cow<'a, str>,
    #[serde(borrow)]
    timestamp: Cow<'a, str>,
    #[serde(default, borrow)]
    hash: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    epoch: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "deserialize_opt_u64")]
    seq: Option<u64>,
    #[serde(default, borrow)]
    tick_size: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    bids: Vec<WsBookLevel<'a>>,
    #[serde(default, borrow)]
    asks: Vec<WsBookLevel<'a>>,
}

#[derive(Deserialize)]
struct WsPriceChangeEntry<'a> {
    #[serde(borrow)]
    asset_id: Cow<'a, str>,
    #[serde(borrow)]
    price: Cow<'a, str>,
    #[serde(borrow)]
    size: Cow<'a, str>,
    #[serde(borrow)]
    side: Cow<'a, str>,
    #[serde(default, borrow)]
    hash: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    epoch: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "deserialize_opt_u64")]
    seq: Option<u64>,
    #[serde(default, borrow)]
    best_bid: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    best_ask: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct WsPriceChangeMsg<'a> {
    #[serde(borrow)]
    timestamp: Cow<'a, str>,
    #[serde(default, borrow)]
    price_changes: Vec<WsPriceChangeEntry<'a>>,
}

#[derive(Deserialize)]
struct WsLastTradePriceMsg<'a> {
    #[serde(borrow)]
    asset_id: Cow<'a, str>,
    #[serde(borrow)]
    price: Cow<'a, str>,
    #[serde(borrow)]
    size: Cow<'a, str>,
    #[serde(borrow)]
    side: Cow<'a, str>,
    #[serde(borrow)]
    timestamp: Cow<'a, str>,
    #[serde(default, borrow)]
    fee_rate_bps: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    transaction_hash: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct WsTickSizeChangeMsg<'a> {
    #[serde(default, borrow)]
    asset_id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    old_tick_size: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    new_tick_size: Option<Cow<'a, str>>,
}

fn parse_levels(raw: &[WsBookLevel<'_>], field: &str) -> Result<Vec<Level>> {
    let mut levels = Vec::with_capacity(raw.len());
    for entry in raw {
        let price = parse_positive_decimal_f64("Polymarket", &entry.price, field)?;
        let size = parse_non_negative_decimal_f64("Polymarket", &entry.size, field)?;
        if size > 0.0 {
            levels.push(Level { price, size });
        }
    }
    Ok(levels)
}

/// Fallback single-event parser via `serde_json` for inputs with escaped strings,
/// non-leading `event_type`, or malformed JSON diagnostics.
fn parse_event_object_serde(raw: &str) -> Result<ParsedEvent> {
    let header: WsEventHeader<'_> =
        serde_json::from_str(raw).context("failed to parse Polymarket websocket event header")?;
    match header.event_type.as_deref() {
        Some("book") => {
            let msg: WsBookMsg<'_> =
                serde_json::from_str(raw).context("failed to parse Polymarket book message")?;
            let timestamp_ns = parse_timestamp_ms_str(&msg.timestamp, "book")?;
            let bids = parse_levels(&msg.bids, "book bid")?;
            let asks = parse_levels(&msg.asks, "book ask")?;
            Ok(ParsedEvent::BookSnapshot(BookSnapshotMsg {
                asset_id: msg.asset_id.into_owned(),
                timestamp_ns,
                hash: msg.hash.filter(|h| !h.is_empty()).map(Cow::into_owned),
                sequence: parse_feed_sequence(msg.epoch.as_deref(), msg.seq),
                tick_size: msg
                    .tick_size
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned),
                bids,
                asks,
            }))
        }
        Some("price_change") => {
            let msg: WsPriceChangeMsg<'_> = serde_json::from_str(raw)
                .context("failed to parse Polymarket price_change message")?;
            let timestamp_ns = parse_timestamp_ms_str(&msg.timestamp, "price_change")?;
            let mut grouper = PriceChangeGrouper::new(timestamp_ns);
            for entry in msg.price_changes {
                let side = parse_buy_sell_side("Polymarket", &entry.side)?;
                let price =
                    parse_positive_decimal_f64("Polymarket", &entry.price, "price_change price")?;
                let size =
                    parse_non_negative_decimal_f64("Polymarket", &entry.size, "price_change size")?;
                let best_bid =
                    parse_reported_bbo(entry.best_bid.as_deref(), "price_change best_bid")?;
                let best_ask =
                    parse_reported_bbo(entry.best_ask.as_deref(), "price_change best_ask")?;
                grouper.push(
                    &entry.asset_id,
                    side,
                    price,
                    size,
                    entry.hash.as_deref(),
                    entry.epoch.as_deref(),
                    entry.seq,
                    best_bid,
                    best_ask,
                );
            }
            Ok(ParsedEvent::PriceChanges(grouper.finish()))
        }
        Some("last_trade_price") => {
            let msg: WsLastTradePriceMsg<'_> = serde_json::from_str(raw)
                .context("failed to parse Polymarket last_trade_price message")?;
            let timestamp_ns = parse_timestamp_ms_str(&msg.timestamp, "last_trade_price")?;
            let side = parse_buy_sell_side("Polymarket", &msg.side)?;
            let price = parse_positive_decimal_f64("Polymarket", &msg.price, "trade price")?;
            let size = parse_positive_decimal_f64("Polymarket", &msg.size, "trade size")?;
            Ok(ParsedEvent::Trade(ParsedTrade {
                asset_id: msg.asset_id.into_owned(),
                timestamp_ns,
                side,
                price,
                size,
                trade_id: msg
                    .transaction_hash
                    .map(Cow::into_owned)
                    .unwrap_or_default(),
                fee_rate_bps: msg
                    .fee_rate_bps
                    .filter(|fee| !fee.is_empty())
                    .map(Cow::into_owned),
            }))
        }
        Some("tick_size_change") => {
            // Parse loosely so schema drift on this rare event never drops the socket.
            let msg: WsTickSizeChangeMsg<'_> =
                serde_json::from_str(raw).unwrap_or(WsTickSizeChangeMsg {
                    asset_id: None,
                    old_tick_size: None,
                    new_tick_size: None,
                });
            Ok(ParsedEvent::TickSizeChange {
                asset_id: msg.asset_id.map(Cow::into_owned).unwrap_or_default(),
                old_tick_size: msg.old_tick_size.map(Cow::into_owned),
                new_tick_size: msg.new_tick_size.map(Cow::into_owned),
            })
        }
        // Ignore non-book/trade lifecycle or optional feature events (such as
        // `best_bid_ask`, `new_market`, `market_resolved`) and unknown future
        // event types rather than crashing on additive venue updates.
        _ => Ok(ParsedEvent::Ignored),
    }
}

/// Streams a fallback JSON array directly through `serde_json::Deserializer`
/// without allocating an intermediate `Vec<&RawValue>`.
fn parse_array_serde(trimmed: &str) -> Result<Vec<ParsedEvent>> {
    struct ArrayVisitor<'e> {
        inner_err: &'e mut Option<anyhow::Error>,
    }

    impl<'de, 'e> Visitor<'de> for ArrayVisitor<'e> {
        type Value = Vec<ParsedEvent>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a JSON array of Polymarket websocket event objects")
        }

        fn visit_seq<A>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            let mut events = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(64));
            while let Some(raw) = seq.next_element::<&'de serde_json::value::RawValue>()? {
                match parse_event_object_serde(raw.get()) {
                    Ok(parsed) => events.push(parsed),
                    Err(err) => {
                        *self.inner_err = Some(err);
                        return Err(serde::de::Error::custom("event parse error"));
                    }
                }
            }
            Ok(events)
        }
    }

    let mut de = serde_json::Deserializer::from_str(trimmed);
    let mut inner_err = None;
    let res = de.deserialize_seq(ArrayVisitor {
        inner_err: &mut inner_err,
    });
    if let Some(err) = inner_err {
        return Err(err);
    }
    let events = res.context("failed to parse Polymarket websocket event array")?;
    de.end()
        .context("failed to parse Polymarket websocket event array")?;
    Ok(events)
}

fn parse_event_object(raw: &str) -> Result<ParsedEvent> {
    let mut parser = FastParser::new(raw);
    if let Some(event) = parser.parse_event()
        && parser.is_finished()
    {
        return Ok(event);
    }
    parse_event_object_serde(raw)
}

#[cfg(test)]
pub(crate) fn parse_event_object_serde_for_test(raw: &str) -> Result<ParsedEvent> {
    parse_event_object_serde(raw)
}

fn parse_array_message(trimmed: &str) -> Result<Vec<ParsedEvent>> {
    let mut parser = FastParser::new(trimmed);
    if let Some(events) = parser.parse_array()
        && parser.is_finished()
    {
        return Ok(events);
    }
    parse_array_serde(trimmed)
}

/// Stream events from one Polymarket CLOB WebSocket text frame into `on_event`.
///
/// Single JSON objects are validated and dispatched directly without allocating
/// an outer `Vec<ParsedEvent>`. Array batches are fully validated before
/// dispatching so malformed trailing elements never partially apply side effects.
pub(crate) fn dispatch_message(
    text: &str,
    mut on_event: impl FnMut(ParsedEvent) -> Result<()>,
) -> Result<()> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed == "PONG" || trimmed == "PING" {
        return Ok(());
    }
    if trimmed.starts_with('[') {
        for event in parse_array_message(trimmed)? {
            on_event(event)?;
        }
        Ok(())
    } else if trimmed.starts_with('{') {
        let event = parse_event_object(trimmed)?;
        on_event(event)
    } else {
        let preview: String = trimmed.chars().take(200).collect();
        Err(anyhow!("Polymarket websocket server message: {preview}"))
    }
}

/// Parse one Polymarket CLOB WebSocket text frame into a `Vec<ParsedEvent>`.
#[cfg(test)]
pub(crate) fn parse_message(text: &str) -> Result<Vec<ParsedEvent>> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed == "PONG" || trimmed == "PING" {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('[') {
        parse_array_message(trimmed)
    } else if trimmed.starts_with('{') {
        Ok(vec![parse_event_object(trimmed)?])
    } else {
        let preview: String = trimmed.chars().take(200).collect();
        Err(anyhow!("Polymarket websocket server message: {preview}"))
    }
}
