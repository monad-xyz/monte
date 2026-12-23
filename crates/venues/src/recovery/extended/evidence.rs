//! Normalize wire evidence independently of the worker's emitted events.
//! A cumulative order report is a lower bound on the trades to recover.
//! Keep it across retries, including when history rolls off the REST page.
use super::*;
use std::collections::HashSet;

pub(super) struct Evidence {
    market: String,
    step: f64,
    kind: MarketKind,
    external: BTreeMap<String, Id>,
    venues: BTreeMap<u64, Id>,
    prior: HashSet<u64>,
    reported: BTreeMap<Id, u64>,
    history: BTreeMap<Id, WsOrder>,
    open: Vec<WsOrder>,
    socket: Vec<WsOrder>,
    trades: Vec<WsTrade>,
    pub position: i128,
}

impl Evidence {
    pub fn seed(
        tracker: &OrderTracker,
        market: &str,
        step: f64,
        start: f64,
        kind: MarketKind,
    ) -> (Self, Vec<Order>) {
        let mut evidence = Self {
            market: market.to_owned(),
            step,
            kind,
            external: BTreeMap::new(),
            venues: BTreeMap::new(),
            prior: tracker.prior_trades().clone(),
            reported: BTreeMap::new(),
            history: BTreeMap::new(),
            open: vec![],
            socket: vec![],
            trades: vec![],
            position: units(start + tracker.filled_net_qty, step),
        };
        let mut orders = vec![];
        for (id, external, order) in tracker.recovery_orders() {
            evidence.external.insert(external.to_owned(), id.clone());
            if let Some(venue) = order.venue_id {
                evidence.venues.insert(venue, id.clone());
            }
            orders.push(Order {
                id: id.clone(),
                side: order.side,
                quantity: evidence.qty(order.qty),
                filled: evidence.qty(order.filled_qty),
                state: if order.accepted {
                    OrderState::Accepted(
                        order
                            .venue_id
                            .expect("accepted without venue ID")
                            .to_string()
                            .into(),
                    )
                } else {
                    OrderState::Uncertain
                },
                cancel_pending: order.cancel_requested,
                key: 0,
                ioc: order.ioc,
            });
        }
        (evidence, orders)
    }

    pub fn qty(&self, value: f64) -> u64 {
        units(value, self.step)
            .try_into()
            .expect("negative order quantity")
    }

    pub fn position(&self, value: f64) -> i128 {
        units(value, self.step)
    }

    pub fn perp(&self) -> bool {
        self.kind == MarketKind::Perp
    }

    pub fn buffered(&self) -> bool {
        !self.socket.is_empty() || !self.trades.is_empty()
    }

    pub fn observe(&mut self, input: &Record, ledger: &Ledger) -> Result<(), &'static str> {
        let (orders, trades): (&[WsOrder], &[WsTrade]) = match input {
            Record::Open(open) => {
                self.open.clone_from(open);
                (open, &[])
            }
            Record::History(history) => (history, &[]),
            Record::Trades(trades) => (&[], trades),
            Record::Socket(orders, trades) => {
                self.socket.extend_from_slice(orders);
                (orders, trades)
            }
            _ => unreachable!(),
        };
        for msg in orders {
            if matches!(
                msg.status_reason.as_deref(),
                Some("NEGATIVE_EQUITY" | "ACCOUNT_LIQUIDATION")
            ) {
                return Err("account fault");
            }
            if msg.market != self.market {
                continue;
            }
            let Some(id) = self.external.get(&msg.external_id) else {
                continue;
            };
            if let Some(old) = self.venues.insert(msg.id, id.clone()) {
                assert_eq!(&old, id, "ambiguous Extended venue ID");
            }
            let quantity = if msg.status == "FILLED" {
                ledger.orders[id].quantity
            } else {
                self.qty(msg.filled_qty.as_deref().unwrap_or("0").parse().unwrap())
            };
            let target = self.reported.entry(id.clone()).or_default();
            *target = (*target).max(quantity);
            if matches!(input, Record::History(_)) {
                self.history.insert(id.clone(), msg.clone());
            }
        }
        for trade in trades {
            if matches!(
                trade.trade_type.as_str(),
                "LIQUIDATION" | "DELEVERAGE" | "FORCE_CLOSE"
            ) {
                return Err("account fault");
            }
            // Every buffered trade invalidates an in-flight position read or
            // re-arm, even if it contributes nothing to this market's fills.
            self.trades.push(trade.clone());
        }
        Ok(())
    }

    pub fn snapshot(&mut self, ledger: &Ledger) -> Snapshot {
        let mut read = Snapshot {
            book_empty: Some(self.open.is_empty()),
            ..Snapshot::default()
        };
        let mut projected = ledger.position;
        let mut totals: BTreeMap<_, _> = ledger
            .orders
            .iter()
            .map(|(id, o)| (id.clone(), o.filled))
            .collect();
        let mut fresh = BTreeSet::new();
        self.trades.sort_by_key(|trade| trade.id);
        for trade in std::mem::take(&mut self.trades) {
            if trade.market != self.market || self.prior.contains(&trade.id) {
                continue;
            }
            let id = trade
                .external_order_id
                .as_ref()
                .and_then(|ext| self.external.get(ext))
                .or_else(|| self.venues.get(&trade.order_id))
                .expect("unattributed Extended recovery trade");
            let order = &ledger.orders[id];
            let quantity = self.qty(trade.qty.parse().unwrap());
            let key = trade.id.to_string();
            assert!(matches!(
                (trade.side.as_str(), order.side),
                ("BUY", Side::Buy) | ("SELL", Side::Sell)
            ));
            if !ledger.seen.contains_key(&key) && fresh.insert(trade.id) {
                *totals.get_mut(id).unwrap() += quantity;
                projected += if order.side == Side::Buy {
                    i128::from(quantity)
                } else {
                    -i128::from(quantity)
                };
            }
            read.fills.push(Fill {
                order: id.clone(),
                venue: trade.order_id.to_string().into(),
                trade: key,
                quantity,
            });
        }
        // Spot recovery has no independent position endpoint.
        read.position = (!self.perp()).then_some(projected);
        read.history_complete = self.reported.iter().all(|(id, qty)| totals[id] >= *qty);
        if !read.history_complete {
            return read;
        }
        for msg in self
            .open
            .iter()
            .chain(self.history.values())
            .chain(&self.socket)
        {
            if msg.market != self.market {
                continue;
            }
            let Some(id) = self.external.get(&msg.external_id) else {
                continue;
            };
            let venue = msg.id.to_string().into();
            let status = match msg.status.as_str() {
                "NEW" | "PARTIALLY_FILLED" | "UNTRIGGERED" => Status::Open(venue),
                "REJECTED" => Status::Rejected,
                "CANCELLED" if msg.status_reason.as_deref() == Some("POST_ONLY_FAILED") => {
                    Status::Rejected
                }
                "FILLED" => Status::Closed(venue, ledger.orders[id].quantity),
                "CANCELLED" | "EXPIRED" => {
                    let total = msg
                        .filled_qty
                        .as_deref()
                        .map(|raw| self.qty(raw.parse().unwrap()))
                        .unwrap_or(totals[id]);
                    Status::Closed(venue, total)
                }
                status => panic!("unmapped Extended status {status}"),
            };
            read.orders.insert(id.clone(), status);
        }
        self.history.clear();
        self.socket.clear();
        read
    }
}

fn units(value: f64, step: f64) -> i128 {
    let scaled = value / step;
    assert!(
        scaled.is_finite() && (scaled - scaled.round()).abs() < 1e-6,
        "off-grid Extended quantity {value}"
    );
    scaled.round() as i128
}
