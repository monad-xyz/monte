use super::{ActorId, Side, StrategyId};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    cmp::Ordering,
    collections::BTreeMap,
    fmt::{self, Write},
    hash::{Hash, Hasher},
    sync::{Arc, OnceLock},
};

// IDs in a page share the same prefix and decimal width. Indexing by the
// low nonce bits is unambiguous because a page covers only one nonce group.
// A page is retained only while an order or its manager still references it.
const WIDTH: u64 = 16;
struct Page {
    prefix: Arc<str>,
    group: u64,
    digits: u32,
    labels: OnceLock<Box<[OnceLock<Box<str>>; WIDTH as usize]>>,
}

/// Keep one current page per actor so alternating actors can reuse their pages.
/// An order manager uses a separate buffer for each side.
#[derive(Default)]
pub struct OrderIdBuffer {
    key: Option<(StrategyId, Side)>,
    pages: BTreeMap<ActorId, Arc<Page>>,
}

impl OrderIdBuffer {
    pub fn next_id(
        &mut self,
        strategy: &StrategyId,
        actor: &ActorId,
        side: Side,
        nonce: u64,
    ) -> InternalOrderId {
        let group = nonce / WIDTH;
        let digits = nonce.checked_ilog10().unwrap_or(0) + 1;
        if !matches!(&self.key, Some((s, d)) if s == strategy && *d == side) {
            self.pages.clear();
            self.key = Some((strategy.clone(), side));
        }
        let prefix = match self.pages.get(actor) {
            Some(page) if page.group == group && page.digits == digits => {
                return InternalOrderId {
                    page: page.clone(),
                    nonce,
                };
            }
            Some(page) => page.prefix.clone(),
            None => Arc::from(format!("{strategy}|{actor}|{}|", side.as_str())),
        };
        let page = Arc::new(Page {
            prefix,
            group,
            digits,
            labels: OnceLock::new(),
        });
        self.pages.insert(actor.clone(), page.clone());
        InternalOrderId { page, nonce }
    }
}

/// Generated IDs keep the nonce numeric until a consumer needs the text.
/// IDs received as text retain their exact spelling, including leading zeros.
#[derive(Clone)]
pub struct InternalOrderId {
    page: Arc<Page>,
    nonce: u64,
}
impl InternalOrderId {
    pub fn new(value: impl Into<String>) -> Self {
        Self::from(value.into())
    }
    pub fn as_str(&self) -> &str {
        if self.page.digits == 0 {
            return &self.page.prefix;
        }
        // Sparse pages need no label storage until the first text consumer.
        let labels = self.page.labels.get_or_init(Box::default);
        labels[(self.nonce % WIDTH) as usize].get_or_init(|| {
            let mut label =
                String::with_capacity(self.page.prefix.len() + self.page.digits as usize);
            label.push_str(&self.page.prefix);
            write!(label, "{}", self.nonce).expect("writing to a String cannot fail");
            label.into_boxed_str()
        })
    }

    fn text(text: Arc<str>) -> Self {
        Self {
            page: Arc::new(Page {
                prefix: text,
                group: 0,
                digits: 0,
                labels: OnceLock::new(),
            }),
            nonce: 0,
        }
    }

    #[inline(never)]
    fn compare_pages(&self, rhs: &Self) -> Ordering {
        let a = &self.page;
        let b = &rhs.page;
        if a.digits != 0 && b.digits != 0 {
            if Arc::ptr_eq(&a.prefix, &b.prefix) || a.prefix == b.prefix {
                // Compare matching decimal widths, then put the shorter
                // spelling first when it is a prefix. The gap is at most 19.
                let (x, y) = (self.nonce, rhs.nonce);
                return match a.digits.cmp(&b.digits) {
                    Ordering::Equal => x.cmp(&y),
                    Ordering::Less => x
                        .cmp(&(y / 10u64.pow(b.digits - a.digits)))
                        .then(Ordering::Less),
                    Ordering::Greater => (x / 10u64.pow(a.digits - b.digits))
                        .cmp(&y)
                        .then(Ordering::Greater),
                };
            }
            let n = a.prefix.len().min(b.prefix.len());
            let order = a.prefix.as_bytes()[..n].cmp(&b.prefix.as_bytes()[..n]);
            if order != Ordering::Equal {
                return order;
            }
        }
        // Overlapping prefixes and external IDs
        // require the original lexical order, including "1" < "10" < "2".
        self.as_str().cmp(rhs.as_str())
    }
}

impl Ord for InternalOrderId {
    #[inline]
    fn cmp(&self, rhs: &Self) -> Ordering {
        if Arc::ptr_eq(&self.page, &rhs.page) {
            self.nonce.cmp(&rhs.nonce)
        } else {
            self.compare_pages(rhs)
        }
    }
}
impl PartialOrd for InternalOrderId {
    fn partial_cmp(&self, rhs: &Self) -> Option<Ordering> {
        Some(self.cmp(rhs))
    }
}
impl PartialEq for InternalOrderId {
    fn eq(&self, rhs: &Self) -> bool {
        self.cmp(rhs) == Ordering::Equal
    }
}
impl Eq for InternalOrderId {}
impl Hash for InternalOrderId {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.as_str().hash(h)
    }
}
impl From<String> for InternalOrderId {
    fn from(s: String) -> Self {
        Self::text(s.into())
    }
}
impl From<&str> for InternalOrderId {
    fn from(s: &str) -> Self {
        Self::text(s.into())
    }
}
impl fmt::Display for InternalOrderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_str().fmt(f)
    }
}
impl fmt::Debug for InternalOrderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("InternalOrderId")
            .field(&self.as_str())
            .finish()
    }
}
impl Serialize for InternalOrderId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}
impl<'de> Deserialize<'de> for InternalOrderId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(Self::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::DefaultHasher;

    fn hash(id: &InternalOrderId) -> u64 {
        let mut h = DefaultHasher::new();
        id.hash(&mut h);
        h.finish()
    }

    #[test]
    fn generated_ids_compare_as_wire_text_before_and_after_formatting() {
        let mut buffer = OrderIdBuffer::default();
        let mut ids = Vec::new();
        for actor in ["Quoter:a", "Quoter:a|buy|1", "Quoter:β", "Quoter:a"] {
            for side in [Side::Buy, Side::Sell] {
                for nonce in [
                    0,
                    1,
                    2,
                    9,
                    10,
                    11,
                    15,
                    16,
                    99,
                    100,
                    999,
                    1000,
                    1 << 63,
                    u64::MAX,
                ] {
                    let id = buffer.next_id(&"Strategy:α".into(), &actor.into(), side, nonce);
                    ids.push((id, format!("Strategy:α|{actor}|{}|{nonce}", side.as_str())));
                }
            }
        }
        for (id, text) in &ids {
            for (other, expected) in &ids {
                assert_eq!(id.cmp(other), text.cmp(expected));
                assert_eq!(id == other, text == expected);
                assert_eq!(
                    id.cmp(&InternalOrderId::from(expected.as_str())),
                    text.cmp(expected)
                );
            }
            let json = serde_json::to_string(id).unwrap();
            let parsed: InternalOrderId = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed.as_str(), text);
            assert_eq!(id, &parsed);
            assert_eq!(hash(id), hash(&parsed));
        }
    }

    #[test]
    fn alternating_actors_reuse_pages_without_mixing_labels() {
        let mut buffer = OrderIdBuffer::default();
        let strategy = StrategyId::from("Strategy:test");
        let actors = [ActorId::from("Quoter:a"), ActorId::from("Quoter:b")];
        let ids: Vec<_> = (32..64)
            .map(|n| buffer.next_id(&strategy, &actors[n as usize % 2], Side::Buy, n))
            .collect();
        for (i, id) in ids.iter().enumerate() {
            let first = &ids[i / 16 * 16 + i % 2];
            assert!(Arc::ptr_eq(&id.page, &first.page));
            assert!(id.page.labels.get().is_none());
        }
        assert!(!Arc::ptr_eq(&ids[0].page, &ids[16].page));
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(
                id.as_str(),
                format!("{strategy}|{}|buy|{}", actors[i % 2], i + 32)
            );
        }
    }

    #[test]
    fn plain_lookups_do_not_materialize_labels() {
        let mut buffer = OrderIdBuffer::default();
        let mut make = |n| buffer.next_id(&"strategy".into(), &"actor".into(), Side::Buy, n);
        let nine = make(9);
        let eight = make(8);
        assert!(nine > eight);
        let ninety = make(90);
        assert!(nine < ninety);
        assert!(ninety > eight);
        assert!(ninety.page.labels.get().is_none());
        assert_eq!(nine, nine.clone());
        assert!(nine.page.labels.get().is_none());
        let cloned = nine.clone();
        std::thread::spawn(move || assert_eq!(cloned.as_str(), "strategy|actor|buy|9"))
            .join()
            .unwrap();
        assert_eq!(nine.as_str(), "strategy|actor|buy|9");
        let labels = nine.page.labels.get().unwrap();
        assert_eq!(labels.iter().filter(|l| l.get().is_some()).count(), 1);
    }
}
