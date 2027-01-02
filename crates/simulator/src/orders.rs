use monte_core::{InternalOrderId, OrderId, Side, Timestamp, VenueOrderId};

#[derive(Clone, Debug, PartialEq)]
pub struct SimulatedExchangeOrder {
    pub timestamp: Timestamp,
    pub visible_timestamp: Timestamp,
    pub local_order_id: InternalOrderId,
    pub side: Side,
    pub price: f64,
    pub size: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimulatedCancelRequest {
    pub timestamp: Timestamp,
    pub visible_timestamp: Timestamp,
    pub local_order_id: InternalOrderId,
    pub exchange_order_id: Option<VenueOrderId>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SimulatedReplaceRequest {
    pub timestamp: Timestamp,
    pub visible_timestamp: Timestamp,
    pub parent_local_order_id: InternalOrderId,
    pub parent_exchange_order_id: Option<VenueOrderId>,
    pub local_order_id: InternalOrderId,
    pub side: Side,
    pub price: f64,
    pub size: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SimulatedOrder {
    pub(crate) post_only: bool,
    pub local_order_id: InternalOrderId,
    pub exchange_order_id: VenueOrderId,
    pub side: Side,
    pub price: f64,
    /// The side of the book the order rests on. It differs from `side` only
    /// for `PT` on `PENDLELOB`, whose book is in yield.
    pub(crate) book_side: Side,
    /// The price of the level the order queues at in `LevelBook`. Equals
    /// `price` except on a pool, where it is the edge of the range, and on
    /// `PENDLELOB`, where it is a yield.
    pub(crate) queue_price: f64,
    /// Its terms on a `PENDLELOB` yield book. `None` on other venues.
    pub(crate) yield_order: Option<crate::simulator::YieldOrder>,
    pub size: f64,
    pub remaining_size: f64,
    /// Kalshi fills still in transit, carried across native amends by receipt time.
    pub(crate) unreported_fills: Vec<(Timestamp, f64)>,
    pub attached_behind_order_id: Option<OrderId>,
    /// On a level venue, the order's place in its level's queue.
    pub(crate) level_queue: Option<crate::simulator::LevelQueuePosition>,
    pub accepted_timestamp: Timestamp,
    pub(crate) sequence: u64,
}
