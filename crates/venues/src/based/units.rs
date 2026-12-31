//! Exact price, quantity, and notional rules for one Based (Atlas) market,
//! delegating decimal quantization and filter checks to the shared
//! Binance-dialect [`crate::binance::units::OrderUnits`].

use super::MarketDefinition;

pub(crate) use crate::binance::units::OrderUnits;

pub(crate) fn units_from_definition(definition: &MarketDefinition) -> Result<OrderUnits, String> {
    OrderUnits::from_filters(
        "Based",
        &definition.symbol,
        &definition.tick_size,
        &definition.step_size,
        definition.min_qty.as_deref(),
        definition.min_notional.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::based::Category;
    use monte_execution::RejectReason;

    fn btc_def() -> MarketDefinition {
        MarketDefinition {
            schema_version: 1,
            category: Category::Perp,
            symbol: "BTCUSDT".into(),
            instrument: "BASED.BTCUSDTP".into(),
            base: "BTC".into(),
            quote: "USDT".into(),
            tick_size: "1".into(),
            step_size: "0.00001".into(),
            min_qty: Some("0.00001".into()),
            min_notional: Some("10".into()),
            atlas_symbol: Some("BTCUSDT-PERP".into()),
            atlas_market_id: Some(1),
        }
    }

    #[test]
    fn formats_and_validates_prices_quantities_and_notional() {
        let units = units_from_definition(&btc_def()).unwrap();
        assert!(units.check_tick_size(1.0).is_ok());
        assert!(units.check_tick_size(0.5).is_err());
        assert_eq!(units.format_price(48500.0).unwrap(), "48500");
        assert!(matches!(
            units.format_price(48500.5),
            Err(RejectReason::InvalidPrice(_))
        ));
        let (steps, qty) = units.format_quantity(0.00123).unwrap();
        assert_eq!(steps, 123);
        assert_eq!(qty, "0.00123");
        assert!(matches!(
            units.format_quantity(0.000001),
            Err(RejectReason::InvalidSize(_))
        ));
        assert!(units.check_notional(48500.0, 0.001).is_ok());
        assert!(matches!(
            units.check_notional(48500.0, 0.0001),
            Err(RejectReason::BelowMinimumValue(_))
        ));
        assert_eq!(units.signed_qty_from_str("-0.00123").unwrap(), -123);
        assert_eq!(units.signed_qty_to_string(-123), "-0.00123");
    }
}
