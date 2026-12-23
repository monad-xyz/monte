//! Settling open orders after a reconnect from REST `GET /api/v5/trade/order`
//! and `GET /api/v5/trade/fills`.
//!
//! Order status is reconciled **before** fills are applied so:
//! - any in-flight amend that succeeded before disconnect updates `quantity`
//!   and transitions `parent -> child` before fills are checked against
//!   `order.quantity`;
//! - `OrderEvent::Accepted` is emitted before any missed `OrderEvent::Filled`.

use super::replies::{classify_async_amend_failure, post_only_cancel_reason};
use super::{CancelState, EndKind, Ending, OkxOrders, fatal, parse_ms, parse_side};
use crate::worker::{Stamp, VenueEvent};
use monte_core::{Timestamp, VenueOrderId};
use monte_execution::{ExecutionError, OrderEvent, RejectReason};
use serde_json::Value;

impl OkxOrders {
    /// Reconcile an open order's pre-fill metadata from `GET /api/v5/trade/order`:
    /// records `ordId`, applies any in-flight amend that OKX accepted or
    /// rejected before disconnect (and updates `quantity` from `sz`), and emits
    /// `Accepted` if the order had fills or rested.
    pub(crate) fn reconcile_order_pre_fills(
        &mut self,
        cl_ord_id: &str,
        item: &Value,
        now: Timestamp,
        events: &mut Vec<VenueEvent>,
    ) -> Result<(), ExecutionError> {
        if !self.orders.contains_key(cl_ord_id) {
            return Ok(());
        }
        let state = item["state"].as_str().unwrap_or("");
        let acc_fill_lots = self
            .units
            .parse_wire_lots(item["accFillSz"].as_str().unwrap_or("0"))
            .map_err(|e| fatal(format!("OKX recovery invalid accFillSz: {e}")))?;
        let c_time = Stamp::from_ms(
            parse_ms(&item["cTime"]).or_else(|| parse_ms(&item["uTime"])),
            now,
        );
        let u_time = Stamp::from_ms(
            parse_ms(&item["uTime"]).or_else(|| parse_ms(&item["cTime"])),
            now,
        );

        let mut accepted_amend_req: Option<String> = None;
        let mut rejected_amend_req: Option<(String, RejectReason)> = None;
        if let Some(order) = self.orders.get_mut(cl_ord_id) {
            if let Some(id) = item["ordId"].as_str().filter(|s| !s.is_empty()) {
                order.ord_id = Some(id.to_owned());
            }
            if !order.accepted
                && (matches!(state, "live" | "partially_filled" | "filled") || acc_fill_lots > 0)
            {
                order.accepted = true;
                let venue_order_id = order
                    .ord_id
                    .clone()
                    .unwrap_or_else(|| cl_ord_id.to_owned());
                events.push(c_time.event(OrderEvent::Accepted {
                    timestamp: c_time.timestamp(),
                    internal_order_id: order.internal_order_id.clone(),
                    venue_order_id: VenueOrderId::from(venue_order_id),
                    transaction_hash: None,
                }));
            }
            // Check if an in-flight amend succeeded or failed before disconnect.
            if let Some(amend) = &order.pending_amend {
                let sz_lots = item["sz"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .and_then(|s| self.units.parse_wire_lots(s).ok());
                let req_is_ours = item["reqId"].as_str() == Some(amend.req_id.as_str());
                let amend_result = item["amendResult"].as_str();
                let req_accepted = req_is_ours && amend_result == Some("0");
                let req_rejected = req_is_ours && amend_result == Some("-1");
                let size_matched = sz_lots
                    .is_some_and(|s| Some(s) == amend.sent_total_lots && s != order.quantity);
                if req_accepted || size_matched {
                    accepted_amend_req = Some(amend.req_id.clone());
                } else if req_rejected {
                    rejected_amend_req =
                        Some((amend.req_id.clone(), classify_async_amend_failure(item)));
                } else if let Some(s) = sz_lots {
                    // Keep `order.quantity` aligned with OKX's reported `sz`
                    // so fills never trip `filled > quantity`.
                    if s > order.quantity {
                        order.quantity = s;
                    }
                }
            }
        }
        if let Some(req_id) = accepted_amend_req {
            self.accept_amend(cl_ord_id, &req_id, u_time, events);
        } else if let Some((req_id, reason)) = rejected_amend_req {
            self.reject_amend(cl_ord_id, &req_id, reason, u_time, events);
        }
        Ok(())
    }

    /// Apply any missed fills from `GET /api/v5/trade/fills` for `cl_ord_id`
    /// during reconnect recovery.
    pub(crate) fn settle_fills(
        &mut self,
        cl_ord_id: &str,
        fills: &[Value],
        now: Timestamp,
        events: &mut Vec<VenueEvent>,
    ) -> Result<(), ExecutionError> {
        // OKX returns fills newest-first; apply oldest-first.
        for fill in fills.iter().rev() {
            let trade_id = fill["tradeId"].as_str().unwrap_or("");
            if trade_id.is_empty() || self.seen_fills.contains(trade_id) {
                continue;
            }
            let side = fill["side"]
                .as_str()
                .and_then(parse_side)
                .ok_or_else(|| fatal(format!("OKX fill missing side: {fill}")))?;
            let fill_px = fill["fillPx"].as_str().unwrap_or("");
            let fill_sz = fill["fillSz"].as_str().unwrap_or("");
            let fee = fill["fee"].as_str().unwrap_or("");
            let fee_ccy = fill["feeCcy"].as_str().unwrap_or("");
            let exec_type = fill["execType"].as_str().unwrap_or("");
            let at = Stamp::from_ms(
                parse_ms(&fill["ts"]).or_else(|| parse_ms(&fill["fillTime"])),
                now,
            );
            self.apply_fill(
                cl_ord_id, trade_id, side, fill_px, fill_sz, fee, fee_ccy, exec_type, at, events,
            )?;
        }
        Ok(())
    }

    /// Finalize an open order from `GET /api/v5/trade/order` (`None` if OKX
    /// reports `51603` order does not exist). Returns `Ok(true)` if settled,
    /// `Ok(false)` if still live on OKX.
    pub(crate) fn settle_order_status(
        &mut self,
        cl_ord_id: &str,
        status: Option<&Value>,
        now: Timestamp,
        events: &mut Vec<VenueEvent>,
    ) -> Result<bool, ExecutionError> {
        let Some(order) = self.orders.get(cl_ord_id) else {
            return Ok(true);
        };
        let Some(item) = status else {
            return Ok(false);
        };

        let state = item["state"].as_str().unwrap_or("");
        if matches!(state, "live" | "partially_filled") {
            return Ok(false);
        }

        let acc_fill_str = item["accFillSz"].as_str().unwrap_or("0");
        let acc_fill_lots = self
            .units
            .parse_wire_lots(acc_fill_str)
            .map_err(|e| fatal(format!("OKX recovery invalid accFillSz {acc_fill_str:?}: {e}")))?;
        let u_time = Stamp::from_ms(
            parse_ms(&item["uTime"]).or_else(|| parse_ms(&item["cTime"])),
            now,
        );

        // Match the WS push path: a never-accepted `post_only` order cancelled
        // with zero fill because it would cross (`cancelSource == "31"`) is a
        // `PostOnlyWouldCross` rejection rather than `Expired`.
        if matches!(state, "canceled" | "mmp_canceled")
            && acc_fill_lots == 0
            && !order.accepted
            && order.cancel == CancelState::None
            && order.ord_type == "post_only"
        {
            if let Some(reason) = post_only_cancel_reason(item) {
                let id = order.internal_order_id.clone();
                self.remove(cl_ord_id);
                events.push(u_time.event(OrderEvent::Rejected {
                    timestamp: u_time.timestamp(),
                    internal_order_id: id,
                    reason,
                    transaction_hash: None,
                }));
                return Ok(true);
            }
        }

        if let Some(order) = self.orders.get_mut(cl_ord_id) {
            order.ending = Some(Ending {
                kind: if state == "filled" {
                    EndKind::Filled
                } else {
                    EndKind::Cancelled
                },
                venue_filled: acc_fill_lots,
                at: u_time,
            });
        }
        self.try_finish(cl_ord_id, events)?;
        Ok(!self.orders.contains_key(cl_ord_id))
    }
}
