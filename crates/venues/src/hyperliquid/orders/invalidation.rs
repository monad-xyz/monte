//! A fresh placement batch shares one action nonce. A successful competing
//! noop can rule out the entire batch, never an individual modify version.

use super::{Batch, Cloid, HyperliquidOrders, cloid_text};
use monte_core::Timestamp;
use monte_execution::{OrderEvent, RejectReason};
use std::collections::HashSet;

impl HyperliquidOrders {
    pub(super) fn capture_lost_placements(&mut self) {
        for post in std::mem::take(&mut self.in_flight).into_values() {
            if self.invalidate_placements
                && let Batch::Place(keys) = post.batch
                && self.can_invalidate(&keys)
            {
                self.pending_invalidations.push((post.nonce, keys));
            }
        }
    }

    fn can_invalidate(&self, keys: &[Cloid]) -> bool {
        self.parked_fills.is_empty()
            && self.sweep_oids().next().is_none()
            && keys.iter().all(|key| {
                self.orders.get(key).is_some_and(|order| {
                    order.placement_sent
                        && order.placing
                        && order.oid.is_none()
                        && !order.accepted
                        && order.filled == 0
                        && order.ending.is_none()
                        && order.wire_cloid == *key
                        && !self.groups.contains_key(key)
                })
            })
    }

    /// Attempt each batch at most once. A missing reply cannot authorize a
    /// retry that interprets "nonce already used" as proof of invalidation.
    pub(crate) fn take_invalidations(
        &mut self,
        unknown: &HashSet<String>,
    ) -> Vec<(u64, Vec<Cloid>)> {
        let mut ready = Vec::new();
        for (nonce, keys) in std::mem::take(&mut self.pending_invalidations) {
            if !self.can_invalidate(&keys) {
                continue;
            }
            if keys.iter().all(|key| unknown.contains(&cloid_text(*key))) {
                ready.push((nonce, keys));
            } else {
                self.pending_invalidations.push((nonce, keys));
            }
        }
        ready
    }

    pub(crate) fn noop_body(&mut self, nonce: u64) -> Result<String, String> {
        let mut body = String::new();
        self.signer.invalidate(nonce)?.write_payload_json(&mut body);
        Ok(body)
    }

    pub(crate) fn record_invalidation(&mut self, keys: Vec<Cloid>) {
        self.confirmed_invalidations.push(keys);
    }

    pub(crate) fn release_invalidations(&mut self, now: Timestamp) -> Vec<OrderEvent> {
        std::mem::take(&mut self.confirmed_invalidations)
            .into_iter()
            .flat_map(|keys| self.confirm_invalidation(&keys, now))
            .collect()
    }

    /// A protective sweep may have discovered conflicting evidence during I/O.
    fn confirm_invalidation(
        &mut self,
        keys: &[Cloid],
        now: Timestamp,
    ) -> Vec<OrderEvent> {
        if !self.can_invalidate(keys) {
            return Vec::new();
        }
        keys.iter()
            .map(|key| OrderEvent::Rejected {
                timestamp: now,
                internal_order_id: self.remove(*key).internal_order_id,
                reason: RejectReason::NotSent(
                    "Hyperliquid invalidated placement nonce during recovery".to_owned(),
                ),
                transaction_hash: None,
            })
            .collect()
    }
}
