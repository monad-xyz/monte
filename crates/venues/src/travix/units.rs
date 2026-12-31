//! Exact price tick, quantity step, and order limit validation for Travix.

use super::MarketDefinition;
use crate::units::DecimalStep;
use monte_execution::RejectReason;

#[derive(Clone, Debug)]
pub(crate) struct MarketUnits {
    pub(crate) price_tick: DecimalStep,
    pub(crate) quantity_step: DecimalStep,
    pub(crate) min_quantity: Option<f64>,
    pub(crate) max_quantity: Option<f64>,
    pub(crate) min_notional: Option<f64>,
}

impl MarketUnits {
    pub(crate) fn new(definition: &MarketDefinition) -> Result<Self, String> {
        let price_tick = DecimalStep::parse(&definition.price_tick, "Travix", "price_tick")?;
        let quantity_step =
            DecimalStep::parse(&definition.quantity_step, "Travix", "quantity_step")?;
        let parse_opt = |raw: &Option<String>, label: &str| -> Result<Option<f64>, String> {
            match raw.as_deref() {
                None => Ok(None),
                Some(text) => {
                    let val: f64 = text
                        .parse()
                        .map_err(|_| format!("invalid Travix {label} {text:?}"))?;
                    if !val.is_finite() || val < 0.0 {
                        return Err(format!("invalid Travix {label} {text:?}"));
                    }
                    Ok(Some(val))
                }
            }
        };
        Ok(Self {
            price_tick,
            quantity_step,
            min_quantity: parse_opt(&definition.min_quantity, "min_quantity")?,
            max_quantity: parse_opt(&definition.max_quantity, "max_quantity")?,
            min_notional: parse_opt(&definition.min_notional, "min_notional")?,
        })
    }

    /// Startup check: the strategy's configured tick must match the venue's
    /// `price_tick` (or be a positive whole multiple of it).
    pub(crate) fn check_tick_size(&self, tick_size: f64) -> Result<(), String> {
        if !tick_size.is_finite() || tick_size <= 0.0 {
            return Err(format!("invalid tick_size {tick_size}"));
        }
        let ratio = tick_size / self.price_tick.value();
        let rounded = ratio.round();
        if rounded < 1.0 || (ratio - rounded).abs() > 1e-6 * rounded {
            return Err(format!(
                "configured tick_size {tick_size} is not a positive multiple of Travix price_tick {}",
                self.price_tick.value()
            ));
        }
        Ok(())
    }

    pub(crate) fn format_price(&self, price: f64) -> Result<String, RejectReason> {
        self.price_tick
            .format_positive(price, "price")
            .map_err(RejectReason::InvalidPrice)
    }

    pub(crate) fn format_quantity(&self, quantity: f64) -> Result<String, RejectReason> {
        let formatted = self
            .quantity_step
            .format_positive(quantity, "quantity")
            .map_err(RejectReason::InvalidSize)?;
        if let Some(min_qty) = self.min_quantity
            && quantity + 1e-12 < min_qty
        {
            return Err(RejectReason::InvalidSize(format!(
                "quantity {quantity} is below Travix min_quantity {min_qty}"
            )));
        }
        if let Some(max_qty) = self.max_quantity
            && quantity - 1e-12 > max_qty
        {
            return Err(RejectReason::InvalidSize(format!(
                "quantity {quantity} exceeds Travix max_quantity {max_qty}"
            )));
        }
        Ok(formatted)
    }

    pub(crate) fn check_min_notional(&self, price: f64, quantity: f64) -> Result<(), RejectReason> {
        if let Some(min_notional) = self.min_notional {
            let notional = price * quantity;
            if notional + 1e-9 < min_notional {
                return Err(RejectReason::BelowMinimumValue(format!(
                    "order notional {notional:.6} is below Travix min_notional {min_notional}"
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::travix::DEFINITION_SCHEMA_VERSION;

    fn btc_def() -> MarketDefinition {
        MarketDefinition {
            schema_version: DEFINITION_SCHEMA_VERSION,
            instrument: "TRAVIX.BTCUSDCP".into(),
            pair_id: 1,
            venue_symbol: "BTC-USDC".into(),
            base: "BTC".into(),
            quote: "USDC".into(),
            price_tick: "0.1".into(),
            quantity_step: "0.0001".into(),
            min_quantity: Some("0.001".into()),
            max_quantity: Some("15".into()),
            min_notional: Some("50".into()),
            max_leverage: Some(100),
            default_leverage: Some(20),
        }
    }

    #[test]
    fn validates_tick_quantity_and_min_notional() {
        let units = MarketUnits::new(&btc_def()).unwrap();
        units.check_tick_size(0.1).unwrap();
        units.check_tick_size(0.5).unwrap();
        assert!(units.check_tick_size(0.05).is_err());

        assert_eq!(units.format_price(46700.1).unwrap(), "46700.1");
        assert!(matches!(
            units.format_price(46700.15),
            Err(RejectReason::InvalidPrice(_))
        ));

        assert_eq!(units.format_quantity(0.0015).unwrap(), "0.0015");
        assert!(matches!(
            units.format_quantity(0.0005),
            Err(RejectReason::InvalidSize(_))
        ));
        assert!(matches!(
            units.format_quantity(20.0),
            Err(RejectReason::InvalidSize(_))
        ));

        units.check_min_notional(50000.0, 0.001).unwrap();
        assert!(matches!(
            units.check_min_notional(40000.0, 0.001),
            Err(RejectReason::BelowMinimumValue(_))
        ));
    }
}
