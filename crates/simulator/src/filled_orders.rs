use monte_core::InternalOrderId;
use std::collections::BTreeSet;

/// How far past the last filled order the bits may grow at once, so an ID
/// whose number is not one of ours cannot make them allocate without bound.
const MAX_GAP_WORDS: usize = 1 << 10;

/// Our orders that have fully filled, for the whole run.
///
/// A batch can fill millions of orders, so each is one bit at its number. The
/// order manager numbers a strategy's orders from 1 without gaps, whatever
/// their Actor or side, and a simulator serves one strategy, so a number
/// names one order.
#[derive(Debug, Default)]
pub(crate) struct FilledOrders {
    by_nonce: Vec<u64>,
    /// Orders whose ID holds no usable number.
    other: BTreeSet<InternalOrderId>,
}

impl FilledOrders {
    pub(crate) fn insert(&mut self, order: &InternalOrderId) {
        match word_and_bit(order) {
            Some((word, bit)) if word <= self.by_nonce.len() + MAX_GAP_WORDS => {
                if word >= self.by_nonce.len() {
                    self.by_nonce.resize(word + 1, 0);
                }
                self.by_nonce[word] |= bit;
            }
            _ => {
                self.other.insert(order.clone());
            }
        }
    }

    pub(crate) fn contains(&self, order: &InternalOrderId) -> bool {
        word_and_bit(order)
            .and_then(|(word, bit)| Some(self.by_nonce.get(word)? & bit != 0))
            .unwrap_or(false)
            || self.other.contains(order)
    }
}

fn word_and_bit(order: &InternalOrderId) -> Option<(usize, u64)> {
    let nonce = order.nonce_hint()?;
    Some((usize::try_from(nonce / 64).ok()?, 1 << (nonce % 64)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_only_the_orders_that_filled() {
        let id = |text: &str| InternalOrderId::from(text);
        let mut filled = FilledOrders::default();
        for order in ["s|a|buy|1", "s|b|sell|64", "s|a|buy|200"] {
            filled.insert(&id(order));
        }
        assert!(filled.other.is_empty());
        // No number, and one too large to index.
        for order in ["external", "s|a|buy|18446744073709551615"] {
            filled.insert(&id(order));
        }
        assert_eq!(filled.other.len(), 2);
        assert_eq!(filled.by_nonce.len(), 4);

        for order in [
            "s|a|buy|1",
            "s|b|sell|64",
            "s|a|buy|200",
            "external",
            "s|a|buy|18446744073709551615",
        ] {
            assert!(filled.contains(&id(order)), "{order}");
        }
        for order in ["s|a|buy|2", "s|a|buy|65", "s|a|buy|9999", "unknown"] {
            assert!(!filled.contains(&id(order)), "{order}");
        }
    }
}
