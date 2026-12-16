//! Reconnect settlement: applying REST trade history (`GET /fapi/v1/userTrades`,
//! max 500 rows per page on Based) and order status reads (`GET /fapi/v1/order`)
//! to reconcile any fills or cancellations missed while disconnected.

use super::{BasedOrders, CancelState, EventResult, FillInput};
use crate::worker::{Stamp, VenueEvent};
use monte_core::{InternalOrderId, Timestamp};
use monte_execution::{ExecutionError, OrderEvent, RejectReason};

#[derive(Clone, Debug)]
pub(crate) struct RestTrade {
    pub(crate) trade_id: u64,
    pub(crate) order_id: u64,
    pub(crate) price: f64,
    pub(crate) qty_str: String,
    pub(crate) commission: f64,
    pub(crate) commission_asset: Option<String>,
    pub(crate) is_maker: bool,
    pub(crate) time_ms: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct RestOrderStatus {
    pub(crate) order_id: u64,
    pub(crate) status: String,
    pub(crate) update_time_ms: Option<u64>,
    pub(crate) orig_qty: Option<String>,
    pub(crate) price: Option<String>,
}

impl BasedOrders {
    pub(crate) fn settle_trades(&mut self, trades: &[RestTrade], now_ns: Timestamp) -> EventResult {
        let mut events = Vec::new();
        for trade in trades {
            if self.seen_trades.contains(&trade.trade_id) {
                continue;
            }
            let Some(internal_order_id) = self.by_oid.get(&trade.order_id).cloned() else {
                return Err(ExecutionError::new(format!(
                    "Based recovery found a fill (tradeId={}, orderId={}) for an order this \
                     strategy did not place",
                    trade.trade_id, trade.order_id
                )));
            };
            let stamp = Stamp::from_ms(Some(trade.time_ms), now_ns);
            events.extend(self.apply_fill(FillInput {
                internal_order_id: &internal_order_id,
                order_id: trade.order_id,
                trade_id: trade.trade_id,
                price: trade.price,
                qty_str: &trade.qty_str,
                commission: trade.commission,
                commission_asset: trade.commission_asset.as_deref(),
                is_maker: trade.is_maker,
                reported_filled: false,
                stamp,
            })?);
        }
        Ok(events)
    }

    pub(crate) fn record_rest_order_id(
        &mut self,
        internal_order_id: &InternalOrderId,
        order_id: u64,
    ) {
        self.by_oid.insert(order_id, internal_order_id.clone());
        if let Some(order) = self.orders.get_mut(internal_order_id) {
            order.order_id = Some(order_id);
        }
    }

    pub(crate) fn resolve_rest_status(
        &mut self,
        internal_order_id: &InternalOrderId,
        status: &RestOrderStatus,
        now_ns: Timestamp,
    ) -> (InternalOrderId, Vec<VenueEvent>) {
        self.record_rest_order_id(internal_order_id, status.order_id);
        let orig_qty = status
            .orig_qty
            .as_deref()
            .and_then(|q| self.units.qty_from_str(q).ok());
        let price_ticks = status
            .price
            .as_deref()
            .and_then(|p| self.units.price_from_str(p).ok())
            .filter(|&p| p > 0);
        let applied = self.orders.get(internal_order_id).is_some_and(|parent| {
            orig_qty.is_some_and(|total| total != parent.quantity_steps)
                || price_ticks.is_some_and(|ticks| {
                    parent.price_ticks.is_some_and(|parent_ticks| ticks != parent_ticks)
                })
        });
        match self.in_flight_modify_child(internal_order_id) {
            Some(child_id) if applied => {
                let stamp = Stamp::from_ms(status.update_time_ms, now_ns);
                let events = self.transfer_modified_order(
                    internal_order_id,
                    &child_id,
                    Some(status.order_id),
                    orig_qty,
                    stamp,
                );
                (child_id, events)
            }
            _ => (internal_order_id.clone(), Vec::new()),
        }
    }

    pub(crate) fn settle_order(
        &mut self,
        internal_order_id: &InternalOrderId,
        rest_status: Option<&RestOrderStatus>,
        now_ns: Timestamp,
    ) -> Vec<VenueEvent> {
        let mut events = Vec::new();
        let (parent_cloid, already_terminal, pending_child) = {
            let Some(order) = self.orders.get(internal_order_id) else {
                return events;
            };
            (
                order.client_order_id.clone(),
                order.terminal,
                order.pending_replace.clone(),
            )
        };

        let mut child_reject_reason = None;
        if already_terminal {
            if pending_child.is_some() {
                child_reject_reason = Some(RejectReason::ReplacedOrderGone);
            }
        } else {
            let order = self
                .orders
                .get_mut(internal_order_id)
                .expect("checked above");
            match rest_status {
                None => {
                    order.terminal = true;
                    order.rejected = true;
                    order.pending_replace = None;
                    events.push(VenueEvent::local(OrderEvent::Rejected {
                        timestamp: now_ns,
                        internal_order_id: internal_order_id.clone(),
                        reason: RejectReason::NotSent("order not found after reconnect".to_owned()),
                        transaction_hash: None,
                    }));
                    child_reject_reason = Some(RejectReason::ReplacedOrderGone);
                }
                Some(info) => {
                    let stamp = Stamp::from_ms(info.update_time_ms, now_ns);
                    match info.status.as_str() {
                        "FILLED" | "CANCELED" => {
                            order.terminal = true;
                            order.ending = None;
                            let had_cancel = order.cancel != CancelState::None
                                || order.pending_replace.is_some();
                            order.pending_replace = None;
                            let event = if had_cancel {
                                OrderEvent::CancelAccepted {
                                    timestamp: stamp.timestamp(),
                                    internal_order_id: internal_order_id.clone(),
                                    transaction_hash: None,
                                }
                            } else {
                                OrderEvent::Expired {
                                    timestamp: stamp.timestamp(),
                                    internal_order_id: internal_order_id.clone(),
                                    transaction_hash: None,
                                }
                            };
                            events.push(stamp.event(event));
                            child_reject_reason = Some(RejectReason::NotSent(
                                "modify interrupted by reconnect".to_owned(),
                            ));
                        }
                        "EXPIRED" | "EXPIRED_IN_MATCH" => {
                            order.terminal = true;
                            order.pending_replace = None;
                            events.push(stamp.event(OrderEvent::Expired {
                                timestamp: stamp.timestamp(),
                                internal_order_id: internal_order_id.clone(),
                                transaction_hash: None,
                            }));
                            child_reject_reason = Some(RejectReason::NotSent(
                                "modify interrupted by reconnect".to_owned(),
                            ));
                        }
                        "REJECTED" => {
                            order.terminal = true;
                            order.rejected = true;
                            order.pending_replace = None;
                            events.push(stamp.event(OrderEvent::Rejected {
                                timestamp: stamp.timestamp(),
                                internal_order_id: internal_order_id.clone(),
                                reason: RejectReason::VenueError(
                                    "order rejected by Based".to_owned(),
                                ),
                                transaction_hash: None,
                            }));
                            child_reject_reason = Some(RejectReason::ReplacedOrderGone);
                        }
                        _ => {}
                    }
                }
            }
        }

        if let (Some(child_id), Some(reason)) = (pending_child, child_reject_reason)
            && let Some(child) = self.orders.get_mut(&child_id)
            && !child.terminal
            && !child.accepted
            && child.client_order_id == parent_cloid
        {
            child.terminal = true;
            child.rejected = true;
            events.push(VenueEvent::local(OrderEvent::Rejected {
                timestamp: now_ns,
                internal_order_id: child_id,
                reason,
                transaction_hash: None,
            }));
        }

        events
    }
}
