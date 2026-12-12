//! Order state tracker and event decoder for Polymarket CLOB live order entry.
//!
//! Tracks active orders (`InternalOrderId <-> venue_order_id`), deduplicates
//! fills across Polymarket's User WebSocket `trade` lifecycle (`MATCHED` ->
//! `MINED` -> `CONFIRMED`) and REST `GET /data/trades` reconciliation, and
//! converts `POST /order`, `DELETE /order`, `DELETE /cancel-market-orders`,
//! and User WebSocket `order`/`trade` messages into [`VenueEvent`]s.

use super::rest::{
    CancelOrdersResponse, MakerOrderRecord, OpenOrderRecord, PostOrderResponse, TradeRecord,
    classify_cancel_reject, classify_submit_reject,
};
use crate::worker::{VenueEvent, now_timestamp_ns};
use monte_core::{InternalOrderId, OrderType, Side, Timestamp, VenueOrderId};
use monte_execution::{
    ExecutionError, FillLiquidity, OrderEvent, RejectReason, SubmitOrderRequest,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const QTY_EPS: f64 = 1e-6;

/// Parsed User WebSocket `order` event (`event_type == "order"`).
#[derive(Clone, Debug, Deserialize)]
pub struct WsOrderMessage {
    pub id: String,
    #[serde(default)]
    pub market: String,
    #[serde(default)]
    pub asset_id: String,
    #[serde(default)]
    pub side: String,
    #[serde(default)]
    pub price: String,
    #[serde(rename = "type", default)]
    pub msg_type: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub original_size: Option<String>,
    #[serde(default)]
    pub size_matched: Option<String>,
    #[serde(default)]
    pub timestamp: Option<Value>,
}

/// Parsed User WebSocket `trade` event (`event_type == "trade"`).
#[derive(Clone, Debug, Deserialize)]
pub struct WsTradeMessage {
    pub id: String,
    #[serde(default)]
    pub market: String,
    #[serde(default)]
    pub asset_id: String,
    #[serde(default)]
    pub side: String,
    #[serde(default)]
    pub size: String,
    #[serde(default)]
    pub price: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub taker_order_id: Option<String>,
    #[serde(default)]
    pub maker_orders: Vec<MakerOrderRecord>,
    #[serde(default)]
    pub fee_rate_bps: Option<String>,
    #[serde(default)]
    pub trader_side: Option<String>,
    #[serde(default)]
    pub transaction_hash: Option<String>,
    #[serde(default)]
    pub match_time_micro: Option<String>,
    #[serde(default, alias = "match_time")]
    pub matchtime: Option<Value>,
    #[serde(default)]
    pub timestamp: Option<Value>,
}

#[derive(Clone, Debug)]
struct TrackedOrder {
    internal_order_id: InternalOrderId,
    venue_order_id: String,
    side: Side,
    order_type: OrderType,
    quantity: f64,
    filled_quantity: f64,
    cancel_requested: bool,
    terminal: bool,
}

/// Tracks every order placed in this session and decodes Polymarket REST & WS
/// events into `VenueEvent`s.
pub struct PolymarketOrderTracker {
    token_id: String,
    condition_id: String,
    by_venue_id: HashMap<String, TrackedOrder>,
    venue_id_by_internal: HashMap<InternalOrderId, String>,
    /// Deduplication keys `(trade_id, venue_order_id)` for already-emitted fills.
    seen_fills: HashSet<(String, String)>,
    /// Trade IDs seen before startup or already accounted for.
    ignored_trade_ids: HashSet<String>,
    /// Net position change from our own fills in this session (for sanity checks).
    session_net_fill_qty: f64,
}

impl PolymarketOrderTracker {
    pub fn new(token_id: String, condition_id: String) -> Self {
        Self {
            token_id,
            condition_id,
            by_venue_id: HashMap::new(),
            venue_id_by_internal: HashMap::new(),
            seen_fills: HashSet::new(),
            ignored_trade_ids: HashSet::new(),
            session_net_fill_qty: 0.0,
        }
    }

    /// Record trade IDs that already existed before this session started so
    /// reconnect reconciliation never mistakes historical fills for unknown fills.
    pub fn seed_existing_trades(&mut self, trades: &[TradeRecord]) {
        for trade in trades {
            self.ignored_trade_ids.insert(trade.id.clone());
        }
    }

    pub fn venue_order_id(&self, internal_id: &InternalOrderId) -> Option<&str> {
        self.venue_id_by_internal.get(internal_id).map(String::as_str)
    }

    pub fn has_open_orders(&self) -> bool {
        self.by_venue_id.values().any(|o| !o.terminal)
    }

    pub fn open_venue_order_ids(&self) -> Vec<String> {
        self.by_venue_id
            .values()
            .filter(|o| !o.terminal)
            .map(|o| o.venue_order_id.clone())
            .collect()
    }

    pub fn session_net_fill_qty(&self) -> f64 {
        self.session_net_fill_qty
    }

    /// Mark an order as having a cancel in flight so its cancellation emits
    /// `CancelAccepted` rather than an unsolicited `Expired`.
    pub fn mark_cancel_requested(&mut self, internal_id: &InternalOrderId) -> Option<String> {
        let venue_id = self.venue_id_by_internal.get(internal_id)?.clone();
        if let Some(order) = self.by_venue_id.get_mut(&venue_id) {
            order.cancel_requested = true;
        }
        Some(venue_id)
    }

    /// Mark all listed internal orders as having a cancel requested (for `CancelAll`).
    pub fn mark_cancel_all_requested(&mut self, internal_ids: &[InternalOrderId]) {
        for id in internal_ids {
            let _ = self.mark_cancel_requested(id);
        }
        // Also mark any other open orders we know about so cancel-market-orders
        // reports them cleanly as CancelAccepted.
        for order in self.by_venue_id.values_mut() {
            if !order.terminal {
                order.cancel_requested = true;
            }
        }
    }

    /// Process the synchronous `POST /order` response.
    pub fn on_post_order_response(
        &mut self,
        request: &SubmitOrderRequest,
        resp: PostOrderResponse,
    ) -> Vec<VenueEvent> {
        let now = now_timestamp_ns();
        if !resp.success || resp.order_id.trim().is_empty() {
            let msg = resp
                .error_msg
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("order rejected (status={})", resp.status));
            let reason = classify_submit_reject(None, &msg);
            return vec![VenueEvent::local(OrderEvent::Rejected {
                timestamp: now,
                internal_order_id: request.internal_order_id.clone(),
                reason,
                transaction_hash: None,
            })];
        }

        let venue_id = resp.order_id.trim().to_owned();
        let status_lower = resp.status.to_ascii_lowercase();
        let tracked = TrackedOrder {
            internal_order_id: request.internal_order_id.clone(),
            venue_order_id: venue_id.clone(),
            side: request.side,
            order_type: request.order_type,
            quantity: request.quantity,
            filled_quantity: 0.0,
            cancel_requested: false,
            terminal: false,
        };
        self.venue_id_by_internal
            .insert(request.internal_order_id.clone(), venue_id.clone());
        self.by_venue_id.insert(venue_id.clone(), tracked);

        let mut events = vec![VenueEvent::local(OrderEvent::Accepted {
            timestamp: now,
            internal_order_id: request.internal_order_id.clone(),
            venue_order_id: VenueOrderId::from(venue_id.clone()),
            transaction_hash: resp.transaction_hashes.first().cloned(),
        })];

        // If an IOC/FAK order matched nothing (`unmatched`), it leaves the book immediately.
        if status_lower == "unmatched"
            || (matches!(request.order_type, OrderType::Ioc) && status_lower == "canceled")
        {
            if let Some(order) = self.by_venue_id.get_mut(&venue_id) {
                order.terminal = true;
            }
            events.push(VenueEvent::local(OrderEvent::Expired {
                timestamp: now,
                internal_order_id: request.internal_order_id.clone(),
                transaction_hash: None,
            }));
        }

        events
    }

    /// Process a `DELETE /order` response.
    pub fn on_cancel_order_response(
        &mut self,
        internal_id: &InternalOrderId,
        venue_id: &str,
        resp: CancelOrdersResponse,
    ) -> Vec<VenueEvent> {
        let now = now_timestamp_ns();
        if resp.canceled.iter().any(|id| id == venue_id) {
            if let Some(order) = self.by_venue_id.get_mut(venue_id) {
                if order.terminal {
                    return Vec::new();
                }
                order.terminal = true;
            }
            return vec![VenueEvent::local(OrderEvent::CancelAccepted {
                timestamp: now,
                internal_order_id: internal_id.clone(),
                transaction_hash: None,
            })];
        }
        if let Some(reason_msg) = resp.not_canceled.get(venue_id) {
            if let Some(order) = self.by_venue_id.get_mut(venue_id) {
                order.cancel_requested = false;
            }
            let reason = classify_cancel_reject(None, reason_msg);
            return vec![VenueEvent::local(OrderEvent::CancelRejected {
                timestamp: now,
                internal_order_id: internal_id.clone(),
                reason,
                transaction_hash: None,
            })];
        }
        // Empty canceled + empty not_canceled can happen if the order already left the book.
        if let Some(order) = self.by_venue_id.get(venue_id)
            && order.terminal
        {
            return Vec::new();
        }
        vec![VenueEvent::local(OrderEvent::CancelRejected {
            timestamp: now,
            internal_order_id: internal_id.clone(),
            reason: RejectReason::OrderNotLive("order not returned in cancel response".to_owned()),
            transaction_hash: None,
        })]
    }

    /// Process a `DELETE /cancel-market-orders` response for `WorkerCommand::CancelAll`.
    pub fn on_cancel_all_response(
        &mut self,
        requested: &[InternalOrderId],
        resp: CancelOrdersResponse,
    ) -> Vec<VenueEvent> {
        let now = now_timestamp_ns();
        let canceled_set: HashSet<&str> = resp.canceled.iter().map(String::as_str).collect();
        let mut events = Vec::new();
        let mut emitted: HashSet<InternalOrderId> = HashSet::new();

        for venue_id in &resp.canceled {
            if let Some(order) = self.by_venue_id.get_mut(venue_id)
                && !order.terminal
            {
                order.terminal = true;
                emitted.insert(order.internal_order_id.clone());
                events.push(VenueEvent::local(OrderEvent::CancelAccepted {
                    timestamp: now,
                    internal_order_id: order.internal_order_id.clone(),
                    transaction_hash: None,
                }));
            }
        }

        for internal_id in requested {
            if emitted.contains(internal_id) {
                continue;
            }
            let Some(venue_id) = self.venue_id_by_internal.get(internal_id).cloned() else {
                events.push(VenueEvent::local(OrderEvent::CancelRejected {
                    timestamp: now,
                    internal_order_id: internal_id.clone(),
                    reason: RejectReason::OrderNotLive("unknown venue order ID".to_owned()),
                    transaction_hash: None,
                }));
                continue;
            };
            if canceled_set.contains(venue_id.as_str()) {
                continue;
            }
            if let Some(order) = self.by_venue_id.get(&venue_id)
                && order.terminal
            {
                continue;
            }
            let reason = resp
                .not_canceled
                .get(&venue_id)
                .map(|msg| classify_cancel_reject(None, msg))
                .unwrap_or_else(|| {
                    RejectReason::OrderNotLive(
                        "order not canceled by cancel-market-orders".to_owned(),
                    )
                });
            events.push(VenueEvent::local(OrderEvent::CancelRejected {
                timestamp: now,
                internal_order_id: internal_id.clone(),
                reason,
                transaction_hash: None,
            }));
        }

        events
    }

    /// Process a User WebSocket `order` event.
    pub fn on_ws_order(&mut self, msg: &WsOrderMessage) -> Result<Vec<VenueEvent>, ExecutionError> {
        if !msg.asset_id.is_empty() && msg.asset_id != self.token_id {
            return Ok(Vec::new());
        }
        let Some(order) = self.by_venue_id.get_mut(&msg.id) else {
            // Order from before startup or another strategy is ignored on placement/cancel
            // if we never placed it, except an active placement in our market that we
            // did not place is fatal.
            if msg.msg_type.eq_ignore_ascii_case("PLACEMENT") {
                return Err(ExecutionError::new(format!(
                    "Polymarket reported order placement {} in {} that this strategy did not place",
                    msg.id, self.token_id
                )));
            }
            return Ok(Vec::new());
        };
        if order.terminal {
            return Ok(Vec::new());
        }
        let venue_ts = parse_ws_timestamp_ns(msg.timestamp.as_ref());
        let event_ts = venue_ts.unwrap_or_else(now_timestamp_ns);
        let msg_type = msg.msg_type.to_ascii_uppercase();
        let status = msg
            .status
            .as_deref()
            .unwrap_or("")
            .to_ascii_uppercase();

        if msg_type == "CANCELLATION" || status == "CANCELED" || status == "CANCELLED" {
            order.terminal = true;
            let ev = if order.cancel_requested {
                OrderEvent::CancelAccepted {
                    timestamp: event_ts,
                    internal_order_id: order.internal_order_id.clone(),
                    transaction_hash: None,
                }
            } else {
                OrderEvent::Expired {
                    timestamp: event_ts,
                    internal_order_id: order.internal_order_id.clone(),
                    transaction_hash: None,
                }
            };
            return Ok(vec![wrap_event(ev, venue_ts)]);
        }

        Ok(Vec::new())
    }

    /// Process a User WebSocket `trade` event.
    pub fn on_ws_trade(&mut self, msg: &WsTradeMessage) -> Result<Vec<VenueEvent>, ExecutionError> {
        if !msg.market.is_empty()
            && !msg.market.eq_ignore_ascii_case(&self.condition_id)
            && !msg.asset_id.is_empty()
            && msg.asset_id != self.token_id
        {
            return Ok(Vec::new());
        }
        let status = msg.status.to_ascii_uppercase();
        if status == "FAILED" {
            // Check whether we already emitted a fill for this trade.
            let was_ours = self
                .seen_fills
                .iter()
                .any(|(tid, _)| tid == &msg.id);
            if was_ours {
                return Err(ExecutionError::new(format!(
                    "Polymarket trade {} failed on-chain settlement after MATCHED",
                    msg.id
                )));
            }
            return Ok(Vec::new());
        }
        // Only apply fills on MATCHED / MINED / CONFIRMED (deduplicated by seen_fills).
        if !matches!(status.as_str(), "MATCHED" | "MINED" | "CONFIRMED") {
            return Ok(Vec::new());
        }
        let venue_ts = parse_trade_timestamp_ns(
            msg.match_time_micro.as_deref(),
            msg.matchtime.as_ref(),
            msg.timestamp.as_ref(),
        );
        self.apply_trade(
            &msg.id,
            &msg.asset_id,
            &msg.side,
            &msg.price,
            &msg.size,
            msg.taker_order_id.as_deref(),
            &msg.maker_orders,
            msg.fee_rate_bps.as_deref(),
            msg.trader_side.as_deref(),
            msg.transaction_hash.as_deref(),
            venue_ts,
        )
    }

    /// Reconcile a REST `TradeRecord` after a WebSocket disconnect.
    pub fn reconcile_trade(
        &mut self,
        trade: &TradeRecord,
    ) -> Result<Vec<VenueEvent>, ExecutionError> {
        if self.ignored_trade_ids.contains(&trade.id) {
            return Ok(Vec::new());
        }
        let status = trade.status.to_ascii_uppercase();
        if status == "FAILED" {
            if self.seen_fills.iter().any(|(tid, _)| tid == &trade.id) {
                return Err(ExecutionError::new(format!(
                    "Polymarket trade {} failed on-chain settlement during reconnect reconciliation",
                    trade.id
                )));
            }
            return Ok(Vec::new());
        }
        if !matches!(status.as_str(), "MATCHED" | "MINED" | "CONFIRMED") {
            return Ok(Vec::new());
        }
        let venue_ts = parse_trade_timestamp_ns(
            trade.match_time_micro.as_deref(),
            trade.match_time.as_ref(),
            trade.last_update.as_ref(),
        );
        self.apply_trade(
            &trade.id,
            &trade.asset_id,
            &trade.side,
            &trade.price,
            &trade.size,
            Some(&trade.taker_order_id),
            &trade.maker_orders,
            trade.fee_rate_bps.as_deref(),
            trade.trader_side.as_deref(),
            trade.transaction_hash.as_deref(),
            venue_ts,
        )
    }

    /// Reconcile one tracked open order against `GET /data/order/{id}` after a disconnect.
    pub fn reconcile_order_status(
        &mut self,
        venue_id: &str,
        record: Option<&OpenOrderRecord>,
    ) -> Vec<VenueEvent> {
        let Some(order) = self.by_venue_id.get_mut(venue_id) else {
            return Vec::new();
        };
        if order.terminal {
            return Vec::new();
        }
        let now = now_timestamp_ns();
        let status = record
            .map(|r| r.status.to_ascii_uppercase())
            .unwrap_or_else(|| "CANCELED".to_owned());
        match status.as_str() {
            "LIVE" | "OPEN" | "DELAYED" => Vec::new(),
            "MATCHED" => {
                order.terminal = true;
                Vec::new()
            }
            "CANCELED" | "CANCELLED" | "UNMATCHED" | _ => {
                order.terminal = true;
                let ev = if order.cancel_requested {
                    OrderEvent::CancelAccepted {
                        timestamp: now,
                        internal_order_id: order.internal_order_id.clone(),
                        transaction_hash: None,
                    }
                } else {
                    OrderEvent::Expired {
                        timestamp: now,
                        internal_order_id: order.internal_order_id.clone(),
                        transaction_hash: None,
                    }
                };
                vec![VenueEvent::local(ev)]
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_trade(
        &mut self,
        trade_id: &str,
        asset_id: &str,
        _side_str: &str,
        price_str: &str,
        size_str: &str,
        taker_order_id: Option<&str>,
        maker_orders: &[MakerOrderRecord],
        fee_rate_bps_str: Option<&str>,
        trader_side: Option<&str>,
        tx_hash: Option<&str>,
        venue_ts: Option<Timestamp>,
    ) -> Result<Vec<VenueEvent>, ExecutionError> {
        let event_ts = venue_ts.unwrap_or_else(now_timestamp_ns);
        let tx = tx_hash
            .filter(|h| !h.trim().is_empty() && !h.chars().all(|c| c == '0' || c == 'x'))
            .map(str::to_owned);
        let fee_rate_bps: f64 = fee_rate_bps_str
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0);
        let mut events = Vec::new();
        let mut matched_any = false;

        // 1. Check if we are the taker on this trade.
        if let Some(taker_id) = taker_order_id
            && !taker_id.is_empty()
            && self.by_venue_id.contains_key(taker_id)
        {
            matched_any = true;
            let key = (trade_id.to_owned(), taker_id.to_owned());
            if self.seen_fills.insert(key) {
                let price: f64 = price_str.parse().unwrap_or(0.0);
                let qty: f64 = size_str.parse().unwrap_or(0.0);
                if price > 0.0 && qty > 0.0 {
                    let fee_quote = qty * price * (fee_rate_bps / 10_000.0);
                    if let Some(ev) = self.record_fill(
                        taker_id,
                        format!("{trade_id}:taker"),
                        FillLiquidity::Aggressive,
                        price,
                        qty,
                        fee_quote,
                        tx.clone(),
                        event_ts,
                        venue_ts,
                    ) {
                        events.push(ev);
                    }
                }
            }
        }

        // 2. Check if any of our maker orders were filled in this trade.
        for (idx, maker) in maker_orders.iter().enumerate() {
            if !maker.asset_id.is_empty() && maker.asset_id != self.token_id {
                continue;
            }
            if self.by_venue_id.contains_key(&maker.order_id) {
                matched_any = true;
                let key = (trade_id.to_owned(), maker.order_id.clone());
                if self.seen_fills.insert(key) {
                    let price: f64 = maker.price.parse().unwrap_or(0.0);
                    let qty: f64 = maker.matched_amount.parse().unwrap_or(0.0);
                    if price > 0.0 && qty > 0.0 {
                        // Polymarket makers pay 0 execution fee (rebates are paid out-of-band).
                        if let Some(ev) = self.record_fill(
                            &maker.order_id,
                            format!("{trade_id}:maker:{idx}"),
                            FillLiquidity::Passive,
                            price,
                            qty,
                            0.0,
                            tx.clone(),
                            event_ts,
                            venue_ts,
                        ) {
                            events.push(ev);
                        }
                    }
                }
            }
        }

        // 3. A fill on our token_id that does not match any order this strategy placed is fatal!
        if !matched_any
            && asset_id == self.token_id
            && !self.ignored_trade_ids.contains(trade_id)
            && !matches!(trader_side, Some(s) if s.is_empty())
        {
            return Err(ExecutionError::new(format!(
                "Polymarket reported fill {trade_id} on token {} for an order this strategy did not place",
                self.token_id
            )));
        }

        Ok(events)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_fill(
        &mut self,
        venue_id: &str,
        fill_id: String,
        liquidity: FillLiquidity,
        price: f64,
        quantity: f64,
        fee_quote: f64,
        transaction_hash: Option<String>,
        event_ts: Timestamp,
        venue_ts: Option<Timestamp>,
    ) -> Option<VenueEvent> {
        let order = self.by_venue_id.get_mut(venue_id)?;
        order.filled_quantity += quantity;
        let signed = match order.side {
            Side::Buy => quantity,
            Side::Sell => -quantity,
        };
        self.session_net_fill_qty += signed;
        let left_book = order.filled_quantity + QTY_EPS >= order.quantity
            || matches!(order.order_type, OrderType::Ioc);
        if left_book {
            order.terminal = true;
        }
        let ev = OrderEvent::Filled {
            timestamp: event_ts,
            internal_order_id: order.internal_order_id.clone(),
            fill_id,
            liquidity,
            side: order.side,
            price,
            quantity,
            fee_quote,
            transaction_hash,
            left_book,
        };
        Some(wrap_event(ev, venue_ts))
    }
}

fn wrap_event(event: OrderEvent, venue_ts: Option<Timestamp>) -> VenueEvent {
    match venue_ts {
        Some(_) => VenueEvent::venue(event),
        None => VenueEvent::local(event),
    }
}

fn parse_numeric_value(val: &Value) -> Option<u64> {
    if let Some(u) = val.as_u64() {
        Some(u)
    } else if let Some(s) = val.as_str() {
        s.trim().parse::<u64>().ok()
    } else {
        None
    }
}

/// Parse Polymarket timestamp (seconds, milliseconds, or microseconds) to nanoseconds.
pub fn parse_ws_timestamp_ns(val: Option<&Value>) -> Option<Timestamp> {
    let raw = parse_numeric_value(val?)?;
    if raw == 0 {
        return None;
    }
    if raw < 100_000_000_000 {
        raw.checked_mul(1_000_000_000)
    } else if raw < 100_000_000_000_000 {
        raw.checked_mul(1_000_000)
    } else if raw < 100_000_000_000_000_000 {
        raw.checked_mul(1_000)
    } else {
        Some(raw)
    }
}

/// Prefer `match_time_micro` (Unix microseconds), falling back to `matchtime` / `timestamp`.
pub fn parse_trade_timestamp_ns(
    match_time_micro: Option<&str>,
    matchtime: Option<&Value>,
    timestamp: Option<&Value>,
) -> Option<Timestamp> {
    if let Some(micro_str) = match_time_micro
        && let Ok(us) = micro_str.trim().parse::<u64>()
        && us > 0
    {
        return us.checked_mul(1_000);
    }
    parse_ws_timestamp_ns(matchtime).or_else(|| parse_ws_timestamp_ns(timestamp))
}
