//! Orders in `PT` and `YT` on the one book of a `PENDLELOB` market, whose price
//! is an implied yield.
//!
//! Buying yield means buying `YT` or selling `PT`. A Pendle maker signs a fixed
//! rate, so an order of ours rests at the yield its price had when it was sent,
//! and fills at the price of that yield when the trade settles. A taker names
//! token amounts, so an IOC keeps its limit as a price and takes each level at
//! the price the level's yield has on arrival.
//!
//! Pendle shows each maker's yield rounded to a step, normally 0.001%: down for
//! makers who buy yield and up for those who sell it. Queues follow those
//! levels, while our own orders keep their exact yield among themselves.

use super::{LevelQueuePosition, OrderBookExchangeSimulator, QueueModel};
use crate::config::PendleLobRules;
use crate::orders::SimulatedOrder;
use crate::util::{QTY_EPSILON, limit_price_crosses_resting, opposite_side};
use monte_core::{InstrumentId, Side, Timestamp, yield_token_price};
use monte_venues::pendle::definition::PendleTokenKind;
use std::ops::RangeInclusive;

/// Seconds per Pendle 365-day year (`MarketMathCore.IMPLIED_RATE_TIME`), in ns.
const YEAR_NS: f64 = 365.0 * 86_400.0 * 1_000_000_000.0;
/// Coarsest raw token unit. The contract settles whole units, so a price
/// computed from a small quantity can miss its yield by a few of them.
const TOKEN_UNIT: f64 = 1e-6;
/// Most decimals whose whole units an `f64` amount can hold.
const MAX_ROUNDED_DECIMALS: u8 = 8;
/// Float noise of a yield computed from a price, in steps.
const STEP_NOISE: f64 = 1e-6;

/// One market's book, in implied yield.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct YieldBook {
    pub(super) expiry_ns: Timestamp,
    /// Steps of the displayed yield in a yield of 1 (100%).
    steps: f64,
    /// Raw units of one token, where amounts settle in units `f64` can hold.
    units_per_token: Option<f64>,
    /// Whether the market's token decimals are known.
    known_decimals: bool,
}

/// An order of ours in `PT` or `YT`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct YieldOrder {
    pub(super) token: PendleTokenKind,
    /// When it was sent, which fixes its yield.
    pub(super) priced_at: Timestamp,
    pub(super) implied_yield: f64,
}

/// An on-chain fill of a maker, for our orders at its level.
#[derive(Clone, Copy, Debug)]
pub(super) struct YieldPrint {
    pub(super) implied_yield: f64,
    /// The time of its block, whose prices it settled at.
    pub(super) block: Timestamp,
    /// How far rounding can put `implied_yield` from the maker's.
    pub(super) error: f64,
}

/// The side of the book that an order on `side` of `token` takes: `YT` is the
/// yield itself, and selling `PT` buys yield.
pub(super) fn book_side(token: PendleTokenKind, side: Side) -> Side {
    match token {
        PendleTokenKind::Pt => opposite_side(side),
        PendleTokenKind::Yt => side,
    }
}

impl YieldBook {
    /// The book `instrument` names, or `None` if it is not a `PENDLELOB` market.
    pub(super) fn of(instrument: &InstrumentId, rules: Option<PendleLobRules>) -> Option<Self> {
        let expiry_ns = market_expiry_ns(instrument)?;
        let known_decimals = rules.is_some();
        let rules = rules.unwrap_or_default();
        Some(Self {
            expiry_ns,
            steps: 10_f64.powi(i32::from(rules.precision_decimal) + 2),
            units_per_token: (rules.pt_decimals <= MAX_ROUNDED_DECIMALS)
                .then(|| 10_f64.powi(i32::from(rules.pt_decimals))),
            known_decimals,
        })
    }

    pub(super) fn units_per_token(self) -> Option<f64> {
        self.units_per_token
    }

    fn years(self, at: Timestamp) -> f64 {
        self.expiry_ns.saturating_sub(at) as f64 / YEAR_NS
    }

    /// The yield at which `token` costs `price` at `at`, from 0, where `PT`
    /// costs 1, to `f64::MAX`, where `YT` does.
    pub(super) fn yield_of(self, token: PendleTokenKind, price: f64, at: Timestamp) -> f64 {
        let ln_pt_price = match token {
            PendleTokenKind::Pt => libm::log(price),
            PendleTokenKind::Yt if price >= 1.0 => f64::NEG_INFINITY,
            PendleTokenKind::Yt => libm::log1p(-price),
        };
        if ln_pt_price >= 0.0 {
            return 0.0;
        }
        libm::expm1(-ln_pt_price / self.years(at)).min(f64::MAX)
    }

    /// What `token` costs at `implied_yield` at `at`.
    pub(super) fn price_of(self, token: PendleTokenKind, implied_yield: f64, at: Timestamp) -> f64 {
        yield_token_price(token == PendleTokenKind::Yt, implied_yield, self.years(at))
    }

    /// How far `price_error` moves a yield computed from a price.
    fn yield_error(self, price_error: f64, implied_yield: f64, at: Timestamp) -> f64 {
        let pt_price = self.price_of(PendleTokenKind::Pt, implied_yield, at);
        price_error / pt_price / self.years(at) * (1.0 + implied_yield)
    }

    /// How far settling whole units can put the yield of a fill from its maker's.
    ///
    /// Pendle sizes a `YT` order by dividing its proceeds by the `YT` price, so
    /// one unit lost on the proceeds is `1 / YT price` units of size. A fill does
    /// not tell whether its maker traded `PT` or `YT`.
    fn settlement_error(self, implied_yield: f64, size: f64, block: Timestamp) -> f64 {
        let unit = match self.units_per_token {
            Some(units) => 1.0 / units / self.price_of(PendleTokenKind::Yt, implied_yield, block),
            None if self.known_decimals => TOKEN_UNIT,
            None => TOKEN_UNIT / self.price_of(PendleTokenKind::Yt, implied_yield, block),
        };
        self.yield_error(2.0 * unit / size + f64::EPSILON, implied_yield, block)
    }

    /// The level that shows a maker on `side` of the book at a yield known to
    /// within `error`.
    pub(super) fn level(self, side: Side, implied_yield: f64, error: f64) -> f64 {
        let steps = implied_yield * self.steps;
        if !steps.is_finite() {
            return implied_yield;
        }
        let error = (error * self.steps + STEP_NOISE).min(0.5);
        let steps = match side {
            Side::Buy => (steps + error).floor(),
            Side::Sell => (steps - error).ceil(),
        };
        // Adding 0 turns the -0 that `ceil` can give into the 0 of a shown level.
        (steps + 0.0) / self.steps
    }

    /// Whether `level` of `side` can hold makers in `range`. Its yield is
    /// rounded, so a maker right at the edge can show one step past it. Large
    /// makers quote there.
    pub(super) fn level_in_range(
        self,
        side: Side,
        level: f64,
        range: &RangeInclusive<f64>,
    ) -> bool {
        const NOISE: f64 = 1e-9;
        let step = 1.0 / self.steps + NOISE;
        let (below, above) = match side {
            Side::Buy => (step, NOISE),
            Side::Sell => (NOISE, step),
        };
        (range.start() - below..=range.end() + above).contains(&level)
    }
}

impl OrderBookExchangeSimulator {
    /// The book side of an order, the price of the level it rests at, and, on a
    /// yield book, its terms there.
    pub(super) fn resting_place(
        &self,
        id: &monte_core::InternalOrderId,
        side: Side,
        price: f64,
        sent: Timestamp,
    ) -> (Side, f64, Option<YieldOrder>) {
        let Some((book, token)) = self.yield_book.zip(token_of(self.instrument_of(id))) else {
            return (side, self.pool_edge(side, price), None);
        };
        let implied_yield = book.yield_of(token, price, sent);
        let side = book_side(token, side);
        (
            side,
            book.level(side, implied_yield, 0.0),
            Some(YieldOrder {
                token,
                priced_at: sent,
                implied_yield,
            }),
        )
    }

    /// The price at which our resting order trades at `at`: its own, or on a
    /// yield book that of its yield by then. Blocks older than the order cannot
    /// have filled it, and would price it past its limit.
    pub(super) fn resting_price_at(&self, order: &SimulatedOrder, at: Timestamp) -> f64 {
        let Some((book, terms)) = self.yield_book.zip(order.yield_order) else {
            return order.price;
        };
        if at <= terms.priced_at || at >= book.expiry_ns {
            return order.price;
        }
        // From the price rather than the yield, which can be too large for `f64`
        // near maturity.
        let years_left = book.years(at) / book.years(terms.priced_at);
        match terms.token {
            PendleTokenKind::Pt => libm::exp(libm::log(order.price) * years_left),
            PendleTokenKind::Yt => -libm::expm1(libm::log1p(-order.price) * years_left),
        }
    }

    /// Take the best level that `side` of the book reaches at `price`, for at most
    /// `quantity`. Returns the quantity taken and its price. On a yield book, both
    /// prices are of the order's own token.
    pub(super) fn aggress_level(
        &mut self,
        side: Side,
        price: f64,
        quantity: f64,
        terms: Option<YieldOrder>,
        timestamp: Timestamp,
    ) -> Option<(f64, f64)> {
        let terms = self.yield_book.zip(terms);
        let limit = match terms {
            Some((book, terms)) => {
                // The limit's own yield, widened by the rounding of two conversions.
                let limit = book.yield_of(terms.token, price, timestamp);
                let noise = book.yield_error(4.0 * f64::EPSILON, limit, timestamp);
                match side {
                    _ if !noise.is_finite() => limit,
                    Side::Buy => limit + noise,
                    Side::Sell => (limit - noise).max(0.0),
                }
            }
            None => price,
        };
        let (key, available) = self.level_book.next_crossed_level(side, limit)?;
        let quantity = available.min(quantity);
        self.level_book.aggress(key, quantity);
        let price = match terms {
            Some((book, terms)) => book.price_of(terms.token, key.price(), timestamp),
            None => key.price(),
        };
        Some((quantity, price))
    }

    /// The level an on-chain fill took from, and what it says about our orders
    /// there.
    ///
    /// Near maturity, or for a small fill, rounding can span several levels. The
    /// nearest shown one that holds the fill is then the likely one.
    pub(super) fn locate_print(
        &self,
        book: YieldBook,
        side: Side,
        implied_yield: f64,
        size: f64,
        block: Timestamp,
    ) -> (f64, YieldPrint) {
        let error = book.settlement_error(implied_yield, size, block);
        let print = YieldPrint {
            implied_yield,
            block,
            error,
        };
        let bounds =
            [-1.0, 1.0].map(|sign| book.level(side, (implied_yield + sign * error).max(0.0), 0.0));
        let level = if bounds[0] == bounds[1] {
            bounds[0]
        } else {
            self.level_book
                .levels_between(side, bounds)
                .filter(|(_, quantity)| *quantity >= size - QTY_EPSILON)
                .map(|(level, _)| level)
                .min_by(|a, b| {
                    (a - implied_yield)
                        .abs()
                        .total_cmp(&(b - implied_yield).abs())
                })
                .unwrap_or_else(|| book.level(side, implied_yield, error))
        };
        (level, print)
    }

    /// Invalidate a `PENDLELOB` or `PENDLE` AMM book once simulated time
    /// reaches or passes maturity, even if no new snapshot arrives.
    pub(super) fn invalidate_if_pendle_expired(&mut self, timestamp: Timestamp) -> bool {
        let expiry_ns = match (self.yield_book, self.queue_model) {
            (Some(book), _) => book.expiry_ns,
            (None, QueueModel::PendleAmm(model)) => model.expiry_ns,
            _ => return false,
        };
        if timestamp < expiry_ns {
            return false;
        }
        self.level_book.invalidate();
        self.pendle_amm.clear();
        for order in self.live_orders.values_mut() {
            order.level_queue = Some(LevelQueuePosition::OutOfView);
        }
        true
    }
}

impl YieldPrint {
    /// Whether the fill proves that a taker had passed `order`, which offered a
    /// better yield on `side` of the book.
    pub(super) fn passed(&self, side: Side, order: YieldOrder) -> bool {
        let offset = self.implied_yield - order.implied_yield;
        match side {
            Side::Buy => offset < -self.error,
            Side::Sell => offset > self.error,
        }
    }

    /// Whether the taker could have filled `order` at the yield it paid.
    pub(super) fn reaches(&self, side: Side, order: YieldOrder) -> bool {
        limit_price_crosses_resting(
            side,
            order.implied_yield,
            match side {
                Side::Buy => self.implied_yield - self.error,
                Side::Sell => self.implied_yield + self.error,
            },
        )
    }
}

/// The token a `PENDLELOB` instrument trades, or `None` for a market's own book.
pub(super) fn token_of(instrument: &InstrumentId) -> Option<PendleTokenKind> {
    parse_pendle_instrument("PENDLELOB.", instrument.as_str()).map(|(token, _)| token)
}

/// The maturity of `PENDLELOB.<chain_id>.<ASSET>_<DDMMMYYYY>_<ADDR6>`.
fn market_expiry_ns(instrument: &InstrumentId) -> Option<Timestamp> {
    let market = instrument.as_str().strip_prefix("PENDLELOB.")?;
    let (chain, symbol) = market.split_once('.')?;
    monte_core::market_expiry_s(chain, symbol)?.checked_mul(1_000_000_000)
}

/// Parse `<prefix><chain_id>.<PT|YT>_<ASSET>_<DDMMMYYYY>_<ADDR6>` into the token
/// and the expiry in UTC seconds.
pub(super) fn parse_pendle_instrument(
    prefix: &str,
    instrument: &str,
) -> Option<(PendleTokenKind, u64)> {
    let (chain, symbol) = instrument.strip_prefix(prefix)?.split_once('.')?;
    let (token, market) = symbol.split_once('_')?;
    let token = match token {
        "PT" => PendleTokenKind::Pt,
        "YT" => PendleTokenKind::Yt,
        _ => return None,
    };
    Some((token, monte_core::market_expiry_s(chain, market)?))
}
