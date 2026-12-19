use super::{Result, error};
use crate::evm::abi::word_to_u128;
pub(crate) use crate::evm::abi::{
    Word, encode_call as call, keccak_signature as signature, uint_word as uint,
};
use crate::evm::hex::parse_contract_address;
use monte_core::{InstrumentId, Side};
use monte_execution::{ExecutionError, RejectReason};
use num_bigint::BigUint;
use num_traits::{ToPrimitive, Zero};

/// An address as an ABI word. Crystal never addresses the zero account, so it
/// is refused here rather than sent.
pub(crate) fn address(value: &str) -> Result<Word> {
    let raw = parse_contract_address(value)?;
    let mut word = [0; 32];
    word[12..].copy_from_slice(&raw);
    Ok(word)
}
pub(crate) fn read_uint(word: &[u8]) -> Result<u128> {
    word_to_u128(word).ok_or_else(|| error("ABI integer exceeds u128"))
}

#[derive(Clone, Debug)]
pub struct CrystalMarketParams {
    pub instrument: InstrumentId,
    pub market_address: String,
    pub base_decimals: u8,
    pub quote_decimals: u8,
    pub scale_factor: u128,
    pub tick_size: u128,
    pub max_price: u128,
    /// Minimum quote-token collateral in smallest units.
    pub min_size: u128,
    pub market_type: u64,
}

impl CrystalMarketParams {
    pub fn validate(&self) -> Result<()> {
        address(&self.market_address)?;
        if !self.instrument.as_str().starts_with("CRYSTAL.")
            || self.base_decimals > 38
            || self.quote_decimals > 38
            || self.scale_factor == 0
            || self.tick_size == 0
            || self.max_price == 0
            || self.max_price >= (1u128 << 80)
        {
            return Err(error("invalid Crystal market parameters"));
        }
        Ok(())
    }

    pub fn raw_price(&self, price: f64) -> Result<u128> {
        self.validate()?;
        let raw = scaled(
            price,
            BigUint::from(self.scale_factor) * ten(self.quote_decimals),
            ten(self.base_decimals),
        )?;
        if raw == 0 || raw >= self.max_price || raw % self.tick_size != 0 {
            return Err(error("Crystal price is outside bounds or off tick"));
        }
        if self.market_type != 0 {
            let ticks = raw / self.tick_size;
            let digits = ticks.to_string().len();
            if digits > 5 && !ticks.is_multiple_of(10u128.pow((digits - 5) as u32)) {
                return Err(error("Crystal price exceeds five significant figures"));
            }
        }
        Ok(raw)
    }

    pub fn raw_base(&self, quantity: f64) -> Result<u128> {
        self.validate()?;
        let value = scaled(quantity, ten(self.base_decimals), BigUint::from(1u8))?;
        if value == 0 || value >= (1u128 << 112) {
            return Err(error("Crystal size exceeds uint112 or is zero"));
        }
        Ok(value)
    }

    pub fn resting_size(&self, side: Side, price: u128, base: u128) -> Result<u128> {
        let numerator = BigUint::from(base) * BigUint::from(price);
        let scale = BigUint::from(self.scale_factor);
        let quote = (&numerator / &scale)
            .to_u128()
            .ok_or_else(|| error("quote size overflow"))?;
        if quote < self.min_size {
            return Err(ExecutionError::rejecting(RejectReason::BelowMinimumValue(
                "Crystal order is below minimum quote size".to_owned(),
            )));
        }
        if side == Side::Buy && !(&numerator % scale).is_zero() {
            return Err(error(
                "buy quantity is not representable in quote collateral units",
            ));
        }
        let size = if side == Side::Buy { quote } else { base };
        if size == 0 || size >= (1u128 << 112) {
            return Err(error("Crystal collateral exceeds uint112"));
        }
        Ok(size)
    }

    pub(crate) fn price(&self, raw: u128) -> f64 {
        raw as f64 / self.scale_factor as f64
            * 10f64.powi(self.base_decimals as i32 - self.quote_decimals as i32)
    }
    pub(crate) fn base(&self, raw: u128) -> f64 {
        raw as f64 / 10f64.powi(self.base_decimals as i32)
    }
    pub(crate) fn quote(&self, raw: u128) -> f64 {
        raw as f64 / 10f64.powi(self.quote_decimals as i32)
    }
}

fn ten(decimals: u8) -> BigUint {
    BigUint::from(10u8).pow(decimals as u32)
}

// Convert the decimal at 15 significant digits, not a rounded f64 product.
// Arithmetic such as rounding to a tick leaves noise past that point
// (0.020854 arrives as 0.020853999999999998), which the shortest decimal
// representation keeps; 15 digits drops it without changing any value an f64
// can carry exactly. Reject fractional raw units instead of silently changing
// order intent.
fn scaled(value: f64, numerator: BigUint, denominator: BigUint) -> Result<u128> {
    if !value.is_finite() || value <= 0.0 {
        return Err(error("price and quantity must be positive and finite"));
    }
    let text = format!("{value:.14e}");
    let (mantissa, exponent) = text
        .split_once(['e', 'E'])
        .map_or((text.as_str(), 0), |(m, e)| (m, e.parse::<i32>().unwrap()));
    let fractional = mantissa.split_once('.').map_or(0, |(_, f)| f.len() as i32);
    let digits = mantissa.replace('.', "");
    let mut top = digits
        .parse::<BigUint>()
        .map_err(|_| error("invalid decimal"))?
        * numerator;
    let mut bottom = denominator;
    let shift = exponent - fractional;
    if shift >= 0 {
        top *= BigUint::from(10u8).pow(shift as u32);
    } else {
        bottom *= BigUint::from(10u8).pow((-shift) as u32);
    }
    if !(&top % &bottom).is_zero() {
        return Err(error("value is not an exact token or price unit"));
    }
    (top / bottom)
        .to_u128()
        .ok_or_else(|| error("raw value exceeds u128"))
}

/// Monad charges the gas limit, not gas used, so these track `eth_estimateGas`
/// on MON/USDC (October 2026, at most ~162k for a limit, ~135k for a replace,
/// ~122k for a cancel) with headroom for a cold price level. IOC was not
/// measured on Crystal; it takes KURU2's one-level IOC limit.
const LIMIT_GAS: u64 = 350_000;
const REPLACE_GAS: u64 = 350_000;
const CANCEL_GAS: u64 = 250_000;
const IOC_GAS: u64 = 600_000;

/// One `batchOrders` transaction: the call itself, and each limit and cancel
/// in it. At least 1.6 times `eth_estimateGas` for every batch measured on a
/// testnet market (December 2026), the margin a single limit has there (221k
/// estimated). The costliest limit opens a price level nothing has rested at,
/// hundreds of ticks from the next: 307k for two, 910k for twelve, 4.44M for
/// 52, 8.72M for a hundred. Cancels: 229k for two, 450k for twelve, 2.53M for
/// a hundred. A re-quote of 26 cancels and 26 such limits: 2.89M.
const BATCH_GAS: u64 = 300_000;
const BATCH_LIMIT_GAS: u64 = 140_000;
const BATCH_CANCEL_GAS: u64 = 40_000;
/// The most actions sent in one `batchOrders` transaction: a gas limit of
/// 14.3M when every one is a limit.
pub(crate) const MAX_BATCH_ACTIONS: usize = 100;

/// One action of a `batchOrders` call. Each is sent with
/// `isRequireSuccess = false`: an order that does not rest, or a cancel that
/// finds nothing, is skipped without reverting the others.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BatchAction {
    Limit {
        side: Side,
        price: u128,
        size: u128,
        cloid: u16,
    },
    Cancel {
        cloid: u16,
    },
}

/// Explicit raw-unit contract calls. user=0 acts as the signing account.
/// Only deposited balances or wallet balances are used; never router slot 0.
pub enum CrystalCall {
    Limit {
        side: Side,
        price: u128,
        size: u128,
        cloid: u16,
    },
    Ioc {
        side: Side,
        price: u128,
        base_size: u128,
    },
    Cancel {
        cloid: u16,
    },
    Replace {
        cloid: u16,
        price: u128,
        size: u128,
    },
    /// Limits and cancels in one transaction.
    Batch(Vec<BatchAction>),
}

impl CrystalCall {
    /// The gas limit to send this call with.
    pub fn gas_limit(&self) -> u64 {
        match self {
            Self::Limit { .. } => LIMIT_GAS,
            Self::Ioc { .. } => IOC_GAS,
            Self::Cancel { .. } => CANCEL_GAS,
            Self::Replace { .. } => REPLACE_GAS,
            Self::Batch(actions) => actions.iter().fold(BATCH_GAS, |gas, action| {
                gas + match action {
                    BatchAction::Limit { .. } => BATCH_LIMIT_GAS,
                    BatchAction::Cancel { .. } => BATCH_CANCEL_GAS,
                }
            }),
        }
    }

    pub fn encode(&self, market: &str, deposited_balances: bool) -> Result<Vec<u8>> {
        let market = address(market)?;
        let internal = u128::from(deposited_balances);
        let zero = uint(0);
        let check_cloid = |id: u16| {
            if (1..=1023).contains(&id) {
                Ok(id as u128)
            } else {
                Err(error("cloid must be 1..1023"))
            }
        };
        if let Self::Batch(actions) = self {
            if actions.is_empty() || actions.len() > MAX_BATCH_ACTIONS {
                return Err(error("Crystal batch is empty or holds too many actions"));
            }
            // batchOrders(market, actions, options, deadline, referrer, user):
            // the array is the only dynamic argument, so it follows the six
            // head words. Each action is (isRequireSuccess, action, param1,
            // param2, param3): 1 cancels by cloid, 2 rests a bid, 3 an ask.
            let mut words = vec![
                market,
                uint(6 * 32),
                uint(internal << 52),
                uint(u128::from(u64::MAX)),
                zero,
                zero,
                uint(actions.len() as u128),
            ];
            for action in actions {
                let (code, price, size, cloid) = match *action {
                    BatchAction::Limit {
                        side,
                        price,
                        size,
                        cloid,
                    } => (if side == Side::Buy { 2 } else { 3 }, price, size, cloid),
                    BatchAction::Cancel { cloid } => (1, 0, 0, cloid),
                };
                words.extend([
                    zero,
                    uint(code),
                    uint(price),
                    uint(size),
                    uint(check_cloid(cloid)?),
                ]);
            }
            return Ok(call(
                "batchOrders(address,(bool,uint256,uint256,uint256,uint256)[],uint256,uint256,address,address)",
                &words,
            ));
        }
        Ok(match *self {
            Self::Limit {
                side,
                price,
                size,
                cloid,
            } => call(
                "limitOrder(address,bool,uint256,uint256,uint256,address)",
                &[
                    market,
                    uint(u128::from(side == Side::Buy)),
                    uint((check_cloid(cloid)? << 44) | (internal << 60)),
                    uint(price),
                    uint(size),
                    zero,
                ],
            ),
            Self::Ioc {
                side,
                price,
                base_size,
            } => call(
                "marketOrder(address,bool,bool,uint256,uint256,uint256,uint256,address,address)",
                // Exact output for buys, exact input for sells: size is always base.
                // STP=2 cancels the taker; it cannot cancel another tracked maker.
                &[
                    market,
                    uint(u128::from(side == Side::Buy)),
                    uint(u128::from(side == Side::Sell)),
                    uint((2u128 << 56) | (internal << 68)),
                    zero,
                    uint(base_size),
                    uint(price),
                    zero,
                    zero,
                ],
            ),
            Self::Cancel { cloid } => call(
                "cancelOrder(address,uint256,uint256,uint256,address)",
                &[
                    market,
                    uint(internal << 48),
                    zero,
                    uint(check_cloid(cloid)?),
                    zero,
                ],
            ),
            Self::Batch(_) => unreachable!("encoded above"),
            Self::Replace { cloid, price, size } => call(
                "replaceOrder(address,uint256,uint256,uint256,uint256,uint256,address,address)",
                &[
                    market,
                    uint(internal << 60),
                    zero,
                    uint(check_cloid(cloid)?),
                    uint(price),
                    uint(size),
                    zero,
                    zero,
                ],
            ),
        })
    }
}
