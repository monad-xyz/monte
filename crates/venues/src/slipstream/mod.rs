//! Aerodrome / Velodrome Slipstream CLMM pool identity and storage layout.
//!
//! Slipstream pools match Uniswap v3's `Swap`/`Mint`/`Burn` logs and bit-level
//! `slot0` / `liquidity` / `ticks` word packing, but store them at chain-specific
//! slots (`(6, 16, 17, 18)` on Base, `(6, 13, 14, 15)` on Elysium), key
//! factory `getPool` by `int24 tickSpacing` rather than `uint24 fee`, and
//! support dynamic swap fees (`swapFeeManager`) plus `unstakedFee()`.
pub mod definition;

pub use crate::univ3::{PoolStorageLayout, Slot0, slot, tick_bitmap_slot_at, tick_slot_at};

/// Aerodrome Slipstream (`CLPool`) storage slots on Base (`8453`)
/// (slots `11..14` hold gauge reward fields; `15` holds `stakedLiquidity`, `16` total active `liquidity`).
pub const BASE_SLIPSTREAM_STORAGE: PoolStorageLayout = PoolStorageLayout {
    slot0: 6,
    liquidity: 16,
    ticks: 17,
    tick_bitmap: 18,
};

/// Aerodrome Slipstream (`CLPool`) storage slots verified on Elysium (`99901`)
/// (`slot 12` holds `stakedLiquidity`; `slot 13` holds total active `liquidity`).
pub const ELYSIUM_SLIPSTREAM_STORAGE: PoolStorageLayout = PoolStorageLayout {
    slot0: 6,
    liquidity: 13,
    ticks: 14,
    tick_bitmap: 15,
};

/// Default Slipstream CLFactory on Base mainnet (chain 8453).
pub const BASE_FACTORY: &str = "0x5e7bb104d84c7cb9b682aac2f3d509f5f406809a";

/// Default Slipstream CLFactory on Elysium (chain 99901).
pub const ELYSIUM_FACTORY: &str = "0xefd7a089d3057f05189b05f74ffcf30610c42891";

/// Slipstream `CLFactory` address configured for `chain_id`.
pub fn factory(chain_id: u64) -> Result<&'static str, String> {
    let chain = crate::clmm::require_chain(definition::VENUE, chain_id)?;
    chain.slipstream_factory.ok_or_else(|| {
        format!(
            "{} on chain {chain_id} ({}) has no default factory configured",
            definition::VENUE,
            chain.name
        )
    })
}

/// Verified `CLPool` storage slot layout configured for `chain_id`.
pub fn storage(chain_id: u64) -> Result<PoolStorageLayout, String> {
    let chain = crate::clmm::require_chain(definition::VENUE, chain_id)?;
    chain.slipstream_storage.ok_or_else(|| {
        format!(
            "{} on chain {chain_id} ({}) has no storage layout configured",
            definition::VENUE,
            chain.name
        )
    })
}
