//! Translate Travix evidence into ledger observations. Keep wire records for
//! fees and timestamps, and publish only the actions from a validated batch.
use super::*;
use crate::recovery::{
    Action, CancelOutcome, Fill, Order, OrderState, Reply, Snapshot, Status,
    keep::{KeepRecovery, size, units},
};
use tokio::time::Instant;

pub(in crate::travix) struct Recovery {
    pub(in crate::travix) episode: KeepRecovery,
    step: f64,
    reports: Vec<(InternalOrderId, Status)>,
    history: Vec<WsOrderUpdate>,
    timestamps: HashMap<InternalOrderId, u64>,
}

impl Recovery {
    pub(in crate::travix) fn start(
        orders: &TravixOrders,
        deadline: Instant,
    ) -> Result<Self, ExecutionError> {
        let step = orders.units.quantity_step.value();
        let mut seeds = Vec::new();
        for order in orders.active.values().chain(
            orders
                .settled_orders
                .values()
                .filter(|o| o.needs_accounting()),
        ) {
            let state = if order.closed || order.accepted {
                let venue = order
                    .venue_order_id
                    .clone()
                    .ok_or_else(|| ExecutionError::new("missing Travix venue ID"))?
                    .into();
                if order.closed {
                    OrderState::Closed {
                        venue,
                        published: !orders.active.contains_key(&order.internal_order_id),
                    }
                } else {
                    OrderState::Accepted(venue)
                }
            } else {
                OrderState::Uncertain
            };
            seeds.push(Order {
                id: order.internal_order_id.clone(),
                side: order.side,
                quantity: size(order.quantity, step)?,
                fills: order.fills,
                state,
                cancel_pending: order.cancel_requested,
                key: 0,
                ioc: order.ioc,
            });
        }
        let mut episode = KeepRecovery::start(
            "Travix",
            units(orders.expected_position, step)?,
            seeds,
            deadline,
            false,
        )?;
        // The settlement budget starts with the first authenticated socket.
        episode.reply(Reply::Connected)?;
        Ok(Self {
            episode,
            step,
            reports: Vec::new(),
            history: Vec::new(),
            timestamps: HashMap::new(),
        })
    }

    // Remember identity even if a later HTTP read fails. Only the returned
    // snapshot can establish that an order is currently resting.
    pub(in crate::travix) fn open(
        &mut self,
        orders: &mut TravixOrders,
        open: &[OpenOrderRecord],
    ) -> Result<Snapshot, ExecutionError> {
        let mut snapshot = Snapshot {
            book_empty: Some(open.is_empty()),
            history_complete: true,
            ..Default::default()
        };
        for row in open {
            let venue = row.order_id_str();
            if (!row.pair_name.is_empty()
                && !row.pair_name.eq_ignore_ascii_case(&orders.venue_symbol))
                || row
                    .contract_pair_id
                    .is_some_and(|pid| pid != orders.pair_id)
            {
                return Err(ExecutionError::new(
                    "unexpected Travix market in open orders",
                ));
            }
            let order = orders
                .bind(&venue, row.client_order_id.as_deref())?
                .ok_or_else(|| {
                    ExecutionError::new(format!(
                        "Travix recovery found unmanaged open order {venue}"
                    ))
                })?;
            let id = order.internal_order_id.clone();
            if let Some(raw) = &row.filled_quantity {
                let qty = size(parse_quantity(raw)?, self.step)?;
                order
                    .fills
                    .observe(size(order.quantity, self.step)?, qty, false)
                    .map_err(ExecutionError::new)?;
            }
            if !self.episode.manager.tracks_order(&id) {
                snapshot.book_empty = None;
                continue;
            }
            self.reports
                .push((id.clone(), Status::Reported(order.fills.reported())));
            self.reports
                .push((id.clone(), Status::Accepted(venue.clone().into())));
            snapshot.orders.push((id, Status::Open(venue.into())));
        }
        Ok(snapshot)
    }

    // Only an unbound observation needs history before the first ledger
    // pass. A client ID on either feed can identify all rows for that order.
    pub(in crate::travix) fn needs_identity(
        &self,
        orders: &TravixOrders,
        trades: &[UserTradeRecord],
        updates: &[WsOrderUpdate],
    ) -> bool {
        if !orders.has_unresolved_submit() {
            return false;
        }
        let known = |venue: &str| {
            orders.by_venue_id.contains_key(venue) || orders.settled_orders.contains_key(venue)
        };
        let mut unbound = HashSet::new();
        let mut identified = HashSet::new();
        let mut consider = |venue: String, client: Option<&str>| {
            if client.is_some_and(|id| !id.is_empty()) {
                identified.insert(venue);
            } else if !known(&venue) {
                unbound.insert(venue);
            }
        };
        for trade in trades {
            if !orders.seen_trade_ids.contains(&trade.trade_id_str())
                && (trade.pair_name.is_empty()
                    || trade.pair_name.eq_ignore_ascii_case(&orders.venue_symbol))
            {
                consider(trade.order_id_str(), trade.client_order_id.as_deref());
            }
        }
        for row in updates {
            if orders.matches_market(row) {
                consider(row.order_id_str(), row.client_order_id.as_deref());
            }
        }
        for row in &self.history {
            if orders.matches_market(row)
                && row
                    .client_order_id
                    .as_ref()
                    .is_some_and(|id| !id.is_empty())
            {
                identified.insert(row.order_id_str());
            }
        }
        !unbound.is_subset(&identified)
    }

    pub(in crate::travix) fn needs_history(
        &self,
        open: &[OpenOrderRecord],
        orders: &TravixOrders,
    ) -> bool {
        let resting: HashSet<_> = open.iter().map(OpenOrderRecord::order_id_str).collect();
        orders.active.values().any(|order| {
            order.fills.total().is_none()
                && order
                    .venue_order_id
                    .as_ref()
                    .is_none_or(|id| !resting.contains(id))
        }) || orders
            .settled_orders
            .values()
            .any(|order| order.closed && order.fills.total().is_none())
    }

    pub(in crate::travix) fn remember_history(&mut self, rows: Vec<WsOrderUpdate>) {
        self.history.extend(rows);
    }

    pub(in crate::travix) fn report(
        &mut self,
        orders: &mut TravixOrders,
        update: &WsOrderUpdate,
        history: bool,
    ) -> Result<(), ExecutionError> {
        if !orders.matches_market(update) {
            return Ok(());
        }
        let venue = update.order_id_str();
        let status = update.normalized_status();
        let Some(order) = orders.bind(&venue, update.client_order_id.as_deref())? else {
            // REST history includes previous sessions. A fresh private fill
            // notification must always be attributable.
            if !history
                && matches!(
                    status,
                    Some(OrderStatusCode::Filled | OrderStatusCode::Partial)
                )
            {
                return Err(ExecutionError::new("Travix reported fill on unknown order"));
            }
            return Ok(());
        };
        let id = order.internal_order_id.clone();
        // Fill evidence also constrains previously settled session orders
        // and reports whose status cannot be translated into a ledger action.
        order.observe_fills(update, self.step)?;
        if !self.episode.manager.tracks_order(&id) {
            return Ok(());
        }
        self.reports
            .push((id.clone(), Status::Reported(order.fills.reported())));
        let Some(status) = status else { return Ok(()) };
        let qty = update.filled_qty()?;
        let status = match status {
            OrderStatusCode::Pending | OrderStatusCode::Partial => {
                if status == OrderStatusCode::Partial && qty.is_none_or(|v| v == 0.0) {
                    return Err(ExecutionError::new(
                        "Travix partial report missing cumulative size",
                    ));
                }
                Status::Accepted(venue.into())
            }
            OrderStatusCode::Filled | OrderStatusCode::Canceled => {
                Status::Closed(venue.into(), order.fills.total())
            }
        };
        if let Some(ts) = update.updated_at_ms().or_else(|| update.created_at_ms()) {
            if matches!(status, Status::Closed(..)) {
                self.timestamps.insert(id.clone(), ts);
            } else {
                self.timestamps.entry(id.clone()).or_insert(ts);
            }
        }
        self.reports.push((id, status));
        Ok(())
    }

    pub(in crate::travix) fn reconcile(
        &mut self,
        orders: &mut TravixOrders,
        mut snapshot: Snapshot,
        trades: &[UserTradeRecord],
        updates: &mut Vec<WsOrderUpdate>,
        now: Timestamp,
    ) -> Result<Vec<VenueEvent>, ExecutionError> {
        // A trade may be the only link between a buffered report and an
        // uncertain submission. Resolve those IDs before interpreting status.
        let trades = orders.sorted_trades(trades);
        for trade in &trades {
            if !orders.seen_trade_ids.contains(&trade.trade_id_str())
                && trade.client_order_id.is_some()
            {
                orders.bind(&trade.order_id_str(), trade.client_order_id.as_deref())?;
            }
        }
        // Either feed can supply the client ID missing from the other.
        // Stage bindings first so the outcome is independent of row order.
        for row in self.history.iter().chain(updates.iter()) {
            if orders.matches_market(row) && row.client_order_id.is_some() {
                orders.bind(&row.order_id_str(), row.client_order_id.as_deref())?;
            }
        }
        for row in std::mem::take(&mut self.history) {
            self.report(orders, &row, true)?;
        }
        for update in updates.drain(..) {
            self.report(orders, &update, false)?;
        }
        snapshot.orders.append(&mut self.reports);
        let mut wire = HashMap::new();
        for trade in trades {
            let key = trade.trade_id_str();
            let seen = orders.seen_trade_ids.contains(&key);
            if seen && !self.episode.manager.tracks_trade(&key) {
                continue;
            }
            let venue = trade.order_id_str();
            let order = orders
                .bind(&venue, trade.client_order_id.as_deref())?
                .ok_or_else(|| {
                    ExecutionError::new(format!(
                        "Travix fill {key} belongs to unknown order {venue}"
                    ))
                })?;
            let id = order.internal_order_id.clone();
            let qty = parse_quantity(&trade.quantity)?;
            if key.is_empty() {
                return Err(ExecutionError::new("missing Travix trade ID"));
            }
            snapshot.fills.push(Fill {
                order: id.clone(),
                trade: key.clone(),
                venue: venue.into(),
                quantity: size(qty, self.step)?,
            });
            if !seen {
                wire.entry(key).or_insert(trade);
            }
        }
        let actions = self.episode.reply(Reply::Orders(snapshot))?;
        self.publish(orders, actions, wire, now)
    }

    pub(in crate::travix) fn position(&mut self, value: f64) -> Result<(), ExecutionError> {
        self.episode
            .reply(Reply::Position(units(value, self.step)?))?;
        Ok(())
    }

    pub(in crate::travix) fn drain(
        &mut self,
        orders: &mut TravixOrders,
        now: Timestamp,
    ) -> Result<Vec<VenueEvent>, ExecutionError> {
        let actions = self.episode.reply(Reply::Drained)?;
        self.publish(orders, actions, HashMap::new(), now)
    }

    fn publish(
        &self,
        orders: &mut TravixOrders,
        actions: Vec<Action>,
        wire: HashMap<String, &UserTradeRecord>,
        now: Timestamp,
    ) -> Result<Vec<VenueEvent>, ExecutionError> {
        let mut events = Vec::new();
        let mut actions = actions.into_iter().peekable();
        while let Some(action) = actions.next() {
            let id = match &action {
                Action::Filled(fill) => {
                    let trade = wire
                        .get(&fill.trade)
                        .ok_or_else(|| ExecutionError::new("missing Travix trade"))?;
                    events.extend(orders.apply_trades(std::slice::from_ref(*trade), now)?);
                    continue;
                }
                Action::Accepted(id, _) | Action::Expired(id) | Action::Cancel(id, _) => id.clone(),
                _ => {
                    return Err(ExecutionError::new(format!(
                        "unexpected Travix action: {action:?}"
                    )));
                }
            };
            let inferred = match (&action, actions.peek()) {
                (Action::Accepted(..), Some(Action::Filled(fill))) if fill.order == id => {
                    wire.get(&fill.trade).and_then(|t| t.created_at_ms())
                }
                _ => None,
            };
            let stamp = Stamp::from_ms(inferred.or_else(|| self.timestamps.get(&id).copied()), now);
            let timestamp = stamp.timestamp();
            let transaction_hash = None;
            let event = match action {
                Action::Accepted(internal_order_id, venue_order_id) => {
                    orders
                        .active
                        .get_mut(&id)
                        .ok_or_else(|| ExecutionError::new("missing Travix acceptance"))?
                        .accepted = true;
                    OrderEvent::Accepted {
                        timestamp,
                        internal_order_id,
                        venue_order_id,
                        transaction_hash,
                    }
                }
                Action::Cancel(
                    _,
                    outcome @ (CancelOutcome::Retryable | CancelOutcome::PendingFill),
                ) => {
                    let reason = if outcome == CancelOutcome::PendingFill {
                        RejectReason::OrderAlreadyFilled
                    } else {
                        RejectReason::NotSent("order still open after reconnect".into())
                    };
                    events.extend(orders.on_cancel_reject(&id, reason, now));
                    continue;
                }
                Action::Expired(_) | Action::Cancel(_, CancelOutcome::Accepted) => {
                    if let Some(order) = orders.active.get_mut(&id) {
                        order.closed = true;
                    }
                    orders.remove_order(&id);
                    if matches!(action, Action::Expired(_)) {
                        OrderEvent::Expired {
                            timestamp,
                            internal_order_id: id,
                            transaction_hash,
                        }
                    } else {
                        OrderEvent::CancelAccepted {
                            timestamp,
                            internal_order_id: id,
                            transaction_hash,
                        }
                    }
                }
                _ => unreachable!(),
            };
            events.push(stamp.event(event));
        }
        Ok(events)
    }
}
