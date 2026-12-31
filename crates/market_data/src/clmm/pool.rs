//! One pool's state, as the pool manager holds it: its price, its tick, the
//! liquidity active at that tick, its protocol fee, and how much liquidity
//! starts or ends at each initialized tick.
use anyhow::{Result, bail, ensure};
use num_bigint::BigUint;
use std::collections::BTreeMap;
use std::ops::Bound;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PoolState {
    pub sqrt_price_x96: BigUint,
    /// The tick whose range the price is in. A swap down that ends exactly
    /// on a tick boundary leaves the pool one tick below it, with the price
    /// at the top of its range.
    pub tick: i32,
    /// The liquidity active over `tick`'s range.
    pub liquidity: u128,
    /// The protocol's cut, zero-for-one in the low 12 bits and one-for-zero
    /// in the next 12.
    pub protocol_fee: u32,
    /// Dynamic swap fee in pips for Slipstream pools (`None` for fixed-fee v3/v4).
    pub dynamic_fee_pips: Option<u32>,
    /// Unstaked LP fee skim in pips for Slipstream pools (`None` for v3/v4).
    pub unstaked_fee_pips: Option<u32>,
    /// `liquidityNet` by tick: what crossing the tick upwards adds to the
    /// active liquidity. Only nonzero entries are kept.
    pub net: BTreeMap<i32, i128>,
}

impl PoolState {
    /// A pool with no price and no liquidity: what a market has before
    /// anything is recovered for it. It draws an empty book.
    pub(crate) fn empty() -> Self {
        Self {
            sqrt_price_x96: BigUint::default(),
            tick: 0,
            liquidity: 0,
            protocol_fee: 0,
            dynamic_fee_pips: None,
            unstaked_fee_pips: None,
            net: BTreeMap::new(),
        }
    }

    /// Whether this is [`Self::empty`]'s pool, with no price.
    pub(crate) fn is_empty(&self) -> bool {
        self.sqrt_price_x96 == BigUint::default()
    }

    /// The state a `Swap` event leaves the pool in. A swap changes no
    /// position, so the net liquidity by tick is unchanged.
    pub(crate) fn swap(&mut self, sqrt_price_x96: BigUint, liquidity: u128, tick: i32) {
        self.sqrt_price_x96 = sqrt_price_x96;
        self.liquidity = liquidity;
        self.tick = tick;
    }

    /// Add `delta` liquidity over `lower..upper`, as `ModifyLiquidity` does:
    /// it starts at `lower`, ends at `upper`, and is active now if the pool's
    /// tick is in the range.
    pub(crate) fn modify(&mut self, lower: i32, upper: i32, delta: i128) -> Result<()> {
        ensure!(lower < upper, "liquidity range {lower}..{upper} is empty");
        add_net(&mut self.net, lower, delta)?;
        add_net(
            &mut self.net,
            upper,
            delta.checked_neg().unwrap_or(i128::MAX),
        )?;
        if (lower..upper).contains(&self.tick) {
            self.liquidity = apply_delta(self.liquidity, delta).ok_or_else(|| {
                anyhow::anyhow!(
                    "liquidity {} cannot take {delta} at tick {}",
                    self.liquidity,
                    self.tick
                )
            })?;
        }
        Ok(())
    }

    /// The liquidity active over each tick's range in `from..to`, which must
    /// contain the pool's tick.
    pub(crate) fn liquidity_by_tick(&self, from: i32, to: i32) -> Result<Vec<u128>> {
        ensure!(
            (from..to).contains(&self.tick),
            "ticks {from}..{to} do not contain the pool's tick {}",
            self.tick
        );
        let mut by_tick = vec![0u128; usize::try_from(to - from)?];
        let at = |tick: i32| usize::try_from(tick - from).expect("tick is in range");
        by_tick[at(self.tick)] = self.liquidity;
        // Up: crossing tick `t` upwards adds its net.
        let mut liquidity = self.liquidity;
        let mut nets = self.net.range(self.tick + 1..to).peekable();
        for tick in self.tick + 1..to {
            if let Some((_, net)) = nets.next_if(|(at, _)| **at == tick) {
                liquidity = self.checked(apply_delta(liquidity, *net), tick)?;
            }
            by_tick[at(tick)] = liquidity;
        }
        // Down: leaving tick `t + 1` downwards takes its net away.
        let mut liquidity = self.liquidity;
        let mut nets = self
            .net
            .range((Bound::Excluded(from), Bound::Included(self.tick)))
            .rev()
            .peekable();
        for tick in (from..self.tick).rev() {
            if let Some((_, net)) = nets.next_if(|(at, _)| **at == tick + 1) {
                let removed = net.checked_neg().unwrap_or(i128::MAX);
                liquidity = self.checked(apply_delta(liquidity, removed), tick)?;
            }
            by_tick[at(tick)] = liquidity;
        }
        Ok(by_tick)
    }

    /// Whether `self` and `other` agree on the pool header and on every
    /// initialized tick within `other.tick ± half_width`.
    pub(crate) fn matches_window(&self, other: &Self, half_width: i32) -> bool {
        if self.sqrt_price_x96 != other.sqrt_price_x96
            || self.tick != other.tick
            || self.liquidity != other.liquidity
            || self.protocol_fee != other.protocol_fee
        {
            return false;
        }
        let lo = other.tick.saturating_sub(half_width);
        let hi = other.tick.saturating_add(half_width);
        self.net.range(lo..=hi).eq(other.net.range(lo..=hi))
    }

    fn checked(&self, liquidity: Option<u128>, tick: i32) -> Result<u128> {
        match liquidity {
            Some(liquidity) => Ok(liquidity),
            None => bail!(
                "liquidity over tick {tick} is out of range from {} at tick {}: the pool's \
                 positions are inconsistent",
                self.liquidity,
                self.tick
            ),
        }
    }
}

fn add_net(net: &mut BTreeMap<i32, i128>, tick: i32, delta: i128) -> Result<()> {
    let entry = net.entry(tick).or_insert(0);
    *entry = entry
        .checked_add(delta)
        .ok_or_else(|| anyhow::anyhow!("liquidityNet at tick {tick} overflows"))?;
    if *entry == 0 {
        net.remove(&tick);
    }
    Ok(())
}

fn apply_delta(liquidity: u128, delta: i128) -> Option<u128> {
    match delta >= 0 {
        true => liquidity.checked_add(delta.unsigned_abs()),
        false => liquidity.checked_sub(delta.unsigned_abs()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::math::{MAX_TICK, MIN_TICK};
    use super::*;

    fn pool(tick: i32, liquidity: u128) -> PoolState {
        PoolState {
            sqrt_price_x96: BigUint::from(1u8) << 96,
            tick,
            liquidity,
            protocol_fee: 0,
            dynamic_fee_pips: None,
            unstaked_fee_pips: None,
            net: BTreeMap::new(),
        }
    }

    #[test]
    fn liquidity_in_range_is_active_and_out_of_range_is_not() {
        let mut state = pool(0, 0);
        state.modify(-10, 10, 100).unwrap();
        state.modify(10, 20, 7).unwrap();
        assert_eq!(state.liquidity, 100);
        assert_eq!(state.net, BTreeMap::from([(-10, 100), (10, -93), (20, -7)]));
        let by_tick = state.liquidity_by_tick(-12, 22).unwrap();
        let at = |tick: i32| by_tick[(tick + 12) as usize];
        assert_eq!((at(-12), at(-11), at(-10), at(-1)), (0, 0, 100, 100));
        assert_eq!((at(9), at(10), at(19), at(20), at(21)), (100, 7, 7, 0, 0));
    }

    #[test]
    fn removing_a_position_clears_its_ticks() {
        let mut state = pool(5, 0);
        state.modify(0, 10, 50).unwrap();
        state.modify(0, 10, -50).unwrap();
        assert_eq!(state.liquidity, 0);
        assert!(state.net.is_empty());
    }

    /// The range is the tick's own: `upper` is exclusive.
    #[test]
    fn a_range_ending_at_the_pools_tick_is_not_active() {
        let mut state = pool(10, 0);
        state.modify(0, 10, 50).unwrap();
        assert_eq!(state.liquidity, 0);
        state.modify(10, 20, 5).unwrap();
        assert_eq!(state.liquidity, 5);
    }

    #[test]
    fn removing_more_than_is_active_is_refused() {
        let mut state = pool(0, 10);
        assert!(state.modify(-10, 10, -11).is_err());
    }

    #[test]
    fn a_swap_moves_the_pool_without_changing_positions() {
        let mut state = pool(0, 0);
        state.modify(-10, 10, 100).unwrap();
        // Above the range, nothing is active.
        state.swap(BigUint::from(5u8), 0, 12);
        assert_eq!((state.tick, state.liquidity), (12, 0));
        assert_eq!(state.net.len(), 2);
        let by_tick = state.liquidity_by_tick(0, 13).unwrap();
        assert_eq!((by_tick[0], by_tick[9], by_tick[10]), (100, 100, 0));
    }

    #[test]
    fn liquidity_by_tick_at_min_tick_does_not_panic() {
        let mut state = pool(MIN_TICK, 0);
        state.modify(MIN_TICK, MIN_TICK + 10, 100).unwrap();
        let by_tick = state.liquidity_by_tick(MIN_TICK, MIN_TICK + 12).unwrap();
        assert_eq!(by_tick.len(), 12);
        assert_eq!(
            (by_tick[0], by_tick[9], by_tick[10], by_tick[11]),
            (100, 100, 0, 0)
        );
    }

    #[test]
    fn liquidity_by_tick_at_upper_and_single_tick_bounds() {
        let mut state = pool(MAX_TICK - 1, 0);
        state.modify(MAX_TICK - 10, MAX_TICK, 100).unwrap();
        let by_tick = state.liquidity_by_tick(MAX_TICK - 12, MAX_TICK).unwrap();
        assert_eq!(by_tick.len(), 12);
        assert_eq!(
            (by_tick[0], by_tick[1], by_tick[2], by_tick[11]),
            (0, 0, 100, 100)
        );
        // Single-tick window hits both `from == self.tick` and `self.tick + 1 == to`.
        assert_eq!(
            state.liquidity_by_tick(MAX_TICK - 1, MAX_TICK).unwrap(),
            vec![100]
        );
    }

    #[test]
    fn matches_window_checks_headers_and_exact_tick_boundaries() {
        let mut local = pool(0, 0);
        local.modify(-500, 500, 50).unwrap();
        local.modify(-501, 501, 25).unwrap();

        let mut chain = pool(0, 25);
        chain.modify(-500, 500, 50).unwrap();
        assert!(local.matches_window(&chain, 500));

        // Exact boundary ticks (±half_width) ARE compared.
        let mut diff_boundary = chain.clone();
        diff_boundary.net.insert(500, -49);
        assert!(!local.matches_window(&diff_boundary, 500));

        let mut diff_neg_boundary = chain.clone();
        diff_neg_boundary.net.insert(-500, 51);
        assert!(!local.matches_window(&diff_neg_boundary, 500));

        // Header mismatches are detected.
        let mut diff_price = chain.clone();
        diff_price.sqrt_price_x96 += 1u8;
        assert!(!local.matches_window(&diff_price, 500));

        let mut diff_tick = chain.clone();
        diff_tick.tick = 1;
        assert!(!local.matches_window(&diff_tick, 500));

        let mut diff_liq = chain.clone();
        diff_liq.liquidity += 1;
        assert!(!local.matches_window(&diff_liq, 500));

        let mut diff_fee = chain.clone();
        diff_fee.protocol_fee = 1;
        assert!(!local.matches_window(&diff_fee, 500));
    }
}
