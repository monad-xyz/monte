//! Gas price, and keeping concurrent transactions out of each other's gas.
//!
//! A gas coin is an address-owned object. Two transactions that name the same
//! coin version cannot both execute, and if both are signed and sent the
//! validators can lock the coin until the epoch ends. So transactions in
//! flight together each need a coin of their own ([`GasCoinPool`]), or no
//! coin at all ([`AddressBalanceGas`]).
//!
//! Paying from the address balance is the simpler of the two and is what
//! market makers on mainnet send today: with `gas_data.payment` empty, the
//! gas budget is reserved against the sender's SUI balance instead of a coin
//! (`is_gas_paid_from_address_balance` and `has_funds_withdrawals` in
//! `MystenLabs/sui` `crates/sui-types/src/transaction.rs`). Reservations are
//! scheduled per consensus commit against the balance at that commit
//! (`execution_scheduler/funds_withdraw_scheduler` in `sui-core`): a
//! transaction whose reservation the balance cannot cover fails, and no
//! object is locked. What remains to guard is the sum: the budgets of the
//! transactions in flight together must fit in the balance.

use crate::sui::exec::outcome::Execution;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use sui_sdk_types::{Address, ObjectReference};

/// How far above the reference gas price to bid.
///
/// A gas price above the epoch's reference price is Sui's priority fee. It
/// buys ordering among transactions contending for the same shared object,
/// and consensus submissions: `n` times the reference price pays for `n`
/// (`paid_proposer_count` in `sui-types/src/transaction.rs`). A venue may
/// also read it: check what a price above the reference costs there before
/// setting one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PriorityFee {
    /// The reference gas price exactly.
    #[default]
    None,
    /// This many MIST per gas unit on top of the reference price.
    Above(u64),
    /// This multiple of the reference price. `Multiple(1)` is no priority.
    Multiple(u64),
}

/// The gas price to set for an epoch's `reference` price. Never below the
/// reference, which the network refuses.
pub fn gas_price(reference: u64, priority: PriorityFee) -> u64 {
    match priority {
        PriorityFee::None => reference,
        PriorityFee::Above(extra) => reference.saturating_add(extra),
        PriorityFee::Multiple(multiple) => reference.saturating_mul(multiple.max(1)),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GasError {
    /// Every coin that could pay `budget` is reserved or awaiting
    /// reconciliation.
    NoFreeCoin { budget: u64 },
    /// The address balance, less what transactions in flight have reserved,
    /// does not cover `budget`.
    InsufficientBalance { budget: u64, available: u64 },
    /// A gas budget above [`GasLimits::max_budget`].
    BudgetAboveCap { budget: u64, cap: u64 },
    /// A gas price above [`GasLimits::max_price`].
    PriceAboveCap { price: u64, cap: u64 },
    /// A gas price below the epoch's reference price, which the network
    /// refuses.
    PriceBelowReference { price: u64, reference: u64 },
}

impl fmt::Display for GasError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoFreeCoin { budget } => {
                write!(f, "no free gas coin covers a budget of {budget} MIST")
            }
            Self::InsufficientBalance { budget, available } => write!(
                f,
                "a gas budget of {budget} MIST exceeds the {available} MIST not already reserved"
            ),
            Self::BudgetAboveCap { budget, cap } => write!(
                f,
                "a gas budget of {budget} MIST is above the cap of {cap} MIST"
            ),
            Self::PriceAboveCap { price, cap } => write!(
                f,
                "a gas price of {price} MIST is above the cap of {cap} MIST"
            ),
            Self::PriceBelowReference { price, reference } => write!(
                f,
                "a gas price of {price} MIST is below the reference gas price of {reference} MIST"
            ),
        }
    }
}

impl std::error::Error for GasError {}

/// The most gas one transaction may name, so that a mistaken setting
/// cannot spend more than a bounded amount. [`crate::sui::exec::Executor::submit`]
/// refuses a transaction outside them before anything is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GasLimits {
    /// In MIST.
    pub max_budget: u64,
    /// In MIST per gas unit.
    pub max_price: u64,
}

impl Default for GasLimits {
    /// Four times the 25,000,000 MIST budget market makers on mainnet set
    /// for a cancel-and-place, and ten times the reference gas price of 100
    /// MIST measured on 2026-12-08. Raise them deliberately, with the
    /// epoch's reference price in view.
    fn default() -> Self {
        Self {
            max_budget: 100_000_000,
            max_price: 1_000,
        }
    }
}

impl GasLimits {
    /// Whether `price` and `budget` are within the limits and, where the
    /// epoch's `reference` price is known, not below it.
    pub fn check(&self, price: u64, budget: u64, reference: Option<u64>) -> Result<(), GasError> {
        if budget > self.max_budget {
            return Err(GasError::BudgetAboveCap {
                budget,
                cap: self.max_budget,
            });
        }
        if price > self.max_price {
            return Err(GasError::PriceAboveCap {
                price,
                cap: self.max_price,
            });
        }
        if let Some(reference) = reference.filter(|reference| price < *reference) {
            return Err(GasError::PriceBelowReference { price, reference });
        }
        Ok(())
    }

    /// [`gas_price`], refused if it comes out above the cap.
    pub fn price(&self, reference: u64, priority: PriorityFee) -> Result<u64, GasError> {
        let price = gas_price(reference, priority);
        self.check(price, 0, Some(reference))?;
        Ok(price)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // The state is plain bookkeeping; a panic elsewhere leaves it usable.
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A gas coin at the version a transaction must name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GasCoin {
    pub reference: ObjectReference,
    pub balance: u64,
}

#[derive(Default)]
struct PoolState {
    free: Vec<GasCoin>,
    /// Coins whose transaction's outcome is unknown: their version is too.
    quarantined: HashMap<Address, GasCoin>,
    reserved: usize,
}

/// Gas coins handed out one transaction at a time.
///
/// A clone shares the pool.
#[derive(Clone, Default)]
pub struct GasCoinPool {
    state: Arc<Mutex<PoolState>>,
}

impl GasCoinPool {
    pub fn new(coins: Vec<GasCoin>) -> Self {
        Self {
            state: Arc::new(Mutex::new(PoolState {
                free: coins,
                ..PoolState::default()
            })),
        }
    }

    /// Take a coin that covers `budget` out of the pool. No other
    /// reservation returns it until the lease gives it back.
    pub fn reserve(&self, budget: u64) -> Result<GasCoinLease, GasError> {
        let mut state = lock(&self.state);
        let index = state
            .free
            .iter()
            .position(|coin| coin.balance >= budget)
            .ok_or(GasError::NoFreeCoin { budget })?;
        let coin = state.free.swap_remove(index);
        state.reserved += 1;
        Ok(GasCoinLease {
            pool: self.clone(),
            coin: Some(coin),
            sent: false,
        })
    }

    /// Put back a coin at the version read from chain: a new coin, or a
    /// quarantined one once its transaction is reconciled.
    pub fn restore(&self, coin: GasCoin) {
        let mut state = lock(&self.state);
        state.quarantined.remove(coin.reference.object_id());
        state.free.push(coin);
    }

    pub fn free(&self) -> usize {
        lock(&self.state).free.len()
    }

    pub fn reserved(&self) -> usize {
        lock(&self.state).reserved
    }

    /// The coins held back until their transaction's outcome is known.
    pub fn quarantined(&self) -> Vec<GasCoin> {
        lock(&self.state).quarantined.values().cloned().collect()
    }
}

/// One transaction's hold on a gas coin.
///
/// Dropping the lease settles it the safe way: a lease whose transaction
/// was never sent returns its coin, and one that was sent with no outcome
/// recorded quarantines it.
pub struct GasCoinLease {
    pool: GasCoinPool,
    coin: Option<GasCoin>,
    sent: bool,
}

impl GasCoinLease {
    pub fn coin(&self) -> &GasCoin {
        self.coin.as_ref().expect("a live lease holds its coin")
    }

    pub fn reference(&self) -> &ObjectReference {
        &self.coin().reference
    }

    /// Record that the transaction's bytes are leaving. From here the coin's
    /// version is only known again from an outcome.
    pub fn mark_sent(&mut self) {
        self.sent = true;
    }

    /// The transaction was not sent: the coin is free at the same version.
    pub fn release(mut self) {
        self.give_back(|state, coin| state.free.push(coin));
    }

    /// The transaction executed, successfully or not: gas was charged and
    /// the coin moved to `coin`'s version.
    pub fn settle(mut self, coin: GasCoin) {
        self.give_back(|state, _| state.free.push(coin));
    }

    /// The outcome is unknown: the coin stays out of the pool until
    /// [`GasCoinPool::restore`] returns it at the version read from chain.
    pub fn quarantine(mut self) {
        self.give_back(quarantine);
    }

    /// Settle from an executed transaction's effects: the coin's new version
    /// where the effects show it, else quarantine.
    pub fn settle_from(self, execution: &Execution) {
        let id = *self.reference().object_id();
        let balance = self.coin().balance;
        match execution.changed_object(&id) {
            Some(reference) => self.settle(GasCoin {
                reference,
                // A lower bound until the balance is read again.
                balance: balance.saturating_sub(execution.gas.net_cost().max(0) as u64),
            }),
            None => self.quarantine(),
        }
    }

    fn give_back(&mut self, place: impl FnOnce(&mut PoolState, GasCoin)) {
        if let Some(coin) = self.coin.take() {
            let mut state = lock(&self.pool.state);
            state.reserved -= 1;
            place(&mut state, coin);
        }
    }
}

fn quarantine(state: &mut PoolState, coin: GasCoin) {
    state.quarantined.insert(*coin.reference.object_id(), coin);
}

impl Drop for GasCoinLease {
    fn drop(&mut self) {
        if self.sent {
            self.give_back(quarantine);
        } else {
            self.give_back(|state, coin| state.free.push(coin));
        }
    }
}

struct BalanceState {
    balance: u64,
    reserved: u64,
}

/// Gas paid from the sender's SUI address balance.
///
/// Tracks the budgets of the transactions in flight so that together they
/// never exceed the balance, and hands out the nonces that keep their
/// digests apart. A clone shares both.
#[derive(Clone)]
pub struct AddressBalanceGas {
    state: Arc<Mutex<BalanceState>>,
    nonce: Arc<AtomicU32>,
}

impl AddressBalanceGas {
    /// `balance` is the address's SUI balance in MIST, read from chain.
    /// `first_nonce` must not repeat a nonce the address used earlier in the
    /// epoch for the same transaction bytes: seed it from a clock.
    pub fn new(balance: u64, first_nonce: u32) -> Self {
        Self {
            state: Arc::new(Mutex::new(BalanceState {
                balance,
                reserved: 0,
            })),
            nonce: Arc::new(AtomicU32::new(first_nonce)),
        }
    }

    /// A nonce no other transaction built from this value has.
    pub fn next_nonce(&self) -> u32 {
        self.nonce.fetch_add(1, Ordering::Relaxed)
    }

    /// Reserve `budget` MIST of the balance for one transaction.
    pub fn reserve(&self, budget: u64) -> Result<BudgetLease, GasError> {
        let mut state = lock(&self.state);
        let available = state.balance.saturating_sub(state.reserved);
        if budget > available {
            return Err(GasError::InsufficientBalance { budget, available });
        }
        state.reserved += budget;
        Ok(BudgetLease {
            gas: self.clone(),
            budget,
            live: true,
            sent: false,
        })
    }

    /// Replace the balance with one read from chain.
    pub fn set_balance(&self, balance: u64) {
        lock(&self.state).balance = balance;
    }

    /// Free a budget kept reserved by [`BudgetLease::hold`], once its
    /// transaction is reconciled.
    pub fn release_held(&self, budget: u64) {
        let mut state = lock(&self.state);
        state.reserved = state.reserved.saturating_sub(budget);
    }

    pub fn balance(&self) -> u64 {
        lock(&self.state).balance
    }

    pub fn reserved(&self) -> u64 {
        lock(&self.state).reserved
    }

    pub fn available(&self) -> u64 {
        let state = lock(&self.state);
        state.balance.saturating_sub(state.reserved)
    }
}

/// One transaction's reservation of address-balance gas.
pub struct BudgetLease {
    gas: AddressBalanceGas,
    budget: u64,
    live: bool,
    sent: bool,
}

impl BudgetLease {
    pub fn budget(&self) -> u64 {
        self.budget
    }

    /// Record that the transaction's bytes are leaving. From here the
    /// budget stays reserved until an outcome settles it.
    pub fn mark_sent(&mut self) {
        self.sent = true;
    }

    /// The transaction was not sent.
    pub fn release(mut self) {
        self.sent = false;
    }

    /// The transaction executed and cost `net_cost` MIST, negative where the
    /// storage rebate exceeded the charges.
    pub fn settle(mut self, net_cost: i64) {
        let mut state = lock(&self.gas.state);
        state.reserved = state.reserved.saturating_sub(self.budget);
        state.balance = apply_net_gas_cost(state.balance, net_cost);
        self.live = false;
    }

    /// The outcome is unknown: the budget stays reserved until
    /// [`AddressBalanceGas::release_held`]. Returns the amount held.
    pub fn hold(mut self) -> u64 {
        self.live = false;
        self.budget
    }
}

/// Dropping a lease settles it the safe way, as for a [`GasCoinLease`]: an
/// unsent lease frees its budget, and one that was sent with no outcome
/// recorded keeps it reserved until [`AddressBalanceGas::release_held`].
impl Drop for BudgetLease {
    fn drop(&mut self) {
        if self.live && !self.sent {
            self.gas.release_held(self.budget);
        }
    }
}

/// Apply a signed transaction `net_cost` (negative when storage rebates exceed
/// charges) to a SUI address balance in MIST.
pub fn apply_net_gas_cost(balance: u64, net_cost: i64) -> u64 {
    if net_cost >= 0 {
        balance.saturating_sub(net_cost as u64)
    } else {
        balance.saturating_add(net_cost.unsigned_abs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sui::exec::outcome::{GasUsed, ObjectChange};
    use std::collections::HashSet;
    use std::sync::Barrier;
    use sui_sdk_types::Digest;

    fn coin(byte: u8, balance: u64) -> GasCoin {
        GasCoin {
            reference: ObjectReference::new(Address::new([byte; 32]), 1, Digest::new([byte; 32])),
            balance,
        }
    }

    #[test]
    fn the_gas_price_is_never_below_the_reference() {
        assert_eq!(gas_price(100, PriorityFee::None), 100);
        assert_eq!(gas_price(100, PriorityFee::Above(1)), 101);
        assert_eq!(gas_price(100, PriorityFee::Multiple(5)), 500);
        assert_eq!(gas_price(100, PriorityFee::Multiple(1)), 100);
        assert_eq!(gas_price(100, PriorityFee::Multiple(0)), 100);
        assert_eq!(gas_price(u64::MAX, PriorityFee::Above(1)), u64::MAX);
    }

    #[test]
    fn concurrent_reservations_never_share_a_coin() {
        let coins = 8;
        let threads = 32;
        let pool = GasCoinPool::new((0..coins).map(|i| coin(i, 1_000)).collect());
        let barrier = Arc::new(Barrier::new(threads));
        // Every thread reserves at once and keeps what it got until all have
        // tried, so no coin can be handed out twice by being returned.
        let hold = Arc::new(Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let (pool, barrier, hold) = (pool.clone(), barrier.clone(), hold.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    let lease = pool.reserve(500);
                    hold.wait();
                    lease.ok().map(|mut lease| {
                        let id = *lease.reference().object_id();
                        // Held as sent, so it cannot return to the pool.
                        lease.mark_sent();
                        id
                    })
                })
            })
            .collect();
        let reserved: Vec<Address> = handles
            .into_iter()
            .filter_map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(reserved.len(), usize::from(coins));
        let distinct: HashSet<Address> = reserved.iter().copied().collect();
        assert_eq!(distinct.len(), usize::from(coins));
        assert_eq!(pool.free(), 0);
        assert_eq!(pool.reserved(), 0);
        assert_eq!(pool.quarantined().len(), usize::from(coins));
    }

    #[test]
    fn a_reservation_needs_a_coin_that_covers_the_budget() {
        let pool = GasCoinPool::new(vec![coin(1, 100), coin(2, 1_000)]);
        let lease = pool.reserve(500).unwrap();
        assert_eq!(lease.reference().object_id(), &Address::new([2; 32]));
        assert_eq!(
            pool.reserve(500).err(),
            Some(GasError::NoFreeCoin { budget: 500 })
        );
        // The small coin is still there for a transaction it can pay for.
        assert!(pool.reserve(100).is_ok());
    }

    #[test]
    fn an_unsent_lease_returns_its_coin_when_dropped() {
        let pool = GasCoinPool::new(vec![coin(1, 1_000)]);
        let failed: Result<(), &str> = (|| {
            let _lease = pool.reserve(500).map_err(|_| "no coin")?;
            assert_eq!((pool.free(), pool.reserved()), (0, 1));
            Err("building the transaction failed")
        })();
        assert!(failed.is_err());
        assert_eq!((pool.free(), pool.reserved()), (1, 0));
        // At the same version: nothing was sent that could have moved it.
        assert_eq!(pool.reserve(500).unwrap().coin(), &coin(1, 1_000));
    }

    #[test]
    fn a_released_lease_returns_its_coin() {
        let pool = GasCoinPool::new(vec![coin(1, 1_000)]);
        pool.reserve(500).unwrap().release();
        assert_eq!((pool.free(), pool.reserved()), (1, 0));
    }

    #[test]
    fn a_sent_lease_with_no_outcome_is_quarantined_not_reused() {
        let pool = GasCoinPool::new(vec![coin(1, 1_000)]);
        let mut lease = pool.reserve(500).unwrap();
        lease.mark_sent();
        drop(lease);
        assert_eq!((pool.free(), pool.reserved()), (0, 0));
        assert_eq!(pool.quarantined(), vec![coin(1, 1_000)]);
        assert!(pool.reserve(500).is_err());

        // Reconciled: the coin comes back at the version chain reports.
        let moved = GasCoin {
            reference: ObjectReference::new(Address::new([1; 32]), 2, Digest::new([9; 32])),
            balance: 900,
        };
        pool.restore(moved.clone());
        assert!(pool.quarantined().is_empty());
        assert_eq!(pool.reserve(500).unwrap().coin(), &moved);
    }

    #[test]
    fn an_executed_transaction_moves_the_coin_to_its_new_version() {
        let pool = GasCoinPool::new(vec![coin(1, 1_000_000)]);
        let mut lease = pool.reserve(500).unwrap();
        lease.mark_sent();
        let new_reference = ObjectReference::new(Address::new([1; 32]), 5, Digest::new([4; 32]));
        let execution = Execution {
            gas: GasUsed {
                computation_cost: 100_000,
                storage_cost: 300,
                storage_rebate: 200,
                non_refundable_storage_fee: 2,
            },
            changed_objects: vec![ObjectChange {
                object_id: Address::new([1; 32]),
                output: Some(new_reference.clone()),
            }],
            ..Execution::default()
        };
        lease.settle_from(&execution);
        let lease = pool.reserve(500).unwrap();
        assert_eq!(lease.reference(), &new_reference);
        assert_eq!(lease.coin().balance, 1_000_000 - (100_000 + 300 - 200));
    }

    #[test]
    fn effects_that_do_not_show_the_coin_quarantine_it() {
        let pool = GasCoinPool::new(vec![coin(1, 1_000)]);
        let lease = pool.reserve(500).unwrap();
        lease.settle_from(&Execution::default());
        assert_eq!(pool.free(), 0);
        assert_eq!(pool.quarantined().len(), 1);
    }

    #[test]
    fn budgets_in_flight_never_exceed_the_balance() {
        let gas = AddressBalanceGas::new(1_000, 0);
        let first = gas.reserve(600).unwrap();
        assert_eq!(
            gas.reserve(600).err(),
            Some(GasError::InsufficientBalance {
                budget: 600,
                available: 400
            })
        );
        let second = gas.reserve(400).unwrap();
        assert_eq!(gas.available(), 0);
        drop(first);
        assert_eq!(gas.available(), 600);
        second.settle(150);
        assert_eq!((gas.balance(), gas.reserved()), (850, 0));
    }

    #[test]
    fn concurrent_budget_reservations_stay_within_the_balance() {
        let gas = AddressBalanceGas::new(1_000, 0);
        let threads = 32;
        let barrier = Arc::new(Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let (gas, barrier) = (gas.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    gas.reserve(100).ok().map(BudgetLease::hold)
                })
            })
            .collect();
        let held: u64 = handles
            .into_iter()
            .filter_map(|handle| handle.join().unwrap())
            .sum();
        assert_eq!(held, 1_000);
        assert_eq!((gas.reserved(), gas.available()), (1_000, 0));
    }

    #[test]
    fn a_held_budget_stays_reserved_until_reconciled() {
        let gas = AddressBalanceGas::new(1_000, 0);
        let held = gas.reserve(700).unwrap().hold();
        assert_eq!(gas.available(), 300);
        gas.release_held(held);
        assert_eq!(gas.available(), 1_000);
    }

    #[test]
    fn a_rebate_larger_than_the_charges_raises_the_balance() {
        let gas = AddressBalanceGas::new(1_000, 0);
        gas.reserve(500).unwrap().settle(-25);
        assert_eq!((gas.balance(), gas.reserved()), (1_025, 0));
    }

    #[test]
    fn a_sent_budget_with_no_outcome_stays_reserved() {
        let gas = AddressBalanceGas::new(1_000, 0);
        let mut lease = gas.reserve(700).unwrap();
        lease.mark_sent();
        drop(lease);
        assert_eq!(gas.available(), 300);
        gas.release_held(700);
        assert_eq!(gas.available(), 1_000);
        // An unsent lease, dropped or released, frees its budget.
        drop(gas.reserve(700).unwrap());
        gas.reserve(700).unwrap().release();
        assert_eq!(gas.available(), 1_000);
    }

    #[test]
    fn gas_outside_the_limits_is_refused() {
        let limits = GasLimits {
            max_budget: 50_000_000,
            max_price: 500,
        };
        assert_eq!(limits.check(500, 50_000_000, Some(100)), Ok(()));
        assert_eq!(
            limits.check(100, 50_000_001, Some(100)),
            Err(GasError::BudgetAboveCap {
                budget: 50_000_001,
                cap: 50_000_000
            })
        );
        assert_eq!(
            limits.check(501, 1, None),
            Err(GasError::PriceAboveCap {
                price: 501,
                cap: 500
            })
        );
        assert_eq!(
            limits.check(99, 1, Some(100)),
            Err(GasError::PriceBelowReference {
                price: 99,
                reference: 100
            })
        );
        // Without the reference, only the caps are checked.
        assert_eq!(limits.check(1, 1, None), Ok(()));
    }

    #[test]
    fn a_priority_fee_that_overshoots_the_cap_is_refused() {
        let limits = GasLimits::default();
        assert_eq!(limits.price(100, PriorityFee::Multiple(2)), Ok(200));
        assert_eq!(limits.price(100, PriorityFee::Above(900)), Ok(1_000));
        assert_eq!(
            limits.price(100, PriorityFee::Above(901)),
            Err(GasError::PriceAboveCap {
                price: 1_001,
                cap: 1_000
            })
        );
        assert!(limits.price(100, PriorityFee::Multiple(1_000_000)).is_err());
        assert!(limits.price(100, PriorityFee::Above(u64::MAX)).is_err());
    }

    #[test]
    fn nonces_do_not_repeat() {
        let gas = AddressBalanceGas::new(0, u32::MAX - 1);
        let shared = gas.clone();
        assert_eq!(gas.next_nonce(), u32::MAX - 1);
        assert_eq!(shared.next_nonce(), u32::MAX);
        assert_eq!(gas.next_nonce(), 0);
    }
}
