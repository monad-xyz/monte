//! Which book an instrument's orders execute against, and what its token costs
//! there when that book is in yield.

use crate::{BookEvent, BookLevel, InstrumentId, Timestamp};

/// Seconds per Pendle 365-day year (`MarketMathCore.IMPLIED_RATE_TIME`), in ns.
const YEAR_NS: f64 = 365.0 * 86_400.0 * 1_000_000_000.0;

/// The book that orders in `instrument` execute against, named by the
/// instrument ID its market data arrives under. Usually that is `instrument`
/// itself. On `PENDLELOB`, orders in a market's `PT` and `YT` share its one
/// book: both `PENDLELOB.143.PT_SUSDE_28JAN2027_9BF15C` and its `YT` execute
/// against `PENDLELOB.143.SUSDE_28JAN2027_9BF15C`. It follows from the ID rather
/// than from a setting, since a wrong one would fill orders against another
/// market.
pub fn execution_book(instrument: &InstrumentId) -> InstrumentId {
    match split_token(instrument) {
        Some((chain, _, market)) => InstrumentId::from(format!("PENDLELOB.{chain}.{market}")),
        None => instrument.clone(),
    }
}

/// The chain, whether the token is a `YT`, and the market of
/// `PENDLELOB.<chain_id>.<PT|YT>_<market>`.
fn split_token(instrument: &InstrumentId) -> Option<(&str, bool, &str)> {
    let (chain, symbol) = instrument
        .as_str()
        .strip_prefix("PENDLELOB.")?
        .split_once('.')?;
    let (token, market) = symbol.split_once('_')?;
    match token {
        "PT" => Some((chain, false, market)),
        "YT" => Some((chain, true, market)),
        _ => None,
    }
}

/// The `PT` or `YT` of a `PENDLELOB` market, whose book is in implied yield.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YieldToken {
    pub is_yt: bool,
    /// UTC seconds.
    pub expiry_s: u64,
}

impl YieldToken {
    /// The token `instrument` trades, or `None` if its book is in its own price.
    pub fn of(instrument: &InstrumentId) -> Option<Self> {
        let (chain, is_yt, market) = split_token(instrument)?;
        Some(Self {
            is_yt,
            expiry_s: market_expiry_s(chain, market)?,
        })
    }

    /// What the token costs at `implied_yield`, `None` from maturity on.
    pub fn price(self, implied_yield: f64, at: Timestamp) -> Option<f64> {
        let left = self
            .expiry_s
            .checked_mul(1_000_000_000)?
            .checked_sub(at)
            .filter(|&left| left > 0)?;
        Some(yield_token_price(
            self.is_yt,
            implied_yield,
            left as f64 / YEAR_NS,
        ))
    }

    /// `book`, which is in yield, as orders in `instrument` meet it: what the
    /// token costs at each level. Who buys yield sells `PT`, so a `PT`'s asks are
    /// the bids of the yield.
    pub fn view(
        self,
        book: &BookEvent,
        instrument: &InstrumentId,
        at: Timestamp,
    ) -> Option<BookEvent> {
        let levels = |levels: &[BookLevel]| {
            levels
                .iter()
                .map(|level| {
                    let price = self.price(level.price, at)?;
                    Some(BookLevel { price, ..*level })
                })
                .collect::<Option<Vec<_>>>()
        };
        let (buy_yield, sell_yield) = (levels(&book.bids)?, levels(&book.asks)?);
        let (bids, asks) = if self.is_yt {
            (buy_yield, sell_yield)
        } else {
            (sell_yield, buy_yield)
        };
        let mut view = BookEvent::new(instrument.clone(), bids, asks);
        view.timestamp = book.timestamp;
        Some(view)
    }
}

/// What a `YT`, or else a `PT`, costs at `implied_yield` with `years` left. Each
/// pair redeems for 1 of the market's asset, so the two add up to 1.
pub fn yield_token_price(is_yt: bool, implied_yield: f64, years: f64) -> f64 {
    let ln_pt_price = -libm::log1p(implied_yield) * years;
    if is_yt {
        // `expm1` keeps the digits of a `YT` price near zero, which `1 - exp`
        // would lose.
        -libm::expm1(ln_pt_price)
    } else {
        libm::exp(ln_pt_price)
    }
}

/// The expiry, in UTC seconds, of the market `<ASSET>_<DDMMMYYYY>_<ADDR6>` on
/// `chain`.
pub fn market_expiry_s(chain: &str, market: &str) -> Option<u64> {
    if chain.is_empty() || !chain.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (market, address) = market.rsplit_once('_')?;
    if address.len() != 6 || !address.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let (asset, date) = market.rsplit_once('_')?;
    (!asset.is_empty())
        .then(|| parse_ddmmmyyyy_utc_seconds(date))
        .flatten()
}

/// Convert `DDMMMYYYY` to `00:00:00 UTC` Unix seconds using Howard Hinnant's
/// civil-from-days inverse (`days_from_civil`).
fn parse_ddmmmyyyy_utc_seconds(raw: &str) -> Option<u64> {
    if raw.len() != 9 || !raw.is_ascii() {
        return None;
    }
    let day: u32 = raw[0..2].parse().ok()?;
    let month: u32 = match &raw[2..5] {
        "JAN" => 1,
        "FEB" => 2,
        "MAR" => 3,
        "APR" => 4,
        "MAY" => 5,
        "JUN" => 6,
        "JUL" => 7,
        "AUG" => 8,
        "SEP" => 9,
        "OCT" => 10,
        "NOV" => 11,
        "DEC" => 12,
        _ => return None,
    };
    let year: i64 = raw[5..9].parse().ok()?;
    if !(1970..=9999).contains(&year) || day == 0 {
        return None;
    }
    let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    if day > max_day {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days_since_epoch = era * 146_097 + (doe as i64) - 719_468;
    u64::try_from(days_since_epoch).ok()?.checked_mul(86_400)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PT: &str = "PENDLELOB.143.PT_SUSDE_28JAN2027_9BF15C";
    const YT: &str = "PENDLELOB.143.YT_SUSDE_28JAN2027_9BF15C";
    const BOOK: &str = "PENDLELOB.143.SUSDE_28JAN2027_9BF15C";
    /// 28 January 2027.
    const EXPIRY_NS: Timestamp = 1_801_094_400_000_000_000;
    const DAY_NS: Timestamp = 86_400_000_000_000;

    #[test]
    fn a_pendle_lob_token_executes_against_its_market() {
        for (instrument, book) in [
            (PT, BOOK),
            (YT, BOOK),
            (BOOK, BOOK),
            (
                "PENDLE.143.PT_SUSDE_28JAN2027_9BF15C",
                "PENDLE.143.PT_SUSDE_28JAN2027_9BF15C",
            ),
            ("KURU2.MONUSDC", "KURU2.MONUSDC"),
        ] {
            assert_eq!(execution_book(&instrument.into()), book.into());
        }
        assert_eq!(YieldToken::of(&BOOK.into()), None);
        assert_eq!(
            YieldToken::of(&"PENDLE.143.PT_SUSDE_28JAN2027_9BF15C".into()),
            None
        );
        for malformed in [
            // 2027 is not a leap year.
            "PENDLELOB.1.PT_WETH_29FEB2027_ABCDEF",
            "PENDLELOB.143.PT_SUSDE_28JAN2027_123",
            "PENDLELOB.143.LP_SUSDE_28JAN2027_9BF15C",
            "PENDLELOB.x.PT_SUSDE_28JAN2027_9BF15C",
            "PENDLELOB.143.PT_28JAN2027_9BF15C",
        ] {
            assert_eq!(YieldToken::of(&malformed.into()), None, "{malformed}");
        }
        let yt = YieldToken::of(&YT.into()).unwrap();
        assert!(yt.is_yt);
        assert_eq!(yt.expiry_s, EXPIRY_NS / 1_000_000_000);
    }

    #[test]
    fn a_token_sees_the_yield_book_in_its_own_price() {
        // A tenth of a year left. Buying yield at 7.1% is selling PT at its price.
        let at = EXPIRY_NS - 73 * DAY_NS / 2;
        let pt_price = |implied_yield: f64| (1.0 + implied_yield).powf(-0.1);
        let mut book = BookEvent::new(
            BOOK,
            vec![BookLevel::new(0.071, 10.0), BookLevel::new(0.070, 20.0)],
            vec![BookLevel::new(0.073, 30.0)],
        );
        book.timestamp = Some(5);
        for (instrument, bids, asks) in [
            (
                PT,
                vec![(pt_price(0.073), 30.0)],
                vec![(pt_price(0.071), 10.0), (pt_price(0.070), 20.0)],
            ),
            (
                YT,
                vec![(1.0 - pt_price(0.071), 10.0), (1.0 - pt_price(0.070), 20.0)],
                vec![(1.0 - pt_price(0.073), 30.0)],
            ),
        ] {
            let instrument = InstrumentId::from(instrument);
            let token = YieldToken::of(&instrument).unwrap();
            let view = token.view(&book, &instrument, at).unwrap();
            assert_eq!((&view.instrument, view.timestamp), (&instrument, Some(5)));
            for (levels, expected) in [(&view.bids, bids), (&view.asks, asks)] {
                assert_eq!(levels.len(), expected.len());
                for (level, (price, quantity)) in levels.iter().zip(expected) {
                    assert!((level.price - price).abs() < 1e-12, "{level:?}");
                    assert_eq!(level.quantity, quantity);
                }
            }
            assert!(token.view(&book, &instrument, EXPIRY_NS).is_none());
        }
    }

    #[test]
    fn dates_follow_the_calendar() {
        const MONTHS: [(&str, u32); 12] = [
            ("JAN", 31),
            ("FEB", 28),
            ("MAR", 31),
            ("APR", 30),
            ("MAY", 31),
            ("JUN", 30),
            ("JUL", 31),
            ("AUG", 31),
            ("SEP", 30),
            ("OCT", 31),
            ("NOV", 30),
            ("DEC", 31),
        ];
        let mut day_number = 19_723;
        for year in 2024..2032 {
            for (month, days) in MONTHS {
                let days = days + u32::from(month == "FEB" && year % 4 == 0);
                for day in 1..=days {
                    assert_eq!(
                        parse_ddmmmyyyy_utc_seconds(&format!("{day:02}{month}{year}")),
                        Some(day_number * 86_400)
                    );
                    day_number += 1;
                }
                for day in [0, days + 1] {
                    let raw = format!("{day:02}{month}{year}");
                    assert_eq!(parse_ddmmmyyyy_utc_seconds(&raw), None, "{raw}");
                }
            }
        }
    }
}
