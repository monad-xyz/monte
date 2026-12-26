//! Wire types shared between the strategy runtime (publisher) and its
//! subscribers (the live viewer, the risk monitor) on `strategy.<id>.status`.

use crate::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyFeedSnapshot {
    pub instrument: String,
    /// Whether an unseeded or crossed book holds this strategy.
    #[serde(default = "requires_book_by_default")]
    pub requires_book: bool,
    /// Raw feed validity, independent of the strategy's book requirement.
    pub valid: bool,
    /// Its data is arriving too old. A stale feed is also invalid.
    #[serde(default)]
    pub stale: bool,
    /// Its best bid is above its best ask. A crossed feed is also invalid.
    #[serde(default)]
    pub crossed: bool,
    /// It lost messages on the way here and is held for a moment. A gapped
    /// feed is also invalid.
    #[serde(default)]
    pub gapped: bool,
}

fn requires_book_by_default() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StrategyPositionSnapshot {
    pub instrument: String,
    pub position: f64,
    pub starting_position: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StrategyOrderSnapshot {
    pub internal_order_id: String,
    pub venue_order_id: Option<String>,
    pub actor_id: String,
    pub instrument: String,
    pub side: String,
    pub order_type: String,
    pub time_in_force: String,
    pub price: f64,
    pub quantity: f64,
    pub remaining_quantity: f64,
    pub filled_quantity: f64,
    pub fee_quote: f64,
    pub status: String,
    pub created_timestamp: Timestamp,
    pub updated_timestamp: Timestamp,
}

/// The part of a `strategy.<id>.status` message a separate control process,
/// such as the risk monitor, reads. The full message the strategy process
/// publishes has many more fields; unknown ones are ignored.
#[derive(Clone, Debug, Deserialize)]
pub struct StrategyStatusMessage {
    pub strategy_id: String,
    pub session_id: String,
    #[serde(default)]
    pub control_subject: Option<String>,
    pub timestamp_ns: Timestamp,
    pub sequence: u64,
    pub mode: String,
    #[serde(default)]
    pub pnl: Option<f64>,
    #[serde(default)]
    pub pnl_mark_valid: bool,
    #[serde(default)]
    pub high_water_mark: f64,
    #[serde(default)]
    pub drawdown: Option<f64>,
    #[serde(default)]
    pub active_orders: Vec<StrategyOrderSnapshot>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_message_reads_a_full_payload_and_ignores_unknown_fields() {
        let status: StrategyStatusMessage = serde_json::from_str(
            r#"{
                "schema_version": 1,
                "message_type": "strategy_status",
                "strategy_id": "Strategy:test",
                "prod_strategy_id": 7,
                "session_id": "test-20261218T000000Z-1",
                "status_subject": "strategy.test.status",
                "control_subject": "strategy.test.control",
                "timestamp_ns": 123,
                "sequence": 9,
                "mode": "Normal",
                "positions": [],
                "pnl": -12.5,
                "high_water_mark": 3.0,
                "drawdown": 15.5,
                "drawdown_reduce": 100.0,
                "drawdown_shutdown": 200.0,
                "pnl_mark_valid": true,
                "feeds": [{"instrument": "KURU2.MONUSDC", "valid": true}],
                "active_orders": [{
                    "internal_order_id": "oid-1",
                    "venue_order_id": null,
                    "actor_id": "Quoter:q",
                    "instrument": "KURU2.MONUSDC",
                    "side": "buy",
                    "order_type": "limit",
                    "time_in_force": "gtc",
                    "price": 0.03,
                    "quantity": 10.0,
                    "remaining_quantity": 10.0,
                    "filled_quantity": 0.0,
                    "fee_quote": 0.0,
                    "status": "resting",
                    "created_timestamp": 1,
                    "updated_timestamp": 2
                }],
                "some_future_field": {"nested": [1, 2, 3]}
            }"#,
        )
        .unwrap();
        assert_eq!(status.strategy_id, "Strategy:test");
        assert_eq!(status.session_id, "test-20261218T000000Z-1");
        assert_eq!(
            status.control_subject.as_deref(),
            Some("strategy.test.control")
        );
        assert_eq!(status.timestamp_ns, 123);
        assert_eq!(status.sequence, 9);
        assert_eq!(status.mode, "Normal");
        assert_eq!(status.pnl, Some(-12.5));
        assert!(status.pnl_mark_valid);
        assert_eq!(status.high_water_mark, 3.0);
        assert_eq!(status.drawdown, Some(15.5));
        assert_eq!(status.active_orders.len(), 1);
        assert_eq!(status.active_orders[0].internal_order_id, "oid-1");
    }

    #[test]
    fn status_message_defaults_optional_fields() {
        let status: StrategyStatusMessage = serde_json::from_str(
            r#"{"strategy_id":"Strategy:test","session_id":"s1","timestamp_ns":1,"sequence":0,"mode":"Stopped"}"#,
        )
        .unwrap();
        assert_eq!(status.control_subject, None);
        assert_eq!(status.pnl, None);
        assert!(!status.pnl_mark_valid);
        assert_eq!(status.high_water_mark, 0.0);
        assert_eq!(status.drawdown, None);
        assert!(status.active_orders.is_empty());
    }

    #[test]
    fn feed_snapshot_defaults_optional_fault_flags_for_legacy_payloads() {
        let feed: StrategyFeedSnapshot =
            serde_json::from_str(r#"{"instrument":"KURU2.MONUSDC","valid":true}"#).unwrap();
        assert_eq!(
            feed,
            StrategyFeedSnapshot {
                instrument: "KURU2.MONUSDC".to_owned(),
                requires_book: true,
                valid: true,
                stale: false,
                crossed: false,
                gapped: false,
            }
        );
    }

    #[test]
    fn telemetry_snapshots_round_trip_json() {
        let feed = StrategyFeedSnapshot {
            instrument: "BINANCE.BTCUSDT".to_owned(),
            requires_book: false,
            valid: false,
            stale: true,
            crossed: false,
            gapped: true,
        };
        assert_eq!(
            serde_json::from_str::<StrategyFeedSnapshot>(&serde_json::to_string(&feed).unwrap())
                .unwrap(),
            feed
        );

        let position = StrategyPositionSnapshot {
            instrument: "BINANCE.BTCUSDT".to_owned(),
            position: -1.5,
            starting_position: 0.25,
        };
        assert_eq!(
            serde_json::from_str::<StrategyPositionSnapshot>(
                &serde_json::to_string(&position).unwrap()
            )
            .unwrap(),
            position
        );

        let order = StrategyOrderSnapshot {
            internal_order_id: "oid-1".to_owned(),
            venue_order_id: Some("vid-9".to_owned()),
            actor_id: "Quoter:q".to_owned(),
            instrument: "BINANCE.BTCUSDT".to_owned(),
            side: "buy".to_owned(),
            order_type: "limit".to_owned(),
            time_in_force: "gtc".to_owned(),
            price: 100_000.5,
            quantity: 0.2,
            remaining_quantity: 0.1,
            filled_quantity: 0.1,
            fee_quote: -0.05,
            status: "partially_filled".to_owned(),
            created_timestamp: 10,
            updated_timestamp: 20,
        };
        assert_eq!(
            serde_json::from_str::<StrategyOrderSnapshot>(&serde_json::to_string(&order).unwrap())
                .unwrap(),
            order
        );
    }
}
