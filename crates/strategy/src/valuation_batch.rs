use crate::MarketDataEngine;
use monte_core::SignalId;
use monte_signals::{SignalNotification, SignalUpdate, SignalValue};
use std::borrow::Cow;
use std::sync::Arc;

/// One starting value per distinct Actor valuation, shared by all cases
/// using the same graph. Capture immediately before a batch of callbacks,
/// including after any packet cleanup that may have reset impulses.
#[derive(Clone, Default)]
pub struct ValuationBatch {
    // Graph index -> position in values, or usize::MAX for non-valuations.
    // Deferred batches retain their own values but share this fixed mapping.
    slots: Arc<[usize]>,
    values: Vec<Valuation>,
}

#[derive(Clone)]
struct Valuation {
    index: usize,
    before: SignalValue,
    value_changes: usize,
    validity_changes: usize,
    undo: SignalUpdate,
}

impl ValuationBatch {
    pub fn new<'a>(data: &MarketDataEngine, ids: impl Iterator<Item = &'a SignalId>) -> Self {
        let mut slots = vec![usize::MAX; data.signal_graph.topological_order().len()];
        let mut values = Vec::new();
        for index in ids.filter_map(|id| data.signal_index(id)) {
            if slots[index] == usize::MAX {
                slots[index] = values.len();
                values.push(Valuation {
                    index,
                    before: SignalValue::default(),
                    value_changes: 0,
                    validity_changes: 0,
                    undo: SignalUpdate::none(),
                });
            }
        }
        Self {
            slots: slots.into(),
            values,
        }
    }

    pub fn capture(&mut self, data: &MarketDataEngine) {
        for value in &mut self.values {
            let snapshot = data
                .signal_snapshot_by_index(value.index)
                .expect("valuation index");
            value.before.clone_from(&snapshot.value);
        }
    }

    /// Keep the original notifications for PnL marks and cycle reporting.
    /// A single dirty event (including a same-valued impulse) always wakes
    /// the Actor. Only repeated changes can undo an earlier change.
    pub fn actor_notifications<'a>(
        &mut self,
        data: &MarketDataEngine,
        notifications: impl Into<Cow<'a, [SignalNotification]>>,
    ) -> Cow<'a, [SignalNotification]> {
        let mut result = notifications.into();
        if result.len() < 2 || self.values.is_empty() {
            return result;
        }
        // Use the graph's existing ID lookup. Count in one pass even when
        // every case in a sweep has a different valuation.
        let slot = |n: &SignalNotification| {
            data.signal_index(&n.id)
                .map_or(usize::MAX, |index| self.slots[index])
        };
        for value in &mut self.values {
            value.value_changes = 0;
            value.validity_changes = 0;
        }
        for n in result.iter() {
            if let Some(value) = self.values.get_mut(slot(n)) {
                value.value_changes += usize::from(n.update.value_dirty);
                value.validity_changes += usize::from(n.update.validity_changed);
            }
        }
        let mut changed = false;
        for value in &mut self.values {
            value.undo.value_dirty = value.value_changes > 1
                && data
                    .signal_snapshot_by_index(value.index)
                    .is_some_and(|s| s.value == value.before);
            value.undo.validity_changed =
                value.validity_changes > 0 && value.validity_changes % 2 == 0;
            changed |= value.undo.has_changes();
        }
        if changed {
            for n in result.to_mut() {
                if let Some(value) = self.values.get(slot(n)) {
                    n.update.value_dirty &= !value.undo.value_dirty;
                    n.update.validity_changed &= !value.undo.validity_changed;
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use monte_config::SignalConfig;
    use monte_signals::SignalRegistry;

    #[test]
    fn interleaved_changes_are_counted_by_valuation_and_batch() {
        let ids = ["Constant:mark", "Constant:ask", "Constant:bid"].map(SignalId::from);
        let configs = ids.each_ref().map(|id| SignalConfig {
            id: Some(id.clone()),
            signal_type: Some("Constant".into()),
            params: [("value".into(), 100.0.into())].into_iter().collect(),
        });
        let data =
            MarketDataEngine::from_signal_configs(&configs, [], &SignalRegistry::with_builtins())
                .unwrap();
        let mut batch = ValuationBatch::new(&data, [&ids[1], &ids[2], &ids[1]].into_iter());
        let event = |index: usize, value_dirty, validity_changed| SignalNotification {
            id: ids[index].clone(),
            update: SignalUpdate {
                value_dirty,
                validity_changed,
            },
        };
        let raw = [
            event(1, true, true),
            event(2, false, true),
            event(0, true, false),
            event(1, true, false),
            event(2, true, true),
            event(0, true, false),
        ];
        batch.capture(&data);
        let filtered = batch.actor_notifications(&data, raw.as_slice());
        assert_eq!(filtered[0], event(1, false, true));
        assert_eq!(filtered[1], event(2, false, false));
        assert_eq!(filtered[2], raw[2]);
        assert_eq!(filtered[3], event(1, false, false));
        assert_eq!(filtered[4], event(2, true, false));
        assert_eq!(filtered[5], raw[5]);
        batch.capture(&data);
        assert_eq!(
            batch.actor_notifications(&data, &raw[..2]).as_ref(),
            &raw[..2]
        );
    }
}
