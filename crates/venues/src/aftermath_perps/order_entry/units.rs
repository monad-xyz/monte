//! Prices and sizes in the venue's integer units, and its tick and lot grid.
//!
//! An order's price and size are `u64`s with 9 decimals. A price must be a
//! multiple of the market's tick size and a size a multiple of its lot size,
//! both read from the clearing house object
//! (`market_params.core_params.tick_size` and `lot_size`); the contract
//! aborts otherwise.
//!
//! Order entry writes a price or size exactly or refuses it
//! ([`price_to_raw`], [`size_to_raw`]): rounding an order silently would
//! trade something the strategy did not ask for. A strategy that needs to
//! land a computed value on the grid rounds it first, in the direction that
//! never crosses ([`snap_price`], [`snap_size`]).

use monte_core::Side;
use monte_execution::RejectReason;

/// Decimals of a raw price and of a raw size.
pub const RAW_DECIMALS: u32 = 9;

/// The contract refuses a price of zero or at or above this
/// (`place_limit_order`, abort 3900): the top bit of an order ID tells the
/// sides apart, so a price must fit below it.
pub const PRICE_LIMIT: u64 = 1 << 63;

/// A market's price and size grid, in raw units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    pub tick_size: u64,
    pub lot_size: u64,
}

/// Below this many whole units (2^23), the gap between neighbouring `f64`s
/// is under one raw unit (1e-9), so every raw value has an `f64` of its own:
/// prices up to 8,388,608 and sizes up to 8,388,608 base units.
pub const EXACT_UNITS_BELOW: u64 = 1 << 23;

/// Below this many raw units, an `f64` within a few units in the last place
/// of a raw value rounds to that value and no other: the error of writing
/// `raw / 1e9` as an `f64` and scaling it back is under `raw * 2^-52`, which
/// is under one half here.
const NEAREST_IS_EXACT_BELOW: f64 = (1u64 << 51) as f64;

/// `value` in raw units, exactly or not at all.
///
/// The value means the shortest decimal that is the same `f64`, which is
/// what Rust prints for it. Below [`EXACT_UNITS_BELOW`] whole units every
/// raw value has an `f64` of its own, so `raw_to_f64(raw)` always comes back
/// as `raw`; above it neighbouring raw values share an `f64`, and the value
/// is read as the decimal that `f64` prints as, still without rounding. A value that needs more than nine decimals (the noise
/// of `f64` arithmetic, as in `0.1 + 0.2`) is taken to its nearest raw unit
/// only where that nearest unit is unambiguous, and only within the few
/// units in the last place that arithmetic leaves; anything else is
/// refused. Nothing is ever rounded by a tick or a lot.
fn to_raw(value: f64) -> Result<u64, String> {
    if !value.is_finite() || value < 0.0 {
        return Err("must be a finite, non-negative number".to_owned());
    }
    if value == 0.0 {
        return Ok(0);
    }
    let text = value.to_string();
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let too_large = || "is too large to write exactly".to_owned();
    if fraction.len() <= RAW_DECIMALS as usize {
        let digits = |part: &str| part.parse::<u128>().map_err(|_| too_large());
        let scale = 10u128.pow(RAW_DECIMALS);
        let fraction_raw = if fraction.is_empty() {
            0
        } else {
            digits(fraction)? * 10u128.pow(RAW_DECIMALS - fraction.len() as u32)
        };
        let raw = digits(whole)?
            .checked_mul(scale)
            .and_then(|raw| raw.checked_add(fraction_raw))
            .ok_or_else(too_large)?;
        return u64::try_from(raw).map_err(|_| too_large());
    }
    let scaled = value * 10f64.powi(RAW_DECIMALS as i32);
    if scaled >= NEAREST_IS_EXACT_BELOW {
        return Err(too_large());
    }
    let raw = scaled.round();
    // Scaling a decimal costs at most a few units in the last place.
    if (scaled - raw).abs() > scaled * 4.0 * f64::EPSILON {
        return Err(format!("has more than {RAW_DECIMALS} decimal places"));
    }
    Ok(raw as u64)
}

/// `price` in raw units, if it is on the market's tick.
pub fn price_to_raw(price: f64, grid: Grid) -> Result<u64, RejectReason> {
    let invalid = |why: String| RejectReason::InvalidPrice(format!("price {price} {why}"));
    let raw = to_raw(price).map_err(invalid)?;
    let raw = Some(raw)
        .filter(|raw| (1..PRICE_LIMIT).contains(raw))
        .ok_or_else(|| invalid("is outside the venue's price range".to_owned()))?;
    if grid.tick_size == 0 || raw % grid.tick_size != 0 {
        return Err(invalid(format!(
            "is not a multiple of the tick size {}",
            crate::units::decimal_text(u128::from(grid.tick_size), RAW_DECIMALS)
        )));
    }
    Ok(raw)
}

/// `size` in raw units, if it is a positive multiple of the market's lot.
pub fn size_to_raw(size: f64, grid: Grid) -> Result<u64, RejectReason> {
    let invalid = |why: String| RejectReason::InvalidSize(format!("size {size} {why}"));
    let raw = to_raw(size).map_err(invalid)?;
    let raw = Some(raw)
        .filter(|raw| *raw > 0)
        .ok_or_else(|| invalid("is not a positive size".to_owned()))?;
    if grid.lot_size == 0 || raw % grid.lot_size != 0 {
        return Err(invalid(format!(
            "is not a multiple of the lot size {}",
            crate::units::decimal_text(u128::from(grid.lot_size), RAW_DECIMALS)
        )));
    }
    Ok(raw)
}

/// A raw price as a decimal.
pub fn raw_to_f64(raw: u64) -> f64 {
    raw as f64 / 1e9
}

/// The nearest tick that does not make the order more aggressive: a bid
/// rounds down and an ask rounds up, so a snapped quote never crosses a book
/// the unsnapped one would not.
pub fn snap_price(raw: u64, tick_size: u64, side: Side) -> u64 {
    if tick_size == 0 {
        return raw;
    }
    let down = raw - raw % tick_size;
    match side {
        Side::Buy => down,
        Side::Sell if down == raw => raw,
        Side::Sell => down.saturating_add(tick_size),
    }
}

/// The largest multiple of the lot size at or below `raw`: a snapped order
/// is never larger than the one asked for. Zero when `raw` is under one lot.
pub fn snap_size(raw: u64, lot_size: u64) -> u64 {
    if lot_size == 0 {
        return raw;
    }
    raw - raw % lot_size
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The grid of a mainnet market, read from its clearing house object on
    /// 2026-12-09: both 10000 raw, which is 0.00001.
    const GRID: Grid = Grid {
        tick_size: 10_000,
        lot_size: 10_000,
    };

    #[test]
    fn a_price_on_the_tick_is_written_exactly() {
        assert_eq!(price_to_raw(1.35562, GRID), Ok(1_355_620_000));
        assert_eq!(price_to_raw(0.00001, GRID), Ok(10_000));
        assert_eq!(price_to_raw(2.0, GRID), Ok(2_000_000_000));
    }

    #[test]
    fn a_price_off_the_tick_is_refused_not_rounded() {
        let reason = price_to_raw(1.355625, GRID).unwrap_err();
        assert_eq!(
            reason,
            RejectReason::InvalidPrice(
                "price 1.355625 is not a multiple of the tick size 0.00001".to_owned()
            )
        );
        assert_eq!(reason.kind(), monte_execution::RejectKind::LocalCheck);
    }

    #[test]
    fn a_price_the_venue_cannot_hold_is_refused() {
        for price in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e-10] {
            assert!(
                matches!(
                    price_to_raw(price, GRID),
                    Err(RejectReason::InvalidPrice(_))
                ),
                "{price}"
            );
        }
        // More than 9 decimals cannot be written at all.
        assert_eq!(
            price_to_raw(1.0000000001, GRID),
            Err(RejectReason::InvalidPrice(
                "price 1.0000000001 has more than 9 decimal places".to_owned()
            ))
        );
    }

    #[test]
    fn a_size_on_the_lot_is_written_exactly() {
        assert_eq!(size_to_raw(36.8835, GRID), Ok(36_883_500_000));
        assert_eq!(size_to_raw(0.00001, GRID), Ok(10_000));
    }

    #[test]
    fn a_size_off_the_lot_or_empty_is_refused() {
        assert_eq!(
            size_to_raw(1.000005, GRID),
            Err(RejectReason::InvalidSize(
                "size 1.000005 is not a multiple of the lot size 0.00001".to_owned()
            ))
        );
        assert_eq!(
            size_to_raw(0.0, GRID),
            Err(RejectReason::InvalidSize(
                "size 0 is not a positive size".to_owned()
            ))
        );
        assert!(matches!(
            size_to_raw(-1.0, GRID),
            Err(RejectReason::InvalidSize(_))
        ));
    }

    #[test]
    fn a_coarser_grid_refuses_what_a_finer_one_takes() {
        let coarse = Grid {
            tick_size: 5_000_000,
            lot_size: 1_000_000_000,
        };
        assert_eq!(price_to_raw(1.355, coarse), Ok(1_355_000_000));
        assert!(price_to_raw(1.356, coarse).is_err());
        assert_eq!(size_to_raw(3.0, coarse), Ok(3_000_000_000));
        assert!(size_to_raw(3.5, coarse).is_err());
    }

    #[test]
    fn a_bid_snaps_down_and_an_ask_snaps_up() {
        let tick = 10_000;
        let off = 1_355_625_000 + 4_321;
        let below = (off / tick) * tick;
        assert_eq!(snap_price(off, tick, Side::Buy), below);
        assert_eq!(snap_price(off, tick, Side::Sell), below + tick);
        // A price already on the tick does not move on either side.
        assert_eq!(snap_price(below, tick, Side::Buy), below);
        assert_eq!(snap_price(below, tick, Side::Sell), below);
        // Whatever comes out is on the tick.
        for side in [Side::Buy, Side::Sell] {
            assert_eq!(snap_price(off, tick, side) % tick, 0);
        }
    }

    #[test]
    fn a_size_snaps_down_and_may_vanish() {
        let lot = 10_000;
        assert_eq!(snap_size(36_883_504_999, lot), (36_883_504_999 / lot) * lot);
        assert_eq!(snap_size(36_883_500_000, lot), 36_883_500_000);
        assert_eq!(snap_size(9_999, lot), 0);
    }

    /// On-grid raw values from one step up to the largest with an `f64` of
    /// its own, spread geometrically, with their neighbours on the grid.
    fn on_grid_values(step: u64) -> Vec<u64> {
        let top = (EXACT_UNITS_BELOW * 1_000_000_000 - 1) / step * step;
        let mut values = vec![step, 2 * step, top - step, top];
        let mut raw = step;
        while raw < top / 3 {
            for neighbour in [raw - step, raw, raw + step] {
                if neighbour > 0 {
                    values.push(neighbour);
                }
            }
            raw = raw / step * 3 * step + step;
        }
        values
    }

    #[test]
    fn every_on_grid_value_survives_the_trip_through_f64() {
        // A strategy snaps a raw value, carries it as an f64, and sends it:
        // the conversion must give back exactly the snapped value.
        for grid in [
            GRID,
            Grid {
                tick_size: 1,
                lot_size: 1,
            },
            Grid {
                tick_size: 5_000_000,
                lot_size: 1_000_000_000,
            },
        ] {
            for raw in on_grid_values(grid.tick_size) {
                assert_eq!(price_to_raw(raw_to_f64(raw), grid), Ok(raw), "price {raw}");
            }
            for raw in on_grid_values(grid.lot_size) {
                assert_eq!(size_to_raw(raw_to_f64(raw), grid), Ok(raw), "size {raw}");
            }
        }
    }

    #[test]
    fn noise_of_f64_arithmetic_lands_on_the_value_it_surrounds() {
        // 0.1 + 0.2 prints as 0.30000000000000004.
        let sum = 0.1 + 0.2;
        assert!(sum.to_string().len() > 11, "{sum}");
        assert_eq!(price_to_raw(sum, GRID), Ok(300_000_000));
        // Ten decimals that are not noise are still refused.
        assert!(matches!(
            price_to_raw(0.3000000001, GRID),
            Err(RejectReason::InvalidPrice(_))
        ));
    }

    #[test]
    fn large_values_are_written_exactly_or_refused() {
        // Past 2^53 raw an f64 cannot hold every raw value, but the shortest
        // decimal of the f64 it does hold is still read exactly; and a value
        // at or above the venue's limit is refused, never wrapped.
        let near_top = PRICE_LIMIT - GRID.tick_size;
        let read = price_to_raw(raw_to_f64(near_top), GRID);
        let shortest = raw_to_f64(near_top).to_string();
        match read {
            Ok(raw) => assert_eq!(raw_to_f64(raw).to_string(), shortest),
            Err(RejectReason::InvalidPrice(_)) => {}
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            price_to_raw(raw_to_f64(PRICE_LIMIT), GRID),
            Err(RejectReason::InvalidPrice(_))
        ));
        assert!(matches!(
            size_to_raw(1e300, GRID),
            Err(RejectReason::InvalidSize(text)) if text.contains("too large")
        ));
        // Noise far from the decimal point is not rounded away.
        let noisy = raw_to_f64(1u64 << 52) + 1e-9;
        if noisy
            .to_string()
            .split_once('.')
            .map_or(0, |(_, f)| f.len())
            > 9
        {
            assert!(size_to_raw(noisy, GRID).is_err());
        }
    }

    #[test]
    fn snapping_never_makes_an_order_more_aggressive_or_larger() {
        for tick in [1, 10_000, 5_000_000] {
            for raw in on_grid_values(tick)
                .into_iter()
                .flat_map(|raw| [raw, raw + 1, raw + tick / 2, raw.saturating_sub(1)])
                .filter(|raw| *raw > 0)
            {
                let bid = snap_price(raw, tick, Side::Buy);
                let ask = snap_price(raw, tick, Side::Sell);
                let size = snap_size(raw, tick);
                assert!(bid <= raw && raw - bid < tick, "bid {raw} -> {bid}");
                assert!(ask >= raw && ask - raw < tick, "ask {raw} -> {ask}");
                assert!(size <= raw && raw - size < tick, "size {raw} -> {size}");
                assert_eq!((bid % tick, ask % tick, size % tick), (0, 0, 0));
            }
        }
    }

    #[test]
    fn a_snapped_value_passes_the_strict_conversion() {
        let raw = snap_price(1_355_625_000, GRID.tick_size, Side::Sell);
        assert_eq!(price_to_raw(raw_to_f64(raw), GRID), Ok(raw));
        let raw = snap_size(36_883_504_999, GRID.lot_size);
        assert_eq!(size_to_raw(raw_to_f64(raw), GRID), Ok(raw));
    }
}
