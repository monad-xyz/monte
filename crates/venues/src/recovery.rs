//! One recovery episode for one instrument, isolated from live dispatch.
//!
//! The adapter normalizes quantities into integer size units, resolves client
//! IDs, scopes history to the session and retains the wire data for each fill.
//! It executes actions in order. A sweep is an attempt, never proof of closure.
//! Keep driving the monotonic clock even if a network request hangs. Request
//! numbers are local to this episode. Discard its callbacks when it ends.
//!
//! The worker owns backoff, protocol heartbeats and any periodic dead-man
//! refresh. Report protection loss independently of reads. Arm is the final
//! re-arm before draining queued commands. Only Resume allows trading.
//!
//! Deliberately test-only until adapters can shadow these decisions.

use monte_core::{InternalOrderId as Id, Side, Timestamp, VenueOrderId};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Policy {
    // Extended and Travix can keep resting orders after reconciliation.
    Keep,
    // Hyperliquid cancels again if a late order surfaces.
    SweepMarket,
    // Lighter with one key sweeps the market without a separate position budget.
    SweepSingleKey,
    // Lighter with split keys must target only pre-disconnect resting orders.
    SweepByKey,
    // Keep resting orders only after comparing finalized account slots.
    Kuru2,
}

impl Policy {
    fn keeps_resting(self) -> bool {
        matches!(self, Self::Keep | Self::Kuru2)
    }
}

#[derive(Debug)]
struct Config {
    policy: Policy,
    rearm: bool,
    reconnect_ns: Timestamp,
    settle_ns: Timestamp,
}

#[derive(Debug)]
struct Order {
    id: Id,
    side: Side,
    quantity: u64,
    filled: u64,
    placement: Placement,
    cancel_pending: bool,
    key: usize,
    ioc: bool,
}

#[derive(Debug)]
enum Placement {
    Queued,
    Uncertain,
    Accepted(VenueOrderId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Fill {
    order: Id,
    venue: VenueOrderId,
    // Stable within the instrument, including across REST and socket replay.
    trade: String,
    quantity: u64,
}

#[derive(Debug)]
enum Status {
    Open(VenueOrderId),
    // Authoritative terminal evidence, with the final cumulative fill size.
    Closed(VenueOrderId, u64),
    // Definitive non-placement. Never synthesized from an empty read.
    Rejected,
}

#[derive(Default, Debug)]
struct Snapshot {
    orders: BTreeMap<Id, Status>,
    fills: Vec<Fill>,
    // False for incomplete pagination or unresolved attribution (including
    // identical modifies). Net position alone cannot verify fill history.
    history_complete: bool,
    position: Option<i128>,
    // Fresh final read, after settlement. None means unavailable.
    book_empty: Option<bool>,
}

enum Input<'a> {
    Tick,
    Lost,
    Submit(Id),
    Cancel(Id),
    Shutdown,
    // Stream fills can arrive while a snapshot or re-arm is in flight.
    Trade(Fill),
    // A buffered order update invalidates the last open-orders read.
    // The adapter includes its evidence in the next reconciliation.
    AccountChanged,
    // A delayed acknowledgment is weaker than a fresh open-orders read.
    Acknowledged(Id, VenueOrderId),
    // An unexpected resting order on the managed market, distinct from
    // a delayed acceptance. Only market-wide sweeps may target it.
    UnexpectedOpen(VenueOrderId),
    ProtectionLost,
    Reply(u64, Reply<'a>),
}

enum Reply<'a> {
    Connected,
    Snapshot(Snapshot),
    Kuru2(&'a kuru2::Read<'a>),
    Armed,
    Drained,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Connect,
    Read,
    Arm,
    Drain,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Request(u64, Step),
    // Adapter refreshes nonces and sends in key order, batching as required.
    CancelByKey(BTreeMap<usize, Vec<Id>>),
    CancelMarket,
    // Close the signing gate and run the existing finalized Relay sweep once.
    StartKuru2Sweep,
    CancelVenueOrder(VenueOrderId),
    RefuseSubmit(Id),
    RefuseCancel(Id),
    CoverCancel(Id),
    Accepted(Id, VenueOrderId),
    Rejected(Id),
    Filled(Fill),
    Cancel(Id, CancelOutcome),
    Expired(Id),
    Resume,
    ShutdownComplete,
    Stop(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CancelOutcome {
    Accepted,
    // Confirmed resting. OrderManager must allow another cancel.
    Retryable,
    // Fully executed, but the corresponding trades have not all arrived.
    PendingFill,
}

// Keep both directions for the entire replay window, including closed orders.
#[derive(Default)]
struct Bindings {
    owners: BTreeMap<VenueOrderId, Id>,
    venues: BTreeMap<Id, VenueOrderId>,
}

impl Bindings {
    fn bind(&mut self, id: &Id, venue: &VenueOrderId) -> Result<(), &'static str> {
        if self.owners.get(venue).is_some_and(|owner| owner != id) {
            return Err("ambiguous venue order ID");
        }
        if let Some(old) = self.venues.get(id) {
            return if old == venue {
                Ok(())
            } else {
                Err("conflicting venue order ID")
            };
        }
        self.owners.insert(venue.clone(), id.clone());
        self.venues.insert(id.clone(), venue.clone());
        Ok(())
    }
}

struct RecoveryManager {
    config: Config,
    orders: BTreeMap<Id, Order>,
    seen: BTreeMap<String, Fill>,
    // Terminal status may arrive several polls before the corresponding trades.
    final_sizes: BTreeMap<Id, u64>,
    bindings: Bindings,
    position: i128,
    reconnect_deadline: Timestamp,
    settle_deadline: Option<Timestamp>,
    position_deadline: Option<Timestamp>,
    pending: Option<Step>,
    sequence: u64,
    shutdown: bool,
    done: bool,
}

impl RecoveryManager {
    /// Position and order totals already include the supplied prior fills.
    /// Seed the entire replay window, even trades on already closed orders.
    fn start(
        config: Config,
        now: Timestamp,
        position: i128,
        orders: Vec<Order>,
        prior: Vec<Fill>,
    ) -> (Self, Vec<Action>) {
        let mut manager = Self {
            reconnect_deadline: now.saturating_add(config.reconnect_ns),
            config,
            orders: BTreeMap::new(),
            seen: BTreeMap::new(),
            final_sizes: BTreeMap::new(),
            bindings: Bindings::default(),
            position,
            settle_deadline: None,
            position_deadline: None,
            pending: None,
            sequence: 0,
            shutdown: false,
            done: false,
        };
        let mut actions = vec![];
        if let Err(why) = manager.seed(&orders, prior) {
            // Even a failure on the first trade must cover the entire input.
            manager.done = true;
            manager.sweep_from(orders.iter(), &mut actions);
            actions.push(Action::Stop(why));
            return (manager, actions);
        }
        for order in orders {
            if matches!(order.placement, Placement::Queued) {
                actions.push(Action::RefuseSubmit(order.id));
            } else {
                manager.orders.insert(order.id.clone(), order);
            }
        }
        manager.request(Step::Connect, &mut actions);
        (manager, actions)
    }

    fn seed(&mut self, orders: &[Order], prior: Vec<Fill>) -> Result<(), &'static str> {
        for fill in prior {
            self.bindings.bind(&fill.order, &fill.venue)?;
            if let Some(old) = self.seen.insert(fill.trade.clone(), fill.clone())
                && old != fill
            {
                return Err("conflicting prior fill");
            }
        }
        let mut ids = BTreeSet::new();
        for order in orders {
            if !ids.insert(&order.id) || order.quantity <= order.filled {
                return Err("invalid recovery order");
            }
            if let Placement::Accepted(venue) = &order.placement {
                self.bindings.bind(&order.id, venue)?;
            }
        }
        Ok(())
    }

    fn request(&mut self, step: Step, out: &mut Vec<Action>) {
        self.sequence += 1;
        self.pending = Some(step);
        out.push(Action::Request(self.sequence, step));
    }

    fn sweep(&self, out: &mut Vec<Action>) {
        self.sweep_from(self.orders.values(), out);
    }

    fn sweep_from<'a>(&self, orders: impl Iterator<Item = &'a Order>, out: &mut Vec<Action>) {
        if self.config.policy == Policy::Kuru2 {
            if !self.shutdown {
                out.push(Action::StartKuru2Sweep);
            }
            return;
        }
        if self.config.policy == Policy::SweepByKey {
            let mut targets = BTreeMap::<usize, Vec<Id>>::new();
            for order in orders.filter(|o| !o.ioc && !matches!(o.placement, Placement::Queued)) {
                targets.entry(order.key).or_default().push(order.id.clone());
            }
            for ids in targets.values_mut() {
                ids.sort();
                ids.dedup();
            }
            if !targets.is_empty() {
                out.push(Action::CancelByKey(targets));
            }
        } else {
            out.push(Action::CancelMarket);
        }
    }

    fn stop(&mut self, why: &'static str, out: &mut Vec<Action>) {
        self.done = true;
        self.sweep(out);
        out.push(Action::Stop(why));
    }

    fn apply(&mut self, now: Timestamp, input: Input) -> Vec<Action> {
        let mut out = vec![];
        if self.done {
            return out;
        }
        let mut deadline = self
            .position_deadline
            .or(self.settle_deadline)
            .unwrap_or(self.reconnect_deadline);
        if self.pending == Some(Step::Connect) {
            deadline = deadline.min(self.reconnect_deadline);
        }
        // Hyperliquid processes the last settlement poll before checking
        // expiry. Only a current snapshot can earn the fresh position budget.
        let final_poll = now == deadline
            && self.config.policy == Policy::SweepMarket
            && self.position_deadline.is_none()
            && self.pending == Some(Step::Read)
            && self.settle_deadline == Some(deadline)
            && matches!(&input, Input::Reply(token, Reply::Snapshot(_)) if *token == self.sequence);
        if now >= deadline && !final_poll {
            self.stop("recovery deadline exceeded", &mut out);
            return out;
        }
        match input {
            Input::Tick => {}
            Input::AccountChanged => {
                if self.pending != Some(Step::Connect) {
                    self.request(Step::Read, &mut out);
                }
            }
            Input::Submit(id) => out.push(Action::RefuseSubmit(id)),
            Input::Cancel(id) => {
                if let Some(order) = self.orders.get_mut(&id)
                    && (!self.config.policy.keeps_resting() || self.shutdown)
                    && !self.final_sizes.contains_key(&id)
                    && !order.cancel_pending
                {
                    order.cancel_pending = true;
                    out.push(Action::CoverCancel(id));
                } else {
                    out.push(Action::RefuseCancel(id));
                }
            }
            Input::Shutdown if !self.shutdown => {
                self.sweep(&mut out);
                self.shutdown = true;
                self.request(Step::Read, &mut out);
            }
            Input::Shutdown => {}
            Input::Lost => {
                if now >= self.reconnect_deadline {
                    self.stop("reconnect deadline exceeded", &mut out);
                } else {
                    self.request(Step::Connect, &mut out);
                }
            }
            Input::UnexpectedOpen(venue) => {
                if matches!(
                    self.config.policy,
                    Policy::SweepMarket | Policy::SweepSingleKey
                ) {
                    out.push(Action::CancelVenueOrder(venue));
                    if self.pending != Some(Step::Connect) {
                        self.request(Step::Read, &mut out);
                    }
                } else {
                    self.stop("unmanaged open order", &mut out);
                }
            }
            Input::ProtectionLost => self.stop("cancellation protection lost", &mut out),
            Input::Acknowledged(id, venue) => {
                if let Some(order) = self.orders.get_mut(&id)
                    && let Err(why) = Self::accept(&mut self.bindings, order, &venue, &mut out)
                {
                    self.stop(why, &mut out);
                }
            }
            Input::Trade(fill) => match self.fill(fill, &mut out) {
                Err(why) => self.stop(why, &mut out),
                Ok(true) if self.pending != Some(Step::Connect) => {
                    self.request(Step::Read, &mut out)
                }
                _ => {}
            },
            Input::Reply(token, reply) if token == self.sequence => {
                let step = self.pending.take().unwrap();
                match (step, reply) {
                    (Step::Connect, Reply::Connected) => {
                        self.settle_deadline
                            .get_or_insert(now.saturating_add(self.config.settle_ns));
                        if !self.config.policy.keeps_resting() || self.shutdown {
                            self.sweep(&mut out);
                        }
                        self.request(Step::Read, &mut out);
                    }
                    (Step::Read, reply @ (Reply::Snapshot(_) | Reply::Kuru2(_))) => {
                        if let Err(why) = self.reconcile(now, reply, &mut out) {
                            self.stop(why, &mut out);
                        }
                    }
                    (Step::Arm, Reply::Armed) => self.request(Step::Drain, &mut out),
                    (Step::Drain, Reply::Drained) => {
                        // Only confirmed resting orders survive settlement. A
                        // newer update during re-arm or drain supersedes this token.
                        for order in self.orders.values_mut() {
                            if std::mem::take(&mut order.cancel_pending) {
                                out.push(Action::Cancel(
                                    order.id.clone(),
                                    CancelOutcome::Retryable,
                                ));
                            }
                        }
                        self.done = true;
                        out.push(Action::Resume);
                    }
                    (Step::Arm, Reply::Failed) => self.stop("protection re-arm failed", &mut out),
                    (Step::Read, Reply::Failed) if self.config.policy == Policy::SweepMarket => {
                        // A late placement can miss the initial sweep even if
                        // history stays unavailable for the entire retry window.
                        self.sweep(&mut out);
                        self.request(Step::Read, &mut out);
                    }
                    (_, Reply::Failed) => self.request(step, &mut out),
                    _ => self.stop("unexpected recovery reply", &mut out),
                }
            }
            Input::Reply(..) => {} // Superseded operation.
        }
        out
    }

    fn accept(
        bindings: &mut Bindings,
        order: &mut Order,
        venue: &VenueOrderId,
        out: &mut Vec<Action>,
    ) -> Result<(), &'static str> {
        match &order.placement {
            Placement::Accepted(old) if old == venue => {}
            Placement::Uncertain => {
                bindings.bind(&order.id, venue)?;
                order.placement = Placement::Accepted(venue.clone());
                out.push(Action::Accepted(order.id.clone(), venue.clone()));
            }
            _ => return Err("conflicting venue order ID"),
        }
        Ok(())
    }

    fn fill(&mut self, fill: Fill, out: &mut Vec<Action>) -> Result<bool, &'static str> {
        if let Some(old) = self.seen.get(&fill.trade) {
            return if old == &fill {
                Ok(false)
            } else {
                Err("conflicting trade ID")
            };
        }
        let order = self
            .orders
            .get_mut(&fill.order)
            .ok_or("unattributed fill")?;
        let limit = self
            .final_sizes
            .get(&fill.order)
            .copied()
            .unwrap_or(order.quantity);
        if fill.quantity == 0 || fill.quantity > limit - order.filled {
            return Err("invalid fill quantity");
        }
        Self::accept(&mut self.bindings, order, &fill.venue, out)?;
        let delta = i128::from(fill.quantity);
        self.position = self
            .position
            .checked_add(match order.side {
                Side::Buy => delta,
                Side::Sell => -delta,
            })
            .ok_or("position overflow")?;
        order.filled += fill.quantity;
        if order.filled == order.quantity {
            self.orders.remove(&fill.order);
        }
        self.seen.insert(fill.trade.clone(), fill.clone());
        out.push(Action::Filled(fill));
        Ok(true)
    }

    // A full fill removes its order. Validate the entire batch before that
    // can hide a conflicting rejection, terminal quantity or venue ID.
    fn validate_snapshot(&mut self, snapshot: &Snapshot) -> Result<(), &'static str> {
        let mut trades = BTreeMap::new();
        let mut totals = BTreeMap::new();
        for fill in &snapshot.fills {
            if let Some(old) = self
                .seen
                .get(&fill.trade)
                .or_else(|| trades.insert(&fill.trade, fill))
            {
                if old != fill {
                    return Err("conflicting trade ID");
                }
                continue;
            }
            let order = self.orders.get(&fill.order).ok_or("unattributed fill")?;
            self.bindings.bind(&fill.order, &fill.venue)?;
            let total = totals.entry(&fill.order).or_insert(order.filled);
            let limit = self
                .final_sizes
                .get(&fill.order)
                .copied()
                .unwrap_or(order.quantity);
            if fill.quantity == 0 || fill.quantity > limit - *total {
                return Err("invalid fill quantity");
            }
            *total += fill.quantity;
        }
        for (id, status) in &snapshot.orders {
            if matches!(status, Status::Rejected) && self.bindings.venues.contains_key(id) {
                return Err("rejection after acceptance");
            }
            let Some(order) = self.orders.get(id) else {
                if let Status::Open(venue) = status
                    && self.bindings.owners.get(venue) != Some(id)
                {
                    return Err("unmanaged open order");
                }
                continue;
            };
            match status {
                Status::Open(venue) => self.bindings.bind(id, venue)?,
                Status::Closed(venue, total) => {
                    self.bindings.bind(id, venue)?;
                    if *total > order.quantity
                        || *total < totals.get(id).copied().unwrap_or(order.filled)
                        || self
                            .final_sizes
                            .insert(id.clone(), *total)
                            .is_some_and(|old| old != *total)
                    {
                        return Err("inconsistent terminal quantity");
                    }
                }
                Status::Rejected => {}
            }
        }
        Ok(())
    }

    fn reconcile(
        &mut self,
        now: Timestamp,
        reply: Reply,
        out: &mut Vec<Action>,
    ) -> Result<(), &'static str> {
        // Validate against this episode only after checking the request token.
        let snapshot = match (self.config.policy, reply) {
            (Policy::Kuru2, Reply::Kuru2(read)) => {
                let Some(snapshot) = read.snapshot(self)? else {
                    self.request(Step::Read, out);
                    return Ok(());
                };
                snapshot
            }
            (Policy::Kuru2, _) => return Err("missing finalized KURU2 evidence"),
            (_, Reply::Snapshot(snapshot)) => snapshot,
            _ => return Err("unexpected recovery evidence"),
        };
        self.validate_snapshot(&snapshot)?;
        for fill in snapshot.fills {
            self.fill(fill, out)?;
        }
        let keep = self.config.policy.keeps_resting() && !self.shutdown;
        let mut confirmed = BTreeSet::new();
        let mut stale_open = false;
        for (id, status) in snapshot.orders {
            let Some(order) = self.orders.get_mut(&id) else {
                // Ownership was validated above. A fill can overtake
                // the earlier open-orders read, requiring a fresh snapshot.
                stale_open |= matches!(status, Status::Open(_));
                continue;
            };
            match status {
                Status::Open(venue) => {
                    Self::accept(&mut self.bindings, order, &venue, out)?;
                    if self.final_sizes.contains_key(&id) {
                        stale_open = true;
                    } else if keep && !order.ioc {
                        confirmed.insert(id.clone());
                    }
                }
                Status::Closed(venue, _) => {
                    Self::accept(&mut self.bindings, order, &venue, out)?;
                }
                Status::Rejected => {
                    self.orders.remove(&id);
                    out.push(Action::Rejected(id));
                }
            }
        }
        self.final_sizes.retain(|id, total| {
            let Some(order) = self.orders.get_mut(id) else {
                return false;
            };
            if order.filled != *total {
                if *total == order.quantity && std::mem::take(&mut order.cancel_pending) {
                    out.push(Action::Cancel(id.clone(), CancelOutcome::PendingFill));
                }
                return true;
            }
            out.push(if order.cancel_pending {
                Action::Cancel(id.clone(), CancelOutcome::Accepted)
            } else {
                Action::Expired(id.clone())
            });
            self.orders.remove(id);
            false
        });
        let settled =
            !stale_open && self.orders.len() == confirmed.len() && snapshot.history_complete;
        if !settled && self.settle_deadline == Some(now) && self.position_deadline.is_none() {
            return Err("recovery deadline exceeded");
        }
        if settled && self.config.policy == Policy::SweepMarket {
            // Hyperliquid gives the final position check its own retry budget.
            self.position_deadline
                .get_or_insert(now.saturating_add(self.config.settle_ns));
        }
        let book_verified = if keep {
            snapshot.book_empty == Some(self.orders.is_empty())
        } else {
            snapshot.book_empty == Some(true)
        };
        if !settled || !book_verified || snapshot.position != Some(self.position) {
            let missing_history =
                self.config.policy == Policy::SweepMarket && !snapshot.history_complete;
            if !keep
                && (missing_history
                    || !self.orders.is_empty()
                    || snapshot.book_empty == Some(false))
            {
                self.sweep(out);
            }
            self.request(Step::Read, out);
        } else if self.shutdown {
            self.done = true;
            out.push(Action::ShutdownComplete);
        } else if self.config.rearm {
            self.request(Step::Arm, out);
        } else {
            self.request(Step::Drain, out);
        }
        Ok(())
    }
}

pub(crate) mod kuru2;
pub(crate) mod replay;

#[cfg(test)]
mod tests;
