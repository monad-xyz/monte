//! `AggressorTradeImpulse` signal.
//!
//! Subscribes directly to raw [`MarketDataUpdate`] events via
//! [`Signal::on_market_data_update`] so it can combine multiple fills from a
//! single aggressor trade using venue-specific identifiers (`taker_order_id`
//! on Coinbase/Lighter, `(tx_hash, taker_user)` on Hyperliquid, on-chain
//! transaction/taker metadata on `TradeOrder` venues, or
//! `(venue_timestamp_ns, side)` on timestamp-keyed venues) while keeping
//! `TradeUpdate` minimal.
//!
//! Operates in causal **running mode**: on each fill sharing the current
//! aggressor key, accumulates running totals; on a fill with a new key, resets
//! the accumulator to the new fill and emits immediately.
//!
//! In `on_after_packet`, resets only its **published** value/validity (matching
//! `TradePacketAccumulatorImpulse` so downstream `EMA`, `Accumulator`, and
//! `EOPSignalSampler` never see stale trade impulses on book-only packets)
//! while preserving the internal open-aggressor accumulator across packets so
//! multi-packet sweeps continue to combine cleanly.

use monte_config::SignalConfig;
use monte_core::{InstrumentId, Side, SignalId};
use monte_feed::{
    BlockchainAttrs, MarketDataUpdate, MarketDataUpdatePayload, PublicTradeUpdate,
    TradeOrderUpdate, TradeUpdate,
};

use crate::{
    BuildError, MutableSignalState, Signal, SignalContext, SignalUpdate, SignalValue, required_id,
    required_string_param,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AggressorTradeAttr {
    Count,
    Quantity,
    SignedQuantity,
    AveragePrice,
    Notional,
    BuyNotional,
    SellNotional,
    MinPrice,
    MaxPrice,
    Side,
    AggressorKey,
}

impl AggressorTradeAttr {
    /// Whether the published value is valid at `0.0` outside a trade packet.
    fn valid_without_trades(self) -> bool {
        matches!(
            self,
            Self::Count
                | Self::Quantity
                | Self::SignedQuantity
                | Self::Notional
                | Self::BuyNotional
                | Self::SellNotional
        )
    }
}

#[derive(Clone, Debug)]
struct AggressorTradeImpulseSignal {
    id: SignalId,
    subscriptions: Vec<InstrumentId>,
    attr: AggressorTradeAttr,
    current_key: Option<u64>,
    current_side: Option<Side>,
    fill_count: u64,
    total_quantity: f64,
    signed_quantity: f64,
    total_notional: f64,
    buy_notional: f64,
    sell_notional: f64,
    min_price: f64,
    max_price: f64,
    value: SignalValue,
    is_valid: bool,
    published_in_packet: bool,
    dependencies: Vec<SignalId>,
}

impl Signal for AggressorTradeImpulseSignal {
    fn id(&self) -> &SignalId {
        &self.id
    }

    fn dependencies(&self) -> &[SignalId] {
        &self.dependencies
    }

    fn market_data_update_subscriptions(&self) -> &[InstrumentId] {
        &self.subscriptions
    }

    fn market_data_update_filter(&self) -> crate::MarketDataUpdateFilter {
        crate::MarketDataUpdateFilter::TRADES
    }

    fn after_packet_subscribed(&self) -> bool {
        true
    }

    fn after_packet_only_when_updated(&self) -> bool {
        true
    }

    fn on_market_data_update(
        &mut self,
        _ctx: &SignalContext,
        event: &MarketDataUpdate,
    ) -> SignalUpdate {
        let Some((key, trade)) = extract_aggressor_trade(event) else {
            return SignalUpdate::none();
        };

        let notional = trade.price * trade.size;
        if !trade.price.is_finite() || !trade.size.is_finite() || !notional.is_finite() {
            return SignalUpdate::none();
        }

        let same_aggressor =
            self.current_key == Some(key) && self.current_side == Some(trade.side);
        if same_aggressor {
            self.fill_count += 1;
            self.total_quantity += trade.size;
            self.signed_quantity += side_sign(trade.side) * trade.size;
            self.total_notional += notional;
            match trade.side {
                Side::Buy => self.buy_notional += notional,
                Side::Sell => self.sell_notional += notional,
            }
            self.min_price = self.min_price.min(trade.price);
            self.max_price = self.max_price.max(trade.price);
        } else {
            self.current_key = Some(key);
            self.current_side = Some(trade.side);
            self.fill_count = 1;
            self.total_quantity = trade.size;
            self.signed_quantity = side_sign(trade.side) * trade.size;
            self.total_notional = notional;
            self.buy_notional = if trade.side == Side::Buy {
                notional
            } else {
                0.0
            };
            self.sell_notional = if trade.side == Side::Sell {
                notional
            } else {
                0.0
            };
            self.min_price = trade.price;
            self.max_price = trade.price;
        }

        let was_valid = self.is_valid;
        self.is_valid = true;
        self.published_in_packet = true;
        match self.attr {
            AggressorTradeAttr::Count => self.value = SignalValue::Number(self.fill_count as f64),
            AggressorTradeAttr::Quantity => self.value = SignalValue::Number(self.total_quantity),
            AggressorTradeAttr::SignedQuantity => {
                self.value = SignalValue::Number(self.signed_quantity)
            }
            AggressorTradeAttr::AveragePrice => {
                let avg = if self.total_quantity == 0.0 {
                    trade.price
                } else {
                    self.total_notional / self.total_quantity
                };
                self.value = SignalValue::Number(avg);
            }
            AggressorTradeAttr::Notional => self.value = SignalValue::Number(self.total_notional),
            AggressorTradeAttr::BuyNotional => self.value = SignalValue::Number(self.buy_notional),
            AggressorTradeAttr::SellNotional => {
                self.value = SignalValue::Number(self.sell_notional)
            }
            AggressorTradeAttr::MinPrice => self.value = SignalValue::Number(self.min_price),
            AggressorTradeAttr::MaxPrice => self.value = SignalValue::Number(self.max_price),
            AggressorTradeAttr::Side => self.value = SignalValue::Number(side_sign(trade.side)),
            AggressorTradeAttr::AggressorKey => {
                let hex = format_u64_hex(key);
                let hex_str = std::str::from_utf8(&hex).expect("ascii hex");
                match &mut self.value {
                    SignalValue::Text(buf) => {
                        buf.clear();
                        buf.push_str(hex_str);
                    }
                    other => {
                        let mut buf = String::with_capacity(16);
                        buf.push_str(hex_str);
                        *other = SignalValue::Text(buf);
                    }
                }
            }
        }

        SignalUpdate {
            value_dirty: true,
            validity_changed: !was_valid,
        }
    }

    fn on_after_packet(&mut self, _ctx: &SignalContext) -> SignalUpdate {
        if !self.published_in_packet {
            return SignalUpdate::none();
        }
        self.published_in_packet = false;
        // Reset only the published output so non-trade packets never see a
        // stale impulse, while preserving the internal running aggressor state
        // across packets for multi-packet sweeps.
        if self.attr.valid_without_trades() {
            self.set_number_and_validity(Some(0.0))
        } else if self.attr == AggressorTradeAttr::AggressorKey {
            let validity_changed = self.is_valid;
            self.is_valid = false;
            if let SignalValue::Text(buf) = &mut self.value {
                buf.clear();
            } else {
                self.value = SignalValue::Text(String::new());
            }
            SignalUpdate {
                value_dirty: false,
                validity_changed,
            }
        } else {
            self.set_number_and_validity(None)
        }
    }

    fn value(&self) -> SignalValue {
        self.value.clone()
    }

    fn is_valid(&self) -> bool {
        self.is_valid
    }
}

#[inline]
fn format_u64_hex(mut v: u64) -> [u8; 16] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 16];
    for slot in out.iter_mut().rev() {
        *slot = HEX[(v & 0xf) as usize];
        v >>= 4;
    }
    out
}

impl MutableSignalState for AggressorTradeImpulseSignal {
    fn value_mut(&mut self) -> &mut SignalValue {
        &mut self.value
    }

    fn valid_mut(&mut self) -> &mut bool {
        &mut self.is_valid
    }
}

pub(crate) fn build_aggressor_trade_impulse_signal(
    config: &SignalConfig,
) -> Result<Box<dyn Signal>, BuildError> {
    let attr = match required_string_param(config, "attr")?.as_str() {
        "count" => AggressorTradeAttr::Count,
        "quantity" => AggressorTradeAttr::Quantity,
        "signed_quantity" => AggressorTradeAttr::SignedQuantity,
        "average_price" => AggressorTradeAttr::AveragePrice,
        "notional" => AggressorTradeAttr::Notional,
        "buy_notional" => AggressorTradeAttr::BuyNotional,
        "sell_notional" => AggressorTradeAttr::SellNotional,
        "min_price" => AggressorTradeAttr::MinPrice,
        "max_price" => AggressorTradeAttr::MaxPrice,
        "side" => AggressorTradeAttr::Side,
        "aggressor_key" => AggressorTradeAttr::AggressorKey,
        other => {
            return Err(BuildError::InvalidField {
                signal: config.id.clone(),
                field: "attr".to_owned(),
                message: format!(
                    "expected one of count, quantity, signed_quantity, average_price, notional, buy_notional, sell_notional, min_price, max_price, side, or aggressor_key; got {other}"
                ),
            });
        }
    };
    let instrument = InstrumentId::from(required_string_param(config, "instrument")?);
    let initial_value = match attr {
        AggressorTradeAttr::AggressorKey => SignalValue::Text(String::new()),
        _ => SignalValue::Number(0.0),
    };
    Ok(Box::new(AggressorTradeImpulseSignal {
        id: required_id(config)?,
        subscriptions: vec![instrument],
        attr,
        current_key: None,
        current_side: None,
        fill_count: 0,
        total_quantity: 0.0,
        signed_quantity: 0.0,
        total_notional: 0.0,
        buy_notional: 0.0,
        sell_notional: 0.0,
        min_price: f64::INFINITY,
        max_price: f64::NEG_INFINITY,
        value: initial_value,
        is_valid: attr.valid_without_trades(),
        published_in_packet: false,
        dependencies: Vec::new(),
    }))
}

fn extract_aggressor_trade(event: &MarketDataUpdate) -> Option<(u64, TradeUpdate)> {
    let fallback_ts = event
        .header
        .venue_timestamp_ns
        .unwrap_or(event.header.timestamp_ns);
    match &event.payload {
        MarketDataUpdatePayload::PublicTrade(public_trade) => {
            let trade = *public_trade.trade_update();
            let key = match public_trade {
                PublicTradeUpdate::Coinbase(u) => {
                    if let Some(taker_order_id) = u.taker_order_id {
                        fnv1a_key(1, trade.side, &taker_order_id.to_le_bytes(), &[])
                    } else {
                        fnv1a_key(0, trade.side, &fallback_ts.to_le_bytes(), &[])
                    }
                }
                PublicTradeUpdate::Hyperliquid(u) => {
                    // System/liquidation fills on Hyperliquid can carry an all-zero
                    // hash; treat [0u8; 32] as absent so unrelated fills don't merge.
                    if let Some(tx_hash) = u.tx_hash.filter(|h| *h != [0u8; 32]) {
                        let taker = match trade.side {
                            Side::Buy => u.buyer.as_ref().map(|a| a.as_slice()).unwrap_or(&[]),
                            Side::Sell => u.seller.as_ref().map(|a| a.as_slice()).unwrap_or(&[]),
                        };
                        fnv1a_key(2, trade.side, &tx_hash, taker)
                    } else {
                        fnv1a_key(0, trade.side, &fallback_ts.to_le_bytes(), &[])
                    }
                }
                PublicTradeUpdate::Lighter(u) => {
                    let taker_order_id = match trade.side {
                        Side::Buy => u.bid_order_id,
                        Side::Sell => u.ask_order_id,
                    };
                    if let Some(oid) = taker_order_id {
                        fnv1a_key(3, trade.side, &oid.to_le_bytes(), &[])
                    } else if let Some(tx_hash) = u.tx_hash.filter(|h| *h != [0u8; 40]) {
                        fnv1a_key(4, trade.side, &tx_hash, &[])
                    } else {
                        fnv1a_key(0, trade.side, &fallback_ts.to_le_bytes(), &[])
                    }
                }
                PublicTradeUpdate::AftermathPerps(u) => onchain_key(
                    trade.side,
                    Some(&u.blockchain_attrs),
                    &u.taker_account_id.to_le_bytes(),
                    fallback_ts,
                ),
                PublicTradeUpdate::Binance(_)
                | PublicTradeUpdate::Bybit(_)
                | PublicTradeUpdate::Okx(_)
                | PublicTradeUpdate::TradeUpdate(_) => {
                    fnv1a_key(0, trade.side, &fallback_ts.to_le_bytes(), &[])
                }
            };
            Some((key, trade))
        }
        MarketDataUpdatePayload::TradeOrder(trade_order) => {
            let (trade, key) = match trade_order {
                TradeOrderUpdate::AftermathPerps(u) => (
                    u.trade_update,
                    onchain_key(
                        u.trade_update.side,
                        u.order_book_update.book_update.blockchain_attrs.as_ref(),
                        &u.taker_account_id.to_le_bytes(),
                        fallback_ts,
                    ),
                ),
                TradeOrderUpdate::Kuru(u) => (
                    u.trade_update,
                    onchain_key(
                        u.trade_update.side,
                        u.order_book_update.book_update.blockchain_attrs.as_ref(),
                        u.taker.as_bytes(),
                        fallback_ts,
                    ),
                ),
                TradeOrderUpdate::Kuru2(u) => (
                    u.trade_update,
                    onchain_key(
                        u.trade_update.side,
                        u.order_book_update.book_update.blockchain_attrs.as_ref(),
                        &u.taker_account_id.to_le_bytes(),
                        fallback_ts,
                    ),
                ),
                TradeOrderUpdate::Perpl(u) => (
                    u.trade_update,
                    onchain_key(
                        u.trade_update.side,
                        u.order_book_update.book_update.blockchain_attrs.as_ref(),
                        &[],
                        fallback_ts,
                    ),
                ),
                TradeOrderUpdate::Crystal(u) => (
                    u.trade_update,
                    onchain_key(
                        u.trade_update.side,
                        u.order_book_update.book_update.blockchain_attrs.as_ref(),
                        &[],
                        fallback_ts,
                    ),
                ),
            };
            Some((key, trade))
        }
        _ => None,
    }
}

fn onchain_key(
    side: Side,
    attrs: Option<&BlockchainAttrs>,
    taker: &[u8],
    fallback_ts: u64,
) -> u64 {
    if let Some(attrs) = attrs {
        if let Some(tx_hash) = attrs
            .transaction_hash
            .as_deref()
            .filter(|h| !h.is_empty())
        {
            return fnv1a_key(5, side, tx_hash.as_bytes(), taker);
        }
        if let Some(tx_idx) = attrs.transaction_index {
            let mut buf = [0u8; 16];
            buf[..8].copy_from_slice(&attrs.block_number.to_le_bytes());
            buf[8..].copy_from_slice(&tx_idx.to_le_bytes());
            return fnv1a_key(6, side, &buf, taker);
        }
    }
    fnv1a_key(0, side, &fallback_ts.to_le_bytes(), taker)
}

fn fnv1a_key(tag: u8, side: Side, primary: &[u8], secondary: &[u8]) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut hash = FNV_OFFSET;
    for byte in std::iter::once(tag)
        .chain(std::iter::once(match side {
            Side::Buy => 1u8,
            Side::Sell => 2u8,
        }))
        .chain(primary.iter().copied())
        .chain(secondary.iter().copied())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

fn side_sign(side: Side) -> f64 {
    match side {
        Side::Buy => 1.0,
        Side::Sell => -1.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SignalGraph, SignalRegistry};
    use monte_feed::{
        BinanceTradeUpdate, BookUpdate, CoinbaseTradeUpdate, HyperliquidTradeUpdate,
        Kuru2TradeOrderUpdate, LighterTradeUpdate, OrderBookUpdate,
    };
    use serde_json::{Map, json};

    fn cfg(id: &str, instrument: &str, attr: &str) -> SignalConfig {
        let mut params = Map::new();
        params.insert("instrument".to_owned(), json!(instrument));
        params.insert("attr".to_owned(), json!(attr));
        SignalConfig {
            id: Some(SignalId::from(id)),
            signal_type: Some("AggressorTradeImpulse".to_owned()),
            params,
        }
    }

    #[test]
    fn combines_coinbase_fills_across_packets_and_resets_published_value_after_packet() {
        let inst = "COINBASE.MONUSD";
        let configs = vec![
            cfg("qty", inst, "quantity"),
            cfg("notional", inst, "notional"),
            cfg("cnt", inst, "count"),
            cfg("key", inst, "aggressor_key"),
            cfg("avg", inst, "average_price"),
            cfg("min_px", inst, "min_price"),
            cfg("max_px", inst, "max_price"),
        ];
        let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins())
            .expect("graph");

        // Count/quantity/notional start valid at 0.0; key/avg/min/max start invalid.
        assert!(graph.is_valid(&SignalId::from("qty")));
        assert_eq!(graph.signal_value(&SignalId::from("qty")), Some(SignalValue::Number(0.0)));
        assert!(!graph.is_valid(&SignalId::from("key")));
        assert!(!graph.is_valid(&SignalId::from("min_px")));

        let taker_a = 0x1111_2222_3333_4444_5555_6666_7777_8888u128;
        let taker_b = 0x9999_aaaa_bbbb_cccc_dddd_eeee_ffff_0000u128;

        let u1 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Coinbase(CoinbaseTradeUpdate {
                trade_update: TradeUpdate::new(1_000, Side::Buy, 10.0, 2.0),
                taker_order_id: Some(taker_a),
                maker_order_id: Some(1),
            }),
        );
        graph.on_market_data_update(&u1);

        assert!(graph.is_valid(&SignalId::from("key")));
        assert_eq!(graph.signal_value(&SignalId::from("qty")), Some(SignalValue::Number(2.0)));
        assert_eq!(graph.signal_value(&SignalId::from("cnt")), Some(SignalValue::Number(1.0)));
        let key_a = graph.signal_value(&SignalId::from("key")).unwrap();
        assert!(matches!(key_a, SignalValue::Text(ref s) if s.len() == 16));

        // After-packet resets published value to 0.0 / invalid, but keeps internal running state.
        graph.on_after_packet();
        assert_eq!(graph.signal_value(&SignalId::from("qty")), Some(SignalValue::Number(0.0)));
        assert!(!graph.is_valid(&SignalId::from("key")));
        assert!(!graph.is_valid(&SignalId::from("min_px")));

        // Second fill of same taker_order_id in a subsequent packet accumulates onto running state.
        let u2 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Coinbase(CoinbaseTradeUpdate {
                trade_update: TradeUpdate::new(2_000, Side::Buy, 12.0, 3.0),
                taker_order_id: Some(taker_a),
                maker_order_id: Some(2),
            }),
        );
        graph.on_market_data_update(&u2);
        assert_eq!(graph.signal_value(&SignalId::from("qty")), Some(SignalValue::Number(5.0)));
        assert_eq!(graph.signal_value(&SignalId::from("notional")), Some(SignalValue::Number(56.0)));
        assert_eq!(graph.signal_value(&SignalId::from("cnt")), Some(SignalValue::Number(2.0)));
        assert_eq!(graph.signal_value(&SignalId::from("avg")), Some(SignalValue::Number(56.0 / 5.0)));
        assert_eq!(graph.signal_value(&SignalId::from("min_px")), Some(SignalValue::Number(10.0)));
        assert_eq!(graph.signal_value(&SignalId::from("max_px")), Some(SignalValue::Number(12.0)));
        assert_eq!(graph.signal_value(&SignalId::from("key")), Some(key_a.clone()));

        // Different taker_order_id resets to the new aggressor.
        let u3 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Coinbase(CoinbaseTradeUpdate {
                trade_update: TradeUpdate::new(3_000, Side::Buy, 12.0, 4.0),
                taker_order_id: Some(taker_b),
                maker_order_id: Some(3),
            }),
        );
        graph.on_market_data_update(&u3);
        assert_eq!(graph.signal_value(&SignalId::from("qty")), Some(SignalValue::Number(4.0)));
        assert_eq!(graph.signal_value(&SignalId::from("cnt")), Some(SignalValue::Number(1.0)));
        assert_ne!(graph.signal_value(&SignalId::from("key")), Some(key_a));
    }

    #[test]
    fn combines_binance_fills_by_venue_timestamp_and_side() {
        let inst = "BINANCE.MONUSDT";
        let configs = vec![
            cfg("qty", inst, "quantity"),
            cfg("buy_not", inst, "buy_notional"),
            cfg("sell_not", inst, "sell_notional"),
        ];
        let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins())
            .expect("graph");

        let mut u1 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Binance(BinanceTradeUpdate {
                trade_update: TradeUpdate::new(10_000, Side::Buy, 2.0, 10.0),
                buyer_is_maker: Some(false),
            }),
        );
        u1.header.venue_timestamp_ns = Some(9_000);
        graph.on_market_data_update(&u1);

        let mut u2 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Binance(BinanceTradeUpdate {
                trade_update: TradeUpdate::new(10_500, Side::Buy, 2.5, 20.0),
                buyer_is_maker: Some(false),
            }),
        );
        u2.header.venue_timestamp_ns = Some(9_000);
        graph.on_market_data_update(&u2);

        assert_eq!(graph.signal_value(&SignalId::from("qty")), Some(SignalValue::Number(30.0)));
        assert_eq!(graph.signal_value(&SignalId::from("buy_not")), Some(SignalValue::Number(70.0)));
        assert_eq!(graph.signal_value(&SignalId::from("sell_not")), Some(SignalValue::Number(0.0)));

        // Same venue_timestamp_ns but opposite side starts a new aggressor.
        let mut u3 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Binance(BinanceTradeUpdate {
                trade_update: TradeUpdate::new(10_600, Side::Sell, 2.0, 5.0),
                buyer_is_maker: Some(true),
            }),
        );
        u3.header.venue_timestamp_ns = Some(9_000);
        graph.on_market_data_update(&u3);

        assert_eq!(graph.signal_value(&SignalId::from("qty")), Some(SignalValue::Number(5.0)));
        assert_eq!(graph.signal_value(&SignalId::from("buy_not")), Some(SignalValue::Number(0.0)));
        assert_eq!(graph.signal_value(&SignalId::from("sell_not")), Some(SignalValue::Number(10.0)));
    }

    #[test]
    fn handles_hyperliquid_zero_hash_lighter_40b_hash_and_non_finite_trades() {
        let hl_inst = "HYPERLIQUID.MONUSDCP";
        let lt_inst = "LIGHTER.MONUSDCP";
        let configs = vec![
            cfg("hl_qty", hl_inst, "quantity"),
            cfg("lt_qty", lt_inst, "quantity"),
        ];
        let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins())
            .expect("graph");

        // All-zero Hyperliquid tx_hash falls back to timestamp so distinct times do not merge.
        let mut h1 = MarketDataUpdate::public_trade_update(
            hl_inst,
            PublicTradeUpdate::Hyperliquid(HyperliquidTradeUpdate {
                trade_update: TradeUpdate::new(1_000, Side::Sell, 0.01, 100.0),
                tx_hash: Some([0u8; 32]),
                buyer: None,
                seller: Some([0x11u8; 20]),
            }),
        );
        h1.header.venue_timestamp_ns = Some(1_000);
        graph.on_market_data_update(&h1);

        let mut h2 = MarketDataUpdate::public_trade_update(
            hl_inst,
            PublicTradeUpdate::Hyperliquid(HyperliquidTradeUpdate {
                trade_update: TradeUpdate::new(2_000, Side::Sell, 0.01, 200.0),
                tx_hash: Some([0u8; 32]),
                buyer: None,
                seller: Some([0x11u8; 20]),
            }),
        );
        h2.header.venue_timestamp_ns = Some(2_000);
        graph.on_market_data_update(&h2);
        assert_eq!(graph.signal_value(&SignalId::from("hl_qty")), Some(SignalValue::Number(200.0)));

        // Non-finite trade is ignored and does not poison state.
        let bad = MarketDataUpdate::public_trade_update(
            hl_inst,
            PublicTradeUpdate::Hyperliquid(HyperliquidTradeUpdate {
                trade_update: TradeUpdate::new(2_000, Side::Sell, f64::NAN, 50.0),
                tx_hash: Some([0u8; 32]),
                buyer: None,
                seller: Some([0x11u8; 20]),
            }),
        );
        assert!(graph.on_market_data_update(&bad).is_empty());
        assert_eq!(graph.signal_value(&SignalId::from("hl_qty")), Some(SignalValue::Number(200.0)));

        // Lighter 40-byte tx_hash fallback when order IDs are absent.
        let tx40 = [0xabu8; 40];
        for sz in [50.0, 75.0] {
            let u = MarketDataUpdate::public_trade_update(
                lt_inst,
                PublicTradeUpdate::Lighter(LighterTradeUpdate {
                    trade_update: TradeUpdate::new(3_000, Side::Sell, 0.01, sz),
                    tx_hash: Some(tx40),
                    is_maker_ask: Some(false),
                    ask_account_id: None,
                    bid_account_id: None,
                    ask_order_id: None,
                    bid_order_id: None,
                }),
            );
            graph.on_market_data_update(&u);
        }
        assert_eq!(graph.signal_value(&SignalId::from("lt_qty")), Some(SignalValue::Number(125.0)));
    }

    #[test]
    fn separates_onchain_trade_orders_by_tx_hash_within_same_block() {
        let inst = "KURU2.MONUSDC";
        let configs = vec![cfg("qty", inst, "quantity")];
        let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins())
            .expect("graph");

        let make_kuru2 = |tx_hash: &str, size: f64| {
            let mut book_update = BookUpdate::new(10_000, Side::Sell, 0.01, size, 0.0);
            book_update.blockchain_attrs = Some(BlockchainAttrs {
                block_number: 100,
                transaction_index: None,
                log_index: 0,
                transaction_hash: Some(tx_hash.to_owned()),
            });
            MarketDataUpdate::new(
                monte_feed::MarketUpdateHeader::new(
                    10_000,
                    inst,
                    monte_feed::SourceEventType::Kuru2(monte_feed::Kuru2SourceEventType::Trade),
                ),
                MarketDataUpdatePayload::TradeOrder(TradeOrderUpdate::Kuru2(
                    Kuru2TradeOrderUpdate {
                        order_book_update: OrderBookUpdate::new(book_update, "1", 0.0),
                        trade_update: TradeUpdate::new(10_000, Side::Buy, 0.01, size),
                        trade_id: 1,
                        order_id: 1,
                        maker_account_id: 10,
                        taker_account_id: 20,
                        maker_side: Side::Sell,
                        taker_side: Side::Buy,
                        price_raw: 100,
                        price: 0.01,
                        filled_size_raw: 10,
                        filled_size: size,
                        remaining_size_raw: 0,
                        remaining_size: 0.0,
                        notional: 0.01 * size,
                        maker_fee_pps: 0,
                        maker_fee_quote: 0.0,
                    },
                )),
            )
        };

        // Two fills in tx1 combine; fill in tx2 (same block timestamp) resets.
        graph.on_market_data_update(&make_kuru2("0xtx1", 10.0));
        graph.on_market_data_update(&make_kuru2("0xtx1", 15.0));
        assert_eq!(graph.signal_value(&SignalId::from("qty")), Some(SignalValue::Number(25.0)));

        graph.on_market_data_update(&make_kuru2("0xtx2", 7.0));
        assert_eq!(graph.signal_value(&SignalId::from("qty")), Some(SignalValue::Number(7.0)));
    }

    #[test]
    fn rejects_unknown_attr() {
        let err = SignalGraph::from_configs(
            &[cfg("bad", "BINANCE.MONUSDT", "unknown")],
            &SignalRegistry::with_builtins(),
        )
        .unwrap_err();
        assert!(format!("{err}").contains("attr"));
    }

    #[test]
    fn trades_filter_skips_book_updates_and_merges_with_previous_packet() {
        let inst = "BINANCE.MONUSDTP";
        let mut prev_params = serde_json::Map::new();
        prev_params.insert("input_signal".to_owned(), serde_json::json!("qty"));
        let configs = vec![
            cfg("qty", inst, "quantity"),
            SignalConfig {
                id: Some(SignalId::from("prev_qty")),
                signal_type: Some("PreviousPacket".to_owned()),
                params: prev_params,
            },
        ];
        let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins())
            .expect("graph");

        let book = MarketDataUpdate::book_update(inst, BookUpdate::new(100, Side::Buy, 0.02, 0.0, 50.0));
        let trade = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Binance(BinanceTradeUpdate {
                trade_update: TradeUpdate::new(200, Side::Buy, 0.02, 12.0),
                buyer_is_maker: Some(false),
            }),
        );
        assert!(!graph.has_market_data_update_subscribers_for(&book));
        assert!(graph.has_market_data_update_subscribers_for(&trade));

        // Packet 1: trade arrives -> before_end_of_packet captures 12.0, on_after_packet resets qty to 0.0 and exposes 12.0 on prev_qty.
        graph.on_market_data_update(&trade);
        graph.on_before_end_of_packet();
        graph.on_after_packet();
        assert_eq!(graph.signal_value(&SignalId::from("qty")), Some(SignalValue::Number(0.0)));
        assert_eq!(graph.signal_value(&SignalId::from("prev_qty")), Some(SignalValue::Number(12.0)));

        // Packet 2: quiet book-only packet -> qty stays 0.0, prev_qty transitions to 0.0.
        assert!(graph.on_market_data_update(&book).is_empty());
        graph.on_before_end_of_packet();
        graph.on_after_packet();
        assert_eq!(graph.signal_value(&SignalId::from("qty")), Some(SignalValue::Number(0.0)));
        assert_eq!(graph.signal_value(&SignalId::from("prev_qty")), Some(SignalValue::Number(0.0)));
    }
}
