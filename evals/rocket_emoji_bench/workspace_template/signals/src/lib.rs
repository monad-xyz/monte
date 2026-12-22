//! Your own Signals. Register each one in `signal_registry`, give it a Python
//! wrapper in `my_signals.py`, and it works in signal sampling, in strategy
//! simulation and at the venue. `SpreadBps` is an example; see
//! `docs/core-workflow/writing-a-new-signal.md` in the Monte repo.
//!
//! The venue builds every `.rs` file under `src/` except `src/bin/`.

use monte_config::SignalConfig;
use monte_core::{InstrumentId, SignalId};
use monte_feed::FeedBookUpdate;
use monte_signals::{
    BuildError, MutableSignalState, Signal, SignalContext, SignalRegistry, SignalUpdate,
    SignalValue, required_id, required_string_param,
};

/// Every built-in Monte Signal plus the ones defined in this crate.
pub fn signal_registry() -> SignalRegistry {
    let mut registry = SignalRegistry::with_builtins();
    registry.register("SpreadBps", build_spread_bps_signal);
    registry
}

/// Example custom Signal: top-of-book spread in basis points,
/// `10_000 * (ask - bid) / ((bid + ask) / 2)`.
struct SpreadBpsSignal {
    id: SignalId,
    subscriptions: [InstrumentId; 1],
    value: SignalValue,
    is_valid: bool,
}

fn build_spread_bps_signal(config: &SignalConfig) -> Result<Box<dyn Signal>, BuildError> {
    let id = required_id(config)?;
    let instrument = InstrumentId::from(required_string_param(config, "instrument")?);
    Ok(Box::new(SpreadBpsSignal {
        id,
        subscriptions: [instrument],
        value: SignalValue::Number(0.0),
        is_valid: false,
    }))
}

impl MutableSignalState for SpreadBpsSignal {
    fn value_mut(&mut self) -> &mut SignalValue {
        &mut self.value
    }

    fn valid_mut(&mut self) -> &mut bool {
        &mut self.is_valid
    }
}

impl Signal for SpreadBpsSignal {
    fn id(&self) -> &SignalId {
        &self.id
    }

    fn dependencies(&self) -> &[SignalId] {
        &[]
    }

    fn book_update_subscriptions(&self) -> &[InstrumentId] {
        &self.subscriptions
    }

    fn on_book_update(&mut self, _ctx: &SignalContext, event: &FeedBookUpdate) -> SignalUpdate {
        let next = match (event.feed.best_bid(), event.feed.best_ask()) {
            (Some(bid), Some(ask)) if bid.price > 0.0 && ask.price >= bid.price => {
                let mid = 0.5 * (bid.price + ask.price);
                Some((ask.price - bid.price) / mid * 10_000.0)
            }
            _ => None,
        };
        self.set_number_and_validity(next)
    }

    fn value(&self) -> SignalValue {
        self.value.clone()
    }

    fn is_valid(&self) -> bool {
        self.is_valid
    }
}
