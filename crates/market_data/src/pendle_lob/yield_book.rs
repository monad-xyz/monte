//! `PENDLELOB` archive rows as a book and trades in implied yield.
//!
//! A level's price is an annual implied yield as a fraction (`0.05` is 5%) and
//! its size is in whole `PT` or `YT`. Buying yield means buying `YT` or selling
//! `PT`, so Pendle's long side is the bids and its short side the asks.
//!
//! The live stream and replay both use [`YieldBook`], so a live packet is the
//! packet replay builds.

use crate::level_events::Level;
use monte_core::Side;
use monte_venues::pendle_lob::MarketDefinition;
use num_bigint::BigUint;
use num_rational::Ratio;
use num_traits::{ToPrimitive, Zero};
use std::cmp::Ordering;
use std::sync::LazyLock;

static INDEX_SCALE: LazyLock<BigUint> = LazyLock::new(|| BigUint::from(10u8).pow(18));

/// The year Pendle's contracts annualize with.
const NS_PER_YEAR: f64 = 365.0 * 86_400.0 * 1e9;

/// What converting one market's rows needs from its definition.
#[derive(Clone, Debug)]
pub(crate) struct YieldBook {
    expiry_ns: i64,
    /// Raw units in one `PT` or `YT`.
    py_unit: f64,
    sy_address: String,
}

/// The fields of an `OrderFilledV2` fill that give its yield and size.
pub(crate) struct FillAmounts<'a> {
    pub(crate) order_type: u8,
    pub(crate) token: &'a str,
    pub(crate) net_input_from_maker: &'a BigUint,
    pub(crate) net_output_to_maker: &'a BigUint,
    pub(crate) notional_volume: &'a BigUint,
    pub(crate) py_index: &'a BigUint,
}

/// A fill as a trade of yield.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct YieldTrade {
    /// The taker's side.
    pub(crate) side: Side,
    pub(crate) implied_yield: f64,
    pub(crate) size: f64,
}

impl YieldBook {
    pub(crate) fn new(definition: &MarketDefinition) -> Self {
        Self {
            expiry_ns: i64::try_from(definition.expiry)
                .unwrap_or(i64::MAX)
                .saturating_mul(1_000_000_000),
            py_unit: 10_f64.powi(i32::from(definition.pt_decimals)),
            sy_address: definition.sy_address.clone(),
        }
    }

    /// Bids from `longYieldEntries`, given as `(impliedApy, pySize)`.
    pub(crate) fn bids<'a>(
        &self,
        entries: impl Iterator<Item = (Option<f64>, &'a str)>,
    ) -> Vec<Level> {
        self.side(entries, |a, b| b.total_cmp(&a))
    }

    /// Asks from `shortYieldEntries`, given as `(impliedApy, pySize)`.
    pub(crate) fn asks<'a>(
        &self,
        entries: impl Iterator<Item = (Option<f64>, &'a str)>,
    ) -> Vec<Level> {
        self.side(entries, |a, b| a.total_cmp(&b))
    }

    /// Best first, with entries at one yield summed. An entry without a yield
    /// or a size is left out. So is a negative yield, which a Pendle order
    /// cannot have: the contract stores the rate as an unsigned integer.
    fn side<'a>(
        &self,
        entries: impl Iterator<Item = (Option<f64>, &'a str)>,
        order: impl Fn(f64, f64) -> Ordering,
    ) -> Vec<Level> {
        let mut levels: Vec<Level> = entries
            .filter_map(|(implied_yield, py_size)| {
                let price = implied_yield.filter(|value| value.is_finite() && *value >= 0.0)?;
                let size = py_size.parse::<f64>().ok()? / self.py_unit;
                // `+ 0.0` turns -0.0 into 0.0.
                (size.is_finite() && size > 0.0).then_some(Level {
                    price: price + 0.0,
                    size,
                })
            })
            .collect();
        levels.sort_by(|a, b| order(a.price, b.price));
        levels.dedup_by(|next, kept| {
            let same = next.price == kept.price;
            if same {
                kept.size += next.size;
            }
            same
        });
        levels
    }

    /// The trade of a fill in the block at `block_ns`, or `None` when its
    /// amounts give no positive yield, such as a fill too small to price.
    ///
    /// The maker's rate is fixed and the contract prices it at the block time,
    /// so the same time turns the price back into that rate.
    pub(crate) fn trade(&self, fill: &FillAmounts<'_>, block_ns: i64) -> Option<YieldTrade> {
        // What the maker does. The taker does the opposite.
        let (maker_sells_yield, maker_receives_py, is_yt) = match fill.order_type {
            0 => (true, true, false),   // SY_FOR_PT buys PT
            1 => (false, false, false), // PT_FOR_SY sells PT
            2 => (false, true, true),   // SY_FOR_YT buys YT
            3 => (true, false, true),   // YT_FOR_SY sells YT
            _ => return None,
        };
        let (py, other) = if maker_receives_py {
            (fill.net_output_to_maker, fill.net_input_from_maker)
        } else {
            (fill.net_input_from_maker, fill.net_output_to_maker)
        };
        if py.is_zero() {
            return None;
        }
        let years = self.expiry_ns.checked_sub(block_ns).filter(|ns| *ns > 0)? as f64 / NS_PER_YEAR;
        // An SY amount over the PY amount, as a price in the accounting asset.
        let price = |sy: &BigUint| {
            Ratio::new(sy * fill.py_index, py * &*INDEX_SCALE)
                .to_f64()
                .filter(|price| *price > 0.0 && *price < 1.0)
        };
        // The contract derives `notionalVolume` from the SY paid for YT with a
        // division that magnifies rounding, so use that SY where the log has it.
        let ln_pt_price = if is_yt && fill.token.eq_ignore_ascii_case(&self.sy_address) {
            libm::log1p(-price(other)?)
        } else {
            libm::log(price(fill.notional_volume)?)
        };
        let implied_yield = libm::expm1(-ln_pt_price / years);
        let size = py.to_f64()? / self.py_unit;
        (implied_yield.is_finite() && implied_yield > 0.0 && size.is_finite()).then_some(
            YieldTrade {
                side: if maker_sells_yield {
                    Side::Buy
                } else {
                    Side::Sell
                },
                implied_yield,
                size,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SY: &str = "0x3333333333333333333333333333333333333333";
    const USDC: &str = "0x4444444444444444444444444444444444444444";
    const EXPIRY_NS: i64 = 1_801_094_400_000_000_000;
    /// A quarter of a 365-day year before maturity.
    const BLOCK_NS: i64 = EXPIRY_NS - 7_884_000_000_000_000;

    fn book(pt_decimals: i32) -> YieldBook {
        YieldBook {
            expiry_ns: EXPIRY_NS,
            py_unit: 10_f64.powi(pt_decimals),
            sy_address: SY.to_owned(),
        }
    }

    fn pairs(levels: Vec<Level>) -> Vec<(f64, f64)> {
        levels.into_iter().map(|l| (l.price, l.size)).collect()
    }

    #[test]
    fn long_yield_is_the_bids_and_short_yield_the_asks_best_first() {
        let entries = [
            (Some(0.04765), "2000000"),
            (Some(0.0477), "1000000"),
            (Some(0.04765), "500000"),
            (Some(0.05), "0"),
            (None, "7000000"),
            (Some(-0.01), "7000000"),
            (Some(0.0), "3000000"),
        ];
        assert_eq!(
            pairs(book(6).bids(entries.into_iter())),
            [(0.0477, 1.0), (0.04765, 2.5), (0.0, 3.0)]
        );
        assert_eq!(
            pairs(book(6).asks(entries.into_iter())),
            [(0.0, 3.0), (0.04765, 2.5), (0.0477, 1.0)]
        );
        // Sizes above 128 bits still parse.
        let huge = format!("1{}", "0".repeat(70));
        assert_eq!(
            book(18).bids([(Some(0.05), huge.as_str())].into_iter())[0].size,
            1e70 / 1e18
        );
    }

    /// Each order type at a YT price of 0.05, so a PT price of 0.95, with a
    /// quarter of a year left.
    #[test]
    fn a_fill_trades_at_the_makers_rate_at_block_time() {
        let expected = 0.95_f64.powi(-4) - 1.0;
        let unit = BigUint::from(10u8).pow(18);
        // 100 PT or YT; 1 SY is worth 1.25 of the accounting asset.
        let (py, yt_sy, pt_sy) = (&unit * 100u8, &unit * 4u8, &unit * 76u8);
        let index = BigUint::from(1_250_000_000_000_000_000u64);
        for (order_type, token, input, output, side) in [
            (0, SY, &pt_sy, &py, Side::Buy),
            (1, SY, &py, &pt_sy, Side::Sell),
            (2, SY, &yt_sy, &py, Side::Sell),
            (3, SY, &py, &yt_sy, Side::Buy),
            // Paid in another token, so only `notionalVolume` is in SY.
            (2, USDC, &unit, &py, Side::Sell),
            (3, USDC, &py, &unit, Side::Buy),
        ] {
            let fill = FillAmounts {
                order_type,
                token,
                net_input_from_maker: input,
                net_output_to_maker: output,
                notional_volume: &pt_sy,
                py_index: &index,
            };
            let trade = book(18).trade(&fill, BLOCK_NS).unwrap();
            assert_eq!((trade.side, trade.size), (side, 100.0), "type {order_type}");
            assert!(
                (trade.implied_yield - expected).abs() < 1e-12,
                "type {order_type} {token}: {trade:?}"
            );
            assert_eq!(book(18).trade(&fill, EXPIRY_NS), None, "matured");
        }
    }

    /// SY with 18 decimals against PT with 6, where `pyIndex` is near 1e6.
    #[test]
    fn a_fill_is_priced_when_sy_and_pt_decimals_differ() {
        let fill = FillAmounts {
            order_type: 3,
            token: SY,
            net_input_from_maker: &BigUint::from(100_000_000u64),
            net_output_to_maker: &BigUint::from(4_746_535_029_428_517_182u64),
            notional_volume: &BigUint::ZERO,
            py_index: &BigUint::from(1_053_400u64),
        };
        let trade = book(6).trade(&fill, BLOCK_NS).unwrap();
        assert_eq!((trade.side, trade.size), (Side::Buy, 100.0));
        assert!((trade.implied_yield - (0.95_f64.powi(-4) - 1.0)).abs() < 1e-9);
    }

    #[test]
    fn a_fill_without_a_positive_yield_is_no_trade() {
        let (one, two, zero) = (BigUint::from(1u8), BigUint::from(2u8), BigUint::ZERO);
        let index = BigUint::from(10u8).pow(18);
        for (order_type, py, sy) in [
            (1, &two, &two),  // PT at 1
            (1, &one, &two),  // PT above 1
            (1, &two, &zero), // PT at 0
            (3, &two, &zero), // YT at 0
            (1, &zero, &one), // nothing traded
            (4, &two, &one),  // unknown order type
        ] {
            let fill = FillAmounts {
                order_type,
                token: SY,
                net_input_from_maker: py,
                net_output_to_maker: sy,
                notional_volume: sy,
                py_index: &index,
            };
            assert_eq!(
                book(18).trade(&fill, BLOCK_NS),
                None,
                "{order_type} {py} {sy}"
            );
        }
    }
}
