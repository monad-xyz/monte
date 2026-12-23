//! Settling open orders from the venue's order history after a lost
//! connection, when their execution reports may never arrive.

use super::{CancelState, HelloTradeOrders, decimal, fatal, signed};
use monte_core::Timestamp;
use monte_execution::{ExecutionError, FillLiquidity, OrderEvent, RejectReason};
use serde_json::Value;

impl HelloTradeOrders {
    /// Settle an open order from its record in the venue's order history,
    /// once that shows it ended: the fills its reports never delivered, as
    /// one fill for their total quantity at their average price, then how it
    /// ended. Returns `None` while the order is still live there. An error is
    /// fatal: the history disagrees with what the reports said.
    pub(crate) fn settle(
        &mut self,
        trader_order_id: u64,
        record: &Value,
        now: Timestamp,
    ) -> Result<Option<Vec<OrderEvent>>, ExecutionError> {
        let quantity = |field: &str| {
            record[field]
                .as_str()
                .ok_or_else(|| format!("no {field}"))
                .and_then(|text| self.units.reported_quantity(text))
                .map_err(|error| fatal(format!("HelloTrade order history {error}: {record}")))
        };
        let status = record["status"].as_str().unwrap_or_default();
        if !matches!(status, "Executed" | "Cancelled" | "Ended")
            || quantity("remainingOpenQuantity")? > 0
        {
            return Ok(None);
        }
        let venue_filled = quantity("filledQuantity")?;
        let order = self
            .orders
            .get_mut(&trader_order_id)
            .expect("settled orders are open");
        let Ok(missed) =
            crate::recovery::FillProgress::outstanding(order.quantity, order.filled, venue_filled)
        else {
            return Err(fatal(format!(
                "HelloTrade order history shows order {} with inconsistent filled quantity: {record}",
                order.internal_order_id
            )));
        };
        let mut events = Vec::new();
        if !order.accepted {
            if venue_filled == 0 && record["cancelReason"].as_str() == Some("PostOnly") {
                let order = self.remove(trader_order_id);
                return Ok(Some(vec![OrderEvent::Rejected {
                    timestamp: now,
                    internal_order_id: order.internal_order_id,
                    reason: RejectReason::PostOnlyWouldCross(
                        "post-only order would have crossed".to_owned(),
                    ),
                    transaction_hash: None,
                }]));
            }
            let Some(venue_order_id) = record["orderId"].as_u64() else {
                return Err(fatal(format!(
                    "HelloTrade order history without orderId: {record}"
                )));
            };
            order.accepted = true;
            events.push(OrderEvent::Accepted {
                timestamp: now,
                internal_order_id: order.internal_order_id.clone(),
                venue_order_id: venue_order_id.to_string().into(),
                transaction_hash: None,
            });
        }
        if missed > 0 {
            let average = decimal(record, "filledPrice")?;
            let quantity = self
                .units
                .quantity_text(missed)
                .parse::<f64>()
                .expect("decimal text");
            let total = self
                .units
                .quantity_text(venue_filled)
                .parse::<f64>()
                .expect("decimal text");
            let price = (total * average - order.filled_notional) / quantity;
            if !price.is_finite() || price <= 0.0 {
                return Err(fatal(format!(
                    "HelloTrade order history implies a fill price of {price} for order {}: {record}",
                    order.internal_order_id
                )));
            }
            // A post-only order only ever rests, so it made every fill.
            let liquidity = if order.post_only {
                FillLiquidity::Passive
            } else {
                FillLiquidity::Unknown
            };
            order.filled = venue_filled;
            order.filled_notional = total * average;
            self.position += signed(order.side, missed);
            events.push(OrderEvent::Filled {
                timestamp: now,
                internal_order_id: order.internal_order_id.clone(),
                fill_id: format!("settled:{trader_order_id}:{venue_filled}"),
                liquidity,
                side: order.side,
                price,
                quantity,
                fee_quote: self.fees.fee_quote(liquidity, price * quantity),
                transaction_hash: None,
                left_book: false,
            });
        }
        let requested = !matches!(order.cancel, CancelState::None);
        let order = self.remove(trader_order_id);
        // A fully filled order ended with its last fill.
        if status != "Executed" {
            events.push(if requested {
                OrderEvent::CancelAccepted {
                    timestamp: now,
                    internal_order_id: order.internal_order_id,
                    transaction_hash: None,
                }
            } else {
                OrderEvent::Expired {
                    timestamp: now,
                    internal_order_id: order.internal_order_id,
                    transaction_hash: None,
                }
            });
        }
        Ok(Some(events))
    }

    /// Only an unsent placement still in the local outbox can be rejected here.
    pub(crate) fn lose(
        &mut self,
        trader_order_id: u64,
        now: Timestamp,
    ) -> Result<OrderEvent, ExecutionError> {
        let order = &self.orders[&trader_order_id];
        if !order.placing {
            return Err(fatal(format!(
                "HelloTrade order history does not show order {} (trader order ID {trader_order_id})",
                order.internal_order_id
            )));
        }
        let order = self.remove(trader_order_id);
        Ok(OrderEvent::Rejected {
            timestamp: now,
            internal_order_id: order.internal_order_id,
            reason: RejectReason::NotSent(
                "HelloTrade connection lost before the order reached the venue".to_owned(),
            ),
            transaction_hash: None,
        })
    }
}
