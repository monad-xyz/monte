use crate::Feed;
use monte_core::{InstrumentId, Timestamp};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A keyed numeric scalar update carried on a market-data feed.
///
/// `None` (or any non-finite `f64`, normalized to `None`) explicitly marks
/// `key` invalid on `instrument` until a later finite value arrives.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScalarUpdate {
    pub timestamp: Timestamp,
    pub instrument: InstrumentId,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
}

impl ScalarUpdate {
    pub fn new(
        timestamp: Timestamp,
        instrument: impl Into<InstrumentId>,
        key: impl Into<String>,
        value: Option<f64>,
    ) -> Self {
        Self {
            timestamp,
            instrument: instrument.into(),
            key: key.into(),
            value: value.filter(|value| value.is_finite()),
        }
    }

    /// The finite numeric value, or `None` when invalid or non-finite.
    pub fn finite_value(&self) -> Option<f64> {
        self.value.filter(|value| value.is_finite())
    }
}

/// Keyed scalar state carried alongside a [`Feed`]'s order book.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FeedScalars {
    values: BTreeMap<String, Option<f64>>,
}

impl FeedScalars {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn apply(&mut self, update: &ScalarUpdate) {
        self.values
            .insert(update.key.clone(), update.finite_value());
    }

    /// Latest finite value for `key`, or `None` if absent or explicitly invalid.
    pub fn get(&self, key: &str) -> Option<f64> {
        self.values
            .get(key)
            .copied()
            .flatten()
            .filter(|value| value.is_finite())
    }

    /// Whether at least one scalar update has been applied to this feed.
    pub fn has_updates(&self) -> bool {
        !self.values.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, Option<f64>)> {
        self.values
            .iter()
            .map(|(key, value)| (key.as_str(), *value))
    }
}

/// A scalar update as signals see it, with the feed borrowed as for
/// [`crate::FeedBookUpdate`].
#[derive(Clone, Debug)]
pub struct FeedScalarUpdate<'a> {
    pub feed: &'a Feed,
    /// Source scalar update when the feed emitted one. Synthetic callbacks
    /// (for example, live feed stale/gapped health transitions) use `None`.
    pub update: Option<ScalarUpdate>,
    pub is_synthetic: bool,
    pub timestamp: Timestamp,
}

impl<'a> FeedScalarUpdate<'a> {
    pub fn new(feed: &'a Feed, update: ScalarUpdate) -> Self {
        let timestamp = update.timestamp;
        Self {
            feed,
            update: Some(update),
            is_synthetic: false,
            timestamp,
        }
    }

    pub fn synthetic(feed: &'a Feed, timestamp: Timestamp) -> Self {
        Self {
            feed,
            update: None,
            is_synthetic: true,
            timestamp,
        }
    }
}

impl Feed {
    pub fn with_scalars(mut self, scalars: FeedScalars) -> Self {
        self.scalars = scalars;
        self
    }

    pub fn scalars(&self) -> &FeedScalars {
        &self.scalars
    }

    pub fn scalars_mut(&mut self) -> &mut FeedScalars {
        &mut self.scalars
    }

    pub fn scalar(&self, key: &str) -> Option<f64> {
        self.scalars.get(key)
    }

    pub fn apply_scalar_update(&mut self, update: &ScalarUpdate) {
        self.scalars.apply(update);
    }

    pub fn is_stale(&self) -> bool {
        self.stale
    }

    pub fn set_stale(&mut self, stale: bool) {
        self.stale = stale;
    }

    pub fn is_gapped(&self) -> bool {
        self.gapped
    }

    pub fn set_gapped(&mut self, gapped: bool) {
        self.gapped = gapped;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Feed;

    #[test]
    fn scalar_update_normalizes_non_finite_values_to_none() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let update = ScalarUpdate::new(10, "EXT.SIG", "alpha", Some(bad));
            assert_eq!(update.value, None);
            assert_eq!(update.finite_value(), None);
        }
        let raw_nan = ScalarUpdate {
            timestamp: 10,
            instrument: InstrumentId::from("EXT.SIG"),
            key: "alpha".to_owned(),
            value: Some(f64::NAN),
        };
        assert_eq!(raw_nan.finite_value(), None);

        let mut feed = Feed::new("EXT.SIG");
        feed.apply_scalar_update(&ScalarUpdate::new(10, "EXT.SIG", "alpha", Some(1.25)));
        assert_eq!(feed.scalar("alpha"), Some(1.25));
        assert!(feed.is_valid());

        feed.apply_scalar_update(&raw_nan);
        assert_eq!(feed.scalar("alpha"), None);
        assert!(feed.is_valid());

        feed.apply_scalar_update(&ScalarUpdate::new(12, "EXT.SIG", "alpha", Some(-0.5)));
        assert_eq!(feed.scalar("alpha"), Some(-0.5));
    }

    #[test]
    fn scalar_only_feed_seeds_without_a_book_but_book_subscribed_feed_waits_for_book() {
        let mut scalar_only = Feed::new("EXT.SIG");
        assert!(!scalar_only.is_valid());
        scalar_only.apply_scalar_update(&ScalarUpdate::new(1, "EXT.SIG", "alpha", Some(1.0)));
        assert!(scalar_only.is_valid());

        let mut book_and_scalar = Feed::new("EXT.MIX");
        book_and_scalar
            .subscriptions_mut()
            .subscribe_book_updates("Midpoint:mix");
        book_and_scalar
            .subscriptions_mut()
            .subscribe_scalar_updates("ExternalScalar:mix");
        book_and_scalar.apply_scalar_update(&ScalarUpdate::new(1, "EXT.MIX", "alpha", Some(1.0)));
        assert!(
            !book_and_scalar.is_valid(),
            "a feed with book subscribers must still wait for its book to seed"
        );
    }

    #[test]
    fn scalar_update_omits_value_when_none_and_accepts_null_on_deserialize() {
        let absent = ScalarUpdate::new(42, "EXT.SIG", "alpha", None);
        let wire = serde_json::to_string(&absent).unwrap();
        assert!(!wire.contains("null"), "{wire}");
        assert_eq!(serde_json::from_str::<ScalarUpdate>(&wire).unwrap(), absent);
        let explicit_null =
            r#"{"timestamp":42,"instrument":"EXT.SIG","key":"alpha","value":null}"#;
        assert_eq!(
            serde_json::from_str::<ScalarUpdate>(explicit_null).unwrap(),
            absent
        );
    }
}
