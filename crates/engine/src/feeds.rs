//! The Engine's Feeds, held by index.
//!
//! An instrument ID is a string. Looking one up compares strings, and
//! instrument IDs share long prefixes (`BYBIT.ETHUSDT` / `BYBIT.ETHUSDTP`).
//! The Engine looks each update's instrument up once, then works by
//! [`FeedIndex`]. Whatever it needs about the feed's venue on every update is
//! decided once, when the feed is built, rather than parsed from the ID again.

use crate::market_data::SourceExchange;
use monte_core::InstrumentId;
use monte_feed::Feed;

/// Where a feed sits in its Engine. Assigned when the feed is built and never
/// changed: a feed built later goes after every existing one, so an index a
/// holder keeps stays good for the Engine's life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FeedIndex(u32);

impl FeedIndex {
    pub fn get(self) -> usize {
        self.0 as usize
    }
}

#[derive(Debug, PartialEq)]
struct FeedSlot {
    feed: Feed,
    /// Marked by the live runtime when the feed's data arrives too old to
    /// price against. Replay never marks it.
    stale: bool,
    /// Marked by the live runtime when the feed lost messages on the way
    /// here. Replay reads whole segments and never marks it.
    gapped: bool,
    /// Whether the venue sends orders rather than levels. An order-by-order
    /// feed removes the resting orders a trade or a new order proves stale
    /// (`Feed::remove_stale_orders`); a level feed instead drops a level left
    /// resting through a new one on the other side, a removal it missed.
    order_by_order: bool,
    /// See `SourceExchange::trades_lead_the_book`.
    trades_lead_the_book: bool,
}

/// One Feed per instrument. Iterating, `keys`, and `values` go in instrument
/// ID order, as the map this replaces did. Two are equal when they hold the
/// same feeds at the same indices with the same marks.
#[derive(Debug, Default, PartialEq)]
pub struct Feeds {
    slots: Vec<FeedSlot>,
    /// Every index, in instrument ID order.
    by_id: Vec<FeedIndex>,
    /// Every index, by instrument: what each update's lookup reads. Hashing
    /// an ID reads it once, where a binary search over `by_id` compared it
    /// against several IDs that share most of its prefix.
    by_instrument: rustc_hash::FxHashMap<InstrumentId, FeedIndex>,
}

impl Feeds {
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// The feed's index.
    pub fn index_of(&self, instrument: &InstrumentId) -> Option<FeedIndex> {
        self.by_instrument.get(instrument).copied()
    }

    pub fn contains_key(&self, instrument: &InstrumentId) -> bool {
        self.index_of(instrument).is_some()
    }

    pub fn get(&self, instrument: &InstrumentId) -> Option<&Feed> {
        self.index_of(instrument).map(|index| self.at(index))
    }

    pub fn at(&self, index: FeedIndex) -> &Feed {
        &self.slot(index).feed
    }

    /// Every index, in the order the feeds were built.
    pub fn indices(&self) -> impl Iterator<Item = FeedIndex> + '_ {
        (0..self.slots.len()).map(|index| FeedIndex(index as u32))
    }

    pub fn keys(&self) -> impl Iterator<Item = &InstrumentId> + '_ {
        self.values().map(Feed::instrument)
    }

    pub fn values(&self) -> impl Iterator<Item = &Feed> + '_ {
        self.by_id.iter().map(|index| self.at(*index))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&InstrumentId, &Feed)> + '_ {
        self.values().map(|feed| (feed.instrument(), feed))
    }

    /// Whether the feed can be priced against; see
    /// `MarketDataEngine::feed_is_valid`.
    pub fn is_valid_at(&self, index: FeedIndex) -> bool {
        let slot = self.slot(index);
        !slot.stale && !slot.gapped && slot.feed.is_valid() && !slot.feed.is_crossed()
    }

    pub fn is_stale_at(&self, index: FeedIndex) -> bool {
        self.slot(index).stale
    }

    pub fn is_gapped_at(&self, index: FeedIndex) -> bool {
        self.slot(index).gapped
    }

    pub(crate) fn order_by_order_at(&self, index: FeedIndex) -> bool {
        self.slot(index).order_by_order
    }

    /// Whether the feed is keyed by order and has been seeded.
    pub(crate) fn is_seeded_order_by_order_at(&self, index: FeedIndex) -> bool {
        let slot = self.slot(index);
        slot.order_by_order && slot.feed.is_valid()
    }

    pub(crate) fn trades_lead_the_book_at(&self, index: FeedIndex) -> bool {
        self.slot(index).trades_lead_the_book
    }

    /// Whether the mark changed.
    pub(crate) fn set_stale_at(&mut self, index: FeedIndex, stale: bool) -> bool {
        let slot = &mut self.slots[index.get()];
        let changed = std::mem::replace(&mut slot.stale, stale) != stale;
        if changed {
            slot.feed.set_stale(stale);
        }
        changed
    }

    /// Whether the mark changed.
    pub(crate) fn set_gapped_at(&mut self, index: FeedIndex, gapped: bool) -> bool {
        let slot = &mut self.slots[index.get()];
        let changed = std::mem::replace(&mut slot.gapped, gapped) != gapped;
        if changed {
            slot.feed.set_gapped(gapped);
        }
        changed
    }

    pub(crate) fn at_mut(&mut self, index: FeedIndex) -> &mut Feed {
        &mut self.slots[index.get()].feed
    }

    /// Build a feed for a new instrument, after every existing one. The
    /// caller checks it has none yet.
    pub(crate) fn push(&mut self, feed: Feed) -> FeedIndex {
        let source = SourceExchange::from_instrument(feed.instrument());
        let index = FeedIndex(
            u32::try_from(self.slots.len()).expect("an engine holds fewer than 2^32 feeds"),
        );
        let instrument = feed.instrument().clone();
        let position = self
            .by_id
            .binary_search_by(|existing| {
                self.slot(*existing)
                    .feed
                    .instrument()
                    .cmp(feed.instrument())
            })
            .expect_err("a feed is built once per instrument");
        self.slots.push(FeedSlot {
            feed,
            stale: false,
            gapped: false,
            order_by_order: source.is_order_by_order(),
            trades_lead_the_book: source.trades_lead_the_book(),
        });
        self.by_id.insert(position, index);
        self.by_instrument.insert(instrument, index);
        index
    }

    fn slot(&self, index: FeedIndex) -> &FeedSlot {
        &self.slots[index.get()]
    }
}

impl std::ops::Index<&InstrumentId> for Feeds {
    type Output = Feed;

    fn index(&self, instrument: &InstrumentId) -> &Feed {
        self.get(instrument)
            .unwrap_or_else(|| panic!("no market data feed for {instrument}"))
    }
}
