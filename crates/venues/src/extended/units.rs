//! Price and quantity grid validation and decimal formatting for Extended.

use monte_execution::RejectReason;

#[derive(Clone, Debug)]
pub struct MarketUnits {
    pub price_tick: f64,
    pub price_decimals: usize,
    pub size_step: f64,
    pub size_decimals: usize,
    pub min_order_size: f64,
    pub max_limit_order_value: Option<f64>,
}

impl MarketUnits {
    pub fn from_strings(
        price_tick_str: &str,
        size_step_str: &str,
        min_order_size_str: &str,
        max_limit_order_value_str: Option<&str>,
    ) -> Result<Self, String> {
        let price_tick = parse_positive(price_tick_str, "minPriceChange")?;
        let size_step = parse_positive(size_step_str, "minOrderSizeChange")?;
        let min_order_size = parse_positive(min_order_size_str, "minOrderSize")?;
        let max_limit_order_value = max_limit_order_value_str
            .filter(|s| !s.trim().is_empty())
            .map(|s| parse_positive(s, "maxLimitOrderValue"))
            .transpose()?;
        let price_decimals = decimal_places_of_step(price_tick_str);
        let size_decimals = decimal_places_of_step(size_step_str);
        Ok(Self {
            price_tick,
            price_decimals,
            size_step,
            size_decimals,
            min_order_size,
            max_limit_order_value,
        })
    }

    /// Format and validate an order price against `price_tick`.
    pub fn format_price(&self, price: f64) -> Result<String, RejectReason> {
        if !price.is_finite() || price <= 0.0 {
            return Err(RejectReason::InvalidPrice(format!(
                "non-positive or non-finite price {price}"
            )));
        }
        let ticks = (price / self.price_tick).round();
        let snapped = ticks * self.price_tick;
        let tol = self.price_tick * 1e-6;
        if (price - snapped).abs() > tol || ticks <= 0.0 {
            return Err(RejectReason::InvalidPrice(format!(
                "price {price} is not a multiple of tick {}",
                self.price_tick
            )));
        }
        Ok(format_fixed(snapped, self.price_decimals))
    }

    /// Format and validate an order quantity against `size_step`, `min_order_size`,
    /// and `max_limit_order_value`.
    pub fn format_qty(&self, qty: f64, price: f64) -> Result<String, RejectReason> {
        if !qty.is_finite() || qty <= 0.0 {
            return Err(RejectReason::InvalidSize(format!(
                "non-positive or non-finite qty {qty}"
            )));
        }
        let steps = (qty / self.size_step).round();
        let snapped = steps * self.size_step;
        let tol = self.size_step * 1e-6;
        if (qty - snapped).abs() > tol || steps <= 0.0 {
            return Err(RejectReason::InvalidSize(format!(
                "qty {qty} is not a multiple of step {}",
                self.size_step
            )));
        }
        if snapped + tol < self.min_order_size {
            return Err(RejectReason::InvalidSize(format!(
                "qty {snapped} is below minOrderSize {}",
                self.min_order_size
            )));
        }
        if let Some(max_val) = self.max_limit_order_value {
            let notional = snapped * price;
            if notional > max_val * (1.0 + 1e-9) {
                return Err(RejectReason::InvalidSize(format!(
                    "order value {notional} exceeds maxLimitOrderValue {max_val}"
                )));
            }
        }
        Ok(format_fixed(snapped, self.size_decimals))
    }
}

pub fn decimal_places_of_step(step: &str) -> usize {
    let trimmed = step.trim();
    let (mantissa, exp): (&str, i32) = match trimmed.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.trim().parse::<i32>().unwrap_or(0)),
        None => (trimmed, 0),
    };
    let frac_len = match mantissa.split_once('.') {
        Some((_, frac)) => frac.trim_end_matches('0').len() as i32,
        None => 0,
    };
    (frac_len - exp).max(0) as usize
}

fn parse_positive(raw: &str, name: &str) -> Result<f64, String> {
    let v: f64 = raw
        .trim()
        .parse()
        .map_err(|err| format!("invalid Extended {name} {raw:?}: {err}"))?;
    if !v.is_finite() || v <= 0.0 {
        return Err(format!("Extended {name} must be positive, got {raw:?}"));
    }
    Ok(v)
}

fn format_fixed(value: f64, decimals: usize) -> String {
    let s = format!("{value:.decimals$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_formats_price_and_qty() {
        let u = MarketUnits::from_strings("0.1", "0.00001", "0.0001", Some("15000000")).unwrap();
        assert_eq!(u.format_price(46704.5).unwrap(), "46704.5");
        assert_eq!(u.format_price(46704.0).unwrap(), "46704");
        assert!(matches!(
            u.format_price(46704.05),
            Err(RejectReason::InvalidPrice(_))
        ));
        assert_eq!(u.format_qty(0.001, 46704.0).unwrap(), "0.001");
        assert!(matches!(
            u.format_qty(0.00005, 46704.0),
            Err(RejectReason::InvalidSize(_))
        ));
        assert!(matches!(
            u.format_qty(0.001005, 46704.0),
            Err(RejectReason::InvalidSize(_))
        ));
    }
}
