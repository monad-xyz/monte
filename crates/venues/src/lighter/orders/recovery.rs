//! Client indexes are stable across both API keys, including before the
//! exchange assigns an order index. Keep both identities through settlement.
use super::*;
use crate::live_session::RecoveryLimits;
use crate::recovery::{
    Action, CancelOutcome, Config, Fill, FillProgress, Order as Seed, OrderState, Policy, Reply,
    Snapshot, Status, driver::RecoveryDriver,
};
use tokio::time::Instant;

struct Identity {
    id: InternalOrderId,
    venue: Option<i64>,
    quantity: u64,
    side: Side,
    at: Option<Stamp>,
    accepted: bool,
}

impl Identity {
    fn bind(&mut self, venue: Option<i64>, at: Stamp) -> Result<(), ExecutionError> {
        if let Some(index) = venue {
            if self.venue.is_some_and(|old| old != index) {
                return Err(fatal(format!(
                    "conflicting Lighter order indexes for {}",
                    self.id
                )));
            }
            self.venue = Some(index);
        }
        self.at.get_or_insert(at);
        Ok(())
    }
}

pub(in crate::lighter) struct Recovery {
    pub(in crate::lighter) episode: RecoveryDriver,
    identities: HashMap<ClientIndex, Identity>,
    socket_orders: Vec<Value>,
    socket_trades: Vec<Value>,
    terminal: HashMap<InternalOrderId, (Stamp, String)>,
    indexes: HashMap<InternalOrderId, ClientIndex>,
}

impl Recovery {
    pub(in crate::lighter) fn start(
        orders: &mut LighterOrders,
        limits: RecoveryLimits,
    ) -> Result<Self, ExecutionError> {
        let mut seeds = Vec::new();
        let mut identities = HashMap::new();
        let mut terminal = HashMap::new();
        for (&index, order) in &mut orders.orders {
            let id = order.internal_order_id.clone();
            let venue = index.to_string().into();
            let mut fills = FillProgress::default();
            if order.filled > 0 {
                fills
                    .execute(order.quantity, order.filled)
                    .map_err(ExecutionError::new)?;
            }
            // Transfer pending closure to the ledger. Applying a trade must
            // not independently publish that closure in the live tracker.
            let state = if let Some(end) = order.ending.take() {
                if end.kind == EndKind::Filled && end.venue_filled != order.quantity {
                    return Err(ExecutionError::new("incomplete Lighter filled order"));
                }
                fills
                    .observe(order.quantity, end.venue_filled, true)
                    .map_err(ExecutionError::new)?;
                terminal.insert(id.clone(), (end.at, String::new()));
                OrderState::Closed {
                    venue,
                    published: false,
                }
            } else if order.accepted {
                OrderState::Accepted(venue)
            } else {
                OrderState::Uncertain
            };
            identities.insert(
                index,
                Identity {
                    id: id.clone(),
                    venue: order.order_index,
                    quantity: order.quantity,
                    side: order.side,
                    at: None,
                    accepted: order.accepted,
                },
            );
            seeds.push(Seed {
                id,
                state,
                fills,
                side: order.side,
                quantity: order.quantity,
                cancel_pending: order.cancel != CancelState::None,
                key: order.key,
                ioc: order.time_in_force == TimeInForce::ImmediateOrCancel,
            });
        }
        let config = Config {
            policy: if orders.keys.len() > 1 {
                Policy::SweepByKey
            } else {
                Policy::SweepSingleKey
            },
            rearm: false,
            reconnect_ns: limits.reconnect.as_nanos() as u64,
            settle_ns: limits.settle.as_nanos() as u64,
        };
        let episode =
            RecoveryDriver::individual("Lighter", config, orders.position, seeds, Instant::now())?;
        Ok(Self {
            episode,
            identities,
            socket_orders: Vec::new(),
            socket_trades: Vec::new(),
            terminal,
            indexes: orders.indexes.clone(),
        })
    }

    pub(in crate::lighter) fn targets(&self, ids: &[InternalOrderId]) -> Vec<ClientIndex> {
        let mut indexes: Vec<_> = ids.iter().map(|id| self.indexes[id]).collect();
        indexes.sort_unstable();
        indexes
    }

    /// Retain updates even if the handshake or the next REST read fails.
    /// Subscription trade snapshots include executions from prior sessions.
    pub(in crate::lighter) fn observe(&mut self, mut message: Value, market: i64) {
        let kind = message["type"].as_str().unwrap_or_default();
        let (field, pending) = match kind {
            "update/account_orders" | "subscribed/account_orders" => {
                ("orders", &mut self.socket_orders)
            }
            "update/account_all_trades" => ("trades", &mut self.socket_trades),
            _ => return,
        };
        if let Some(rows) = message
            .get_mut(field)
            .and_then(|markets| markets.get_mut(market.to_string()))
            .and_then(Value::as_array_mut)
        {
            pending.append(rows);
        }
    }

    pub(in crate::lighter) fn reconcile(
        &mut self,
        orders: &mut LighterOrders,
        active: Option<Vec<Value>>,
        inactive: Option<Vec<Value>>,
        trades: Option<Vec<Value>>,
        now: Timestamp,
    ) -> Result<(Vec<VenueEvent>, Vec<Action>), ExecutionError> {
        let mut snapshot = Snapshot {
            book_empty: active.as_ref().map(Vec::is_empty),
            history_complete: inactive.is_some() && trades.is_some(),
            ..Default::default()
        };
        // Only REST can certify the current book and history coverage.
        let updates = std::mem::take(&mut self.socket_orders);
        for (current, rows) in [(true, active), (false, inactive), (false, Some(updates))] {
            for row in rows.into_iter().flatten() {
                if row["market_index"].as_i64() != Some(orders.units.market_index) {
                    return Err(ExecutionError::new("unexpected Lighter market in recovery"));
                }
                let Some(index) = row["client_order_index"]
                    .as_i64()
                    .filter(|i| self.identities.contains_key(i))
                else {
                    if current {
                        return Err(ExecutionError::new("unmanaged open Lighter order"));
                    }
                    continue;
                };
                let identity = self.identities.get_mut(&index).unwrap();
                let at = Stamp::from_us(row["transaction_time"].as_u64(), now);
                identity.bind(row["order_index"].as_i64(), at)?;
                let id = &identity.id;
                let amount = |field: &str| {
                    row[field]
                        .as_str()
                        .map(|s| orders.units.reported_quantity(s))
                        .transpose()
                        .map_err(fatal)
                };
                if amount("initial_base_amount")?.is_some_and(|n| n != identity.quantity) {
                    return Err(ExecutionError::new("inconsistent Lighter initial quantity"));
                }
                let cumulative = amount("filled_base_amount")?;
                if let Some(n) = cumulative {
                    snapshot.orders.push((id.clone(), Status::Reported(n)));
                }
                let venue = index.to_string().into();
                let status = row["status"].as_str().unwrap_or_default();
                let observation = match status {
                    "open" if current => Status::Open(venue),
                    "open" => Status::Accepted(venue),
                    "canceled-liquidation" => {
                        return Err(ExecutionError::new("Lighter liquidation during recovery"));
                    }
                    "filled" | "canceled" => Status::Closed(venue, cumulative),
                    "canceled-post-only"
                    | "canceled-margin-not-allowed"
                    | "canceled-invalid-balance"
                    | "canceled-position-not-allowed"
                    | "canceled-reduce-only"
                        if !identity.accepted =>
                    {
                        Status::Rejected
                    }
                    s if s.starts_with("canceled-") => Status::Closed(venue, cumulative),
                    _ => continue,
                };
                if status == "filled" && cumulative != Some(identity.quantity) {
                    return Err(ExecutionError::new("inconsistent Lighter filled quantity"));
                }
                if matches!(observation, Status::Closed(..) | Status::Rejected) {
                    self.terminal
                        .entry(id.clone())
                        .or_insert((at, status.to_owned()));
                }
                snapshot.orders.push((id.clone(), observation));
            }
        }
        let mut wire = HashMap::new();
        let account = orders.keys[0].context.account_index;
        for row in trades
            .into_iter()
            .flatten()
            .chain(self.socket_trades.drain(..))
        {
            if row["market_id"].as_i64() != Some(orders.units.market_index) {
                continue;
            }
            let trade_id = row["trade_id"]
                .as_i64()
                .ok_or_else(|| ExecutionError::new("missing Lighter trade ID"))?;
            let trade = trade_id.to_string();
            if orders.seen_trades.contains(&trade_id) && !self.episode.manager.tracks_trade(&trade)
            {
                continue;
            }
            let (side, client, venue) = match (
                row["bid_account_id"].as_i64() == Some(account),
                row["ask_account_id"].as_i64() == Some(account),
            ) {
                (true, false) => (Side::Buy, "bid_client_id", "bid_id"),
                (false, true) => (Side::Sell, "ask_client_id", "ask_id"),
                _ => return Err(ExecutionError::new("invalid Lighter trade ownership")),
            };
            let index = row[client]
                .as_i64()
                .ok_or_else(|| ExecutionError::new("missing Lighter client index"))?;
            let identity = self
                .identities
                .get_mut(&index)
                .filter(|o| o.side == side)
                .ok_or_else(|| ExecutionError::new("unattributed Lighter trade"))?;
            identity.bind(
                row[venue].as_i64(),
                Stamp::from_ms(row["timestamp"].as_u64(), now),
            )?;
            let quantity = orders
                .units
                .reported_quantity(row["size"].as_str().unwrap_or_default())
                .map_err(fatal)?;
            snapshot.fills.push(Fill {
                order: identity.id.clone(),
                venue: index.to_string().into(),
                trade: trade.clone(),
                quantity,
            });
            wire.entry(trade).or_insert(row);
        }
        let mut events = Vec::new();
        let mut sweeps = Vec::new();
        for action in self.episode.reply(Reply::Orders(snapshot))? {
            match action {
                Action::Accepted(id, _) => {
                    let index = self.indexes[&id];
                    let identity = self.identities.get_mut(&index).unwrap();
                    identity.accepted = true;
                    orders.acknowledge(index, identity.venue, identity.at.unwrap(), &mut events)?;
                }
                Action::Filled(fill) => orders.apply_trade(&wire[&fill.trade], now, &mut events)?,
                Action::Rejected(id) => {
                    let (at, status) = &self.terminal[&id];
                    orders.reject_order(self.indexes[&id], status, *at, &mut events)?;
                }
                Action::Expired(id) | Action::Cancel(id, CancelOutcome::Accepted) => {
                    let order = orders.remove(self.indexes[&id]);
                    let at = self.terminal[&id].0;
                    // A strategy cancel can arrive while the ledger awaits trades.
                    events.push(at.event(if order.cancel != CancelState::None {
                        OrderEvent::CancelAccepted {
                            timestamp: at.timestamp(),
                            internal_order_id: id,
                            transaction_hash: None,
                        }
                    } else {
                        OrderEvent::Expired {
                            timestamp: at.timestamp(),
                            internal_order_id: id,
                            transaction_hash: None,
                        }
                    }));
                }
                Action::Cancel(_, CancelOutcome::PendingFill) => {}
                Action::CancelMarket | Action::CancelByKey(_) => sweeps.push(action),
                _ => return Err(ExecutionError::new("unexpected Lighter recovery action")),
            }
        }
        Ok((events, sweeps))
    }
}
