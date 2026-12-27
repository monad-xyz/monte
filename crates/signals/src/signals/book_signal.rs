//! Numeric signals that read either the feed or the graph's shared book
//! with the strategy's own orders removed. Each is invalid while the runtime
//! holds its feed stale or gapped (`Feed::is_marked`); it reads an unseeded
//! book as it is.

use monte_config::SignalConfig;
use monte_core::{InstrumentId, SignalId};
use monte_feed::{Feed, FeedBookUpdate, FeedMultiLevelBookUpdate};

use crate::own_orders::{AdjustedBook, raw_depth};
use crate::{
    BookReach, BuildError, Signal, SignalContext, SignalUpdate, SignalValue, required_id,
    required_string_param,
};

pub(super) trait BookReader {
    fn read(&self, feed: &Feed) -> Option<f64>;
    fn read_adjusted(&self, book: &AdjustedBook) -> Option<f64>;

    fn adjusted_depth(&self) -> [usize; 2] {
        [1, 1]
    }
}

// Select the book at construction so the default callback compiles down
// to a direct feed read without a subscription check.
struct BookSignal<R, const EXCLUDE_OWN: bool> {
    id: SignalId,
    instrument: InstrumentId,
    reader: R,
    value: f64,
    valid: bool,
    /// `!Feed::is_marked` at the last book update, for an own-order update,
    /// which brings no feed to ask.
    feed_valid: bool,
}

pub(super) fn build<R: BookReader + 'static>(
    config: &SignalConfig,
    reader: R,
    exclude_own_orders: bool,
) -> Result<Box<dyn Signal>, BuildError> {
    if exclude_own_orders {
        Ok(Box::new(BookSignal::<R, true>::new(config, reader)?))
    } else {
        Ok(Box::new(BookSignal::<R, false>::new(config, reader)?))
    }
}

impl<R: BookReader, const EXCLUDE_OWN: bool> BookSignal<R, EXCLUDE_OWN> {
    fn new(config: &SignalConfig, reader: R) -> Result<Self, BuildError> {
        Ok(Self {
            id: required_id(config)?,
            instrument: required_string_param(config, "instrument")?.into(),
            reader,
            value: 0.0,
            valid: false,
            feed_valid: false,
        })
    }

    fn update(&mut self, ctx: &SignalContext, feed: &Feed) -> SignalUpdate {
        self.feed_valid = !feed.is_marked();
        let next = if !self.feed_valid {
            None
        } else if EXCLUDE_OWN {
            self.reader
                .read_adjusted(&ctx.adjusted_books[&self.instrument])
        } else {
            self.reader.read(feed)
        };
        self.set_number(next)
    }

    // Keep the last numeric value through invalidation, as MutableSignalState does.
    fn set_number(&mut self, next: Option<f64>) -> SignalUpdate {
        let valid = next.is_some();
        let value = next.unwrap_or(self.value);
        let update = SignalUpdate {
            value_dirty: self.value != value,
            validity_changed: self.valid != valid,
        };
        self.value = value;
        self.valid = valid;
        update
    }
}

impl<R: BookReader, const EXCLUDE_OWN: bool> Signal for BookSignal<R, EXCLUDE_OWN> {
    fn id(&self) -> &SignalId {
        &self.id
    }

    fn dependencies(&self) -> &[SignalId] {
        &[]
    }

    fn book_update_subscriptions(&self) -> &[InstrumentId] {
        std::slice::from_ref(&self.instrument)
    }

    fn own_resting_order_subscriptions(&self) -> &[InstrumentId] {
        if EXCLUDE_OWN {
            self.book_update_subscriptions()
        } else {
            &[]
        }
    }

    fn adjusted_depth(&self) -> [usize; 2] {
        self.reader.adjusted_depth()
    }

    fn book_reach(&self) -> BookReach {
        let [bid, ask] = self.reader.adjusted_depth();
        let levels = bid.max(ask);
        if EXCLUDE_OWN {
            BookReach {
                own_levels: raw_depth(levels) - levels,
                ..BookReach::levels(raw_depth(levels))
            }
        } else {
            BookReach::levels(levels)
        }
    }

    fn on_book_update(&mut self, ctx: &SignalContext, event: &FeedBookUpdate) -> SignalUpdate {
        self.update(ctx, event.feed)
    }

    fn on_multi_level_book_update(
        &mut self,
        ctx: &SignalContext,
        event: &FeedMultiLevelBookUpdate,
    ) -> SignalUpdate {
        self.update(ctx, event.feed)
    }

    fn on_own_resting_orders_update(
        &mut self,
        ctx: &SignalContext,
        instrument: &InstrumentId,
    ) -> SignalUpdate {
        let next = if self.feed_valid {
            self.reader.read_adjusted(&ctx.adjusted_books[instrument])
        } else {
            None
        };
        self.set_number(next)
    }

    fn value(&self) -> SignalValue {
        SignalValue::Number(self.value)
    }

    fn is_valid(&self) -> bool {
        self.valid
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::{apply_book_from_levels, assert_notification, signal_config};
    use crate::{SignalGraph, SignalRegistry, SignalValue};
    use monte_core::SignalId;
    use monte_feed::{Feed, FeedBookLevel, FeedBookUpdate};
    use serde_json::json;

    #[test]
    fn direct_readers_skip_adjusted_books_and_retain_values_while_invalid() {
        let instrument = ("instrument", json!("EX.A"));
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config("Midpoint:m", "Midpoint", vec![instrument.clone()]),
                signal_config("Microprice:m", "Microprice", vec![instrument.clone()]),
                signal_config(
                    "BookField:b",
                    "BookField",
                    vec![
                        instrument,
                        ("side", json!("bid")),
                        ("field", json!("price")),
                        ("level", json!(0)),
                        ("exclude_own_orders", json!(false)),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        assert!(graph.context.adjusted_books.is_empty());
        let update = |graph: &mut SignalGraph, bids| {
            apply_book_from_levels(graph, "EX.A", bids, vec![(102., 1.)])
        };
        let bids = || vec![(100., 1.)];
        update(&mut graph, bids());
        let invalidated = update(&mut graph, vec![]);
        assert!(update(&mut graph, vec![]).is_empty());
        for (id, value) in [
            ("Midpoint:m", 101.),
            ("Microprice:m", 101.),
            ("BookField:b", 100.),
        ] {
            assert_notification(&invalidated, id, false, true);
            assert_eq!(
                graph.signal_value(&SignalId::from(id)),
                Some(SignalValue::Number(value))
            );
        }
        let restored = update(&mut graph, bids());
        for id in ["Midpoint:m", "Microprice:m", "BookField:b"] {
            assert_notification(&restored, id, false, true);
        }
        assert!(update(&mut graph, bids()).is_empty());
    }

    /// A feed the runtime holds stale or gapped takes its book Signals
    /// invalid with it, those reading the shared book included, through the
    /// synthetic book update the engine sends for the mark. The value stays,
    /// as through any invalidation, and the release restores validity.
    #[test]
    fn book_signals_are_invalid_while_their_feed_is_marked() {
        let instrument = ("instrument", json!("EX.A"));
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config("Midpoint:m", "Midpoint", vec![instrument.clone()]),
                signal_config(
                    "Microprice:own",
                    "Microprice",
                    vec![instrument.clone(), ("exclude_own_orders", json!(true))],
                ),
                signal_config(
                    "PriceForSize:p",
                    "PriceForSize",
                    vec![instrument, ("target_qty", json!(1.0))],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        let ids = ["Midpoint:m", "Microprice:own", "PriceForSize:p"];
        let mut feed = Feed::from_levels(
            "EX.A",
            vec![FeedBookLevel::aggregate(100., 1.)],
            vec![FeedBookLevel::aggregate(102., 1.)],
        );
        graph.apply_feed_subscriptions(&mut feed);
        let synthetic = |graph: &mut SignalGraph, feed: &Feed| {
            graph.on_book_update(&FeedBookUpdate::synthetic(feed, 1))
        };
        synthetic(&mut graph, &feed);
        for id in ids {
            assert!(graph.is_valid(&SignalId::from(id)), "{id}");
        }

        for mark in [Feed::set_stale, Feed::set_gapped] {
            assert!(mark(&mut feed, true));
            let held = synthetic(&mut graph, &feed);
            for id in ids {
                assert_notification(&held, id, false, true);
                assert_eq!(
                    graph.signal_value(&SignalId::from(id)),
                    Some(SignalValue::Number(101.)),
                    "{id}"
                );
            }
            assert!(synthetic(&mut graph, &feed).is_empty());

            assert!(mark(&mut feed, false));
            let released = synthetic(&mut graph, &feed);
            for id in ids {
                assert_notification(&released, id, false, true);
                assert!(graph.is_valid(&SignalId::from(id)), "{id}");
            }
        }
    }
}
