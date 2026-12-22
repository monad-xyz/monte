use super::{ActorId, Side, StrategyId};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    cmp::Ordering,
    collections::BTreeMap,
    fmt::{self, Write},
    hash::{Hash, Hasher},
    sync::{Arc, OnceLock},
};

/// Cache only immutable prefixes. An order manager uses one buffer per side.
#[derive(Default)]
pub struct OrderIdBuffer {
    key: Option<(StrategyId, Side)>,
    prefixes: BTreeMap<ActorId, Arc<String>>,
}

impl OrderIdBuffer {
    pub fn next_id(
        &mut self,
        strategy: &StrategyId,
        actor: &ActorId,
        side: Side,
        nonce: u64,
    ) -> InternalOrderId {
        if !matches!(&self.key, Some((s, d)) if s == strategy && *d == side) {
            self.prefixes.clear();
            self.key = Some((strategy.clone(), side));
        }
        let prefix = match self.prefixes.get(actor) {
            Some(prefix) => prefix.clone(),
            None => {
                let prefix = Arc::new(format!("{strategy}|{actor}|{}|", side.as_str()));
                self.prefixes.insert(actor.clone(), prefix.clone());
                prefix
            }
        };
        InternalOrderId(Repr::Generated {
            prefix,
            nonce,
            label: OnceLock::new(),
        })
    }
}

/// A generated ID shares its prefix and owns its lazy wire spelling. Clones
/// made after formatting share that spelling. Earlier clones render independently.
#[derive(Clone)]
pub struct InternalOrderId(Repr);

#[derive(Clone)]
enum Repr {
    Text(Arc<str>),
    Generated {
        prefix: Arc<String>,
        nonce: u64,
        label: OnceLock<Arc<str>>,
    },
}

impl InternalOrderId {
    pub fn new(value: impl Into<String>) -> Self {
        Self::from(value.into())
    }

    pub fn as_str(&self) -> &str {
        match &self.0 {
            Repr::Text(text) => text,
            Repr::Generated {
                prefix,
                nonce,
                label,
            } => label.get_or_init(|| {
                let mut text = String::with_capacity(prefix.len() + digits(*nonce) as usize);
                text.push_str(prefix);
                write!(text, "{nonce}").expect("writing to a String cannot fail");
                text.into()
            }),
        }
    }
}

fn digits(n: u64) -> u32 {
    n.checked_ilog10().unwrap_or(0) + 1
}

impl Ord for InternalOrderId {
    fn cmp(&self, rhs: &Self) -> Ordering {
        if let (
            Repr::Generated {
                prefix: a,
                nonce: x,
                ..
            },
            Repr::Generated {
                prefix: b,
                nonce: y,
                ..
            },
        ) = (&self.0, &rhs.0)
        {
            if Arc::ptr_eq(a, b) || a == b {
                let (x, y) = (*x, *y);
                // Compare matching decimal widths, then put the shorter
                // spelling first when it is a prefix. The gap is at most 19.
                let (dx, dy) = (digits(x), digits(y));
                return match dx.cmp(&dy) {
                    Ordering::Equal => x.cmp(&y),
                    Ordering::Less => x.cmp(&(y / 10u64.pow(dy - dx))).then(Ordering::Less),
                    Ordering::Greater => (x / 10u64.pow(dx - dy)).cmp(&y).then(Ordering::Greater),
                };
            }
            let n = a.len().min(b.len());
            let order = a.as_bytes()[..n].cmp(&b.as_bytes()[..n]);
            if order != Ordering::Equal {
                return order;
            }
        }
        // Overlapping prefixes and external IDs
        // require the original lexical order, including "1" < "10" < "2".
        self.as_str().cmp(rhs.as_str())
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
        Self(Repr::Text(s.into()))
    }
}
impl From<&str> for InternalOrderId {
    fn from(s: &str) -> Self {
        Self(Repr::Text(s.into()))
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

    fn generated(id: &InternalOrderId) -> (&Arc<String>, &OnceLock<Arc<str>>) {
        let Repr::Generated { prefix, label, .. } = &id.0 else {
            panic!("expected generated ID");
        };
        (prefix, label)
    }

    #[test]
    fn alternating_actors_share_only_prefixes() {
        let mut buffer = OrderIdBuffer::default();
        let strategy = StrategyId::from("Strategy:test");
        let actors = [ActorId::from("Quoter:a"), ActorId::from("Quoter:b")];
        let ids: Vec<_> = (32..64)
            .map(|n| buffer.next_id(&strategy, &actors[n as usize % 2], Side::Buy, n))
            .collect();
        for (i, id) in ids.iter().enumerate() {
            let first = &ids[i % 2];
            assert!(Arc::ptr_eq(generated(id).0, generated(first).0));
            assert!(generated(id).1.get().is_none());
        }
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
        assert!(generated(&ninety).1.get().is_none());
        assert_eq!(nine, nine.clone());
        assert!(generated(&nine).1.get().is_none());
        let cloned = nine.clone();
        std::thread::spawn(move || assert_eq!(cloned.as_str(), "strategy|actor|buy|9"))
            .join()
            .unwrap();
        assert_eq!(nine.as_str(), "strategy|actor|buy|9");
        assert!(generated(&eight).1.get().is_none());
    }

    #[test]
    fn dropping_a_formatted_id_releases_its_label_while_neighbor_survives() {
        let mut buffer = OrderIdBuffer::default();
        let mut make = |n| buffer.next_id(&"strategy".into(), &"actor".into(), Side::Buy, n);
        let filled = make(1);
        let canceled = make(2);
        assert_eq!(filled.as_str(), "strategy|actor|buy|1");
        assert_eq!(canceled.as_str(), "strategy|actor|buy|2");
        let label = Arc::downgrade(generated(&canceled).1.get().unwrap());
        let cloned = canceled.clone();
        drop(canceled);
        assert!(label.upgrade().is_some());
        drop(cloned);
        assert!(label.upgrade().is_none());
        assert_eq!(filled.as_str(), "strategy|actor|buy|1");
    }
}
