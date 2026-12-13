//! `AggressorTradeImpulse` signal.
//!
//! Subscribes directly to raw [`MarketDataUpdate`] events via
//! [`Signal::on_market_data_update`] so it can combine multiple fills from a
//! single aggressor trade using venue-specific identifiers (`taker_order_id`
//! on Coinbase/Lighter, `(tx_hash, taker_user)` on Hyperliquid, or
//! `(venue_timestamp_ns, side)` on timestamp-keyed venues) while keeping
//! `TradeUpdate` minimal.
//!
//! Operates in causal **running mode**: on each fill sharing the current
//! aggressor key, accumulates running totals; on a fill with a new key, resets
//! the accumulator to the new fill and emits immediately. Emits
//! `aggressor_key` as a deterministic 64-bit integer so downstream
//! `signal_sampling` rows from the same aggressor can be grouped cleanly.

use monte_config::SignalConfig;
use monte_core::{InstrumentId, Side, SignalId};
use monte_feed::{
    MarketDataUpdate, MarketDataUpdatePayload, PublicTradeUpdate, TradeOrderUpdate, TradeUpdate,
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

    fn on_market_data_update(
        &mut self,
        _ctx: &SignalContext,
        event: &MarketDataUpdate,
    ) -> SignalUpdate {
        let Some((key, trade)) = extract_aggressor_trade(event) else {
            return SignalUpdate::none();
        };

        let notional = trade.price * trade.size;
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
        self.value = match self.attr {
            AggressorTradeAttr::Count => SignalValue::Number(self.fill_count as f64),
            AggressorTradeAttr::Quantity => SignalValue::Number(self.total_quantity),
            AggressorTradeAttr::SignedQuantity => SignalValue::Number(self.signed_quantity),
            AggressorTradeAttr::AveragePrice => {
                let avg = if self.total_quantity == 0.0 {
                    trade.price
                } else {
                    self.total_notional / self.total_quantity
                };
                SignalValue::Number(avg)
            }
            AggressorTradeAttr::Notional => SignalValue::Number(self.total_notional),
            AggressorTradeAttr::BuyNotional => SignalValue::Number(self.buy_notional),
            AggressorTradeAttr::SellNotional => SignalValue::Number(self.sell_notional),
            AggressorTradeAttr::MinPrice => SignalValue::Number(self.min_price),
            AggressorTradeAttr::MaxPrice => SignalValue::Number(self.max_price),
            AggressorTradeAttr::Side => SignalValue::Number(side_sign(trade.side)),
            AggressorTradeAttr::AggressorKey => SignalValue::Integer(i128::from(key)),
        };

        SignalUpdate {
            value_dirty: true,
            validity_changed: !was_valid,
        }
    }

    fn value(&self) -> SignalValue {
        self.value.clone()
    }

    fn is_valid(&self) -> bool {
        self.is_valid
    }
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
        AggressorTradeAttr::AggressorKey => SignalValue::Integer(0),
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
        is_valid: false,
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
                    if let Some(tx_hash) = u.tx_hash {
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
                    } else if let Some(tx_hash) = u.tx_hash {
                        fnv1a_key(4, trade.side, &tx_hash, &[])
                    } else {
                        fnv1a_key(0, trade.side, &fallback_ts.to_le_bytes(), &[])
                    }
                }
                PublicTradeUpdate::Binance(_)
                | PublicTradeUpdate::Bybit(_)
                | PublicTradeUpdate::Okx(_)
                | PublicTradeUpdate::TradeUpdate(_)
                | PublicTradeUpdate::AftermathPerps(_) => {
                    fnv1a_key(0, trade.side, &fallback_ts.to_le_bytes(), &[])
                }
            };
            Some((key, trade))
        }
        MarketDataUpdatePayload::TradeOrder(trade_order) => {
            let trade = match trade_order {
                TradeOrderUpdate::AftermathPerps(u) => u.trade_update,
                TradeOrderUpdate::Kuru(u) => u.trade_update,
                TradeOrderUpdate::Kuru2(u) => u.trade_update,
                TradeOrderUpdate::Perpl(u) => u.trade_update,
                TradeOrderUpdate::Crystal(u) => u.trade_update,
            };
            let key = fnv1a_key(0, trade.side, &fallback_ts.to_le_bytes(), &[]);
            Some((key, trade))
        }
        _ => None,
    }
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
        BinanceTradeUpdate, CoinbaseTradeUpdate, HyperliquidTradeUpdate, LighterTradeUpdate,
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
    fn combines_coinbase_fills_by_taker_order_id_across_packets() {
        let inst = "COINBASE.MONUSD";
        let configs = vec![
            cfg("qty", inst, "quantity"),
            cfg("notional", inst, "notional"),
            cfg("cnt", inst, "count"),
            cfg("key", inst, "aggressor_key"),
            cfg("avg", inst, "average_price"),
        ];
        let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins())
            .expect("graph");
        assert!(!graph.is_valid(&SignalId::from("qty")));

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
        graph.on_after_packet();

        assert!(graph.is_valid(&SignalId::from("qty")));
        assert_eq!(graph.signal_value(&SignalId::from("qty")), Some(SignalValue::Number(2.0)));
        assert_eq!(graph.signal_value(&SignalId::from("cnt")), Some(SignalValue::Number(1.0)));
        let key_a = graph.signal_value(&SignalId::from("key")).unwrap();

        // Second fill of same taker_order_id in a subsequent packet accumulates.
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
            cfg("key", inst, "aggressor_key"),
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
    fn combines_hyperliquid_and_lighter_fills_by_venue_ids() {
        let hl_inst = "HYPERLIQUID.MONUSDCP";
        let lt_inst = "LIGHTER.MONUSDCP";
        let configs = vec![cfg("hl_qty", hl_inst, "quantity"), cfg("lt_qty", lt_inst, "quantity")];
        let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins())
            .expect("graph");

        let hash = [0xabu8; 32];
        let buyer = [0x11u8; 20];
        let seller1 = [0x22u8; 20];
        let seller2 = [0x33u8; 20];
        for (sz, seller) in [(100.0, seller1), (250.0, seller2)] {
            let u = MarketDataUpdate::public_trade_update(
                hl_inst,
                PublicTradeUpdate::Hyperliquid(HyperliquidTradeUpdate {
                    trade_update: TradeUpdate::new(1_000, Side::Buy, 0.01, sz),
                    tx_hash: Some(hash),
                    buyer: Some(buyer),
                    seller: Some(seller),
                }),
            );
            graph.on_market_data_update(&u);
        }
        assert_eq!(graph.signal_value(&SignalId::from("hl_qty")), Some(SignalValue::Number(350.0)));

        for (sz, ask_oid) in [(50.0, 10u64), (75.0, 11u64)] {
            let u = MarketDataUpdate::public_trade_update(
                lt_inst,
                PublicTradeUpdate::Lighter(LighterTradeUpdate {
                    trade_update: TradeUpdate::new(2_000, Side::Buy, 0.01, sz),
                    tx_hash: Some([0xcdu8; 32]),
                    is_maker_ask: Some(true),
                    ask_account_id: Some(1),
                    bid_account_id: Some(2),
                    ask_order_id: Some(ask_oid),
                    bid_order_id: Some(999),
                }),
            );
            graph.on_market_data_update(&u);
        }
        assert_eq!(graph.signal_value(&SignalId::from("lt_qty")), Some(SignalValue::Number(125.0)));
    }
}
