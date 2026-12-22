//! Extended account updates shared by live trading and recovery.
use super::orders::{OrderTracker, WsOrder, WsTrade};
use crate::live_session::{Interrupt, Socket, read_frame};
use crate::worker::{WorkerOutput, now_timestamp_ns};
use futures_util::{FutureExt, StreamExt};
use monte_execution::ExecutionError;
use serde::Deserialize;
use serde_json::Value;
use std::cell::RefCell;
use tokio_tungstenite::tungstenite::Message;

#[derive(Deserialize)]
struct Envelope {
    #[serde(rename = "type", default)]
    msg_type: String,
    #[serde(default)]
    data: Value,
}

#[derive(Default, Deserialize)]
pub(super) struct AccountUpdate {
    orders: Option<Vec<WsOrder>>,
    trades: Option<Vec<WsTrade>>,
}

impl AccountUpdate {
    pub(super) fn parse(text: &str) -> Result<Self, ExecutionError> {
        let env: Envelope = serde_json::from_str(text).map_err(|err| {
            ExecutionError::new(format!("malformed Extended account WS JSON: {err}: {text}"))
        })?;
        if !matches!(env.msg_type.as_str(), "ORDER" | "TRADE") {
            return Ok(Self::default());
        }
        let mut update: Self = serde_json::from_value(env.data).map_err(|err| {
            ExecutionError::new(format!(
                "malformed Extended account WS {} payload: {err}",
                env.msg_type
            ))
        })?;
        if env.msg_type == "ORDER" {
            update.trades = None;
        } else {
            update.orders = None;
        }
        Ok(update)
    }

    pub(super) fn apply(
        self,
        tracker: &mut OrderTracker,
        output: &WorkerOutput,
    ) -> Result<(), ExecutionError> {
        let now = now_timestamp_ns();
        for order in self.orders.iter().flatten() {
            let events = tracker.on_order_update(order, now)?;
            if !events.is_empty() {
                output.emit_all(events);
            }
        }
        for trade in self.trades.iter().flatten() {
            let events = tracker.on_trade_update(trade, now)?;
            if !events.is_empty() {
                output.emit_all(events);
            }
        }
        Ok(())
    }
}

/// The monitor and REST poller run on the same task. Neither holds the
/// buffer across an await.
#[derive(Default)]
pub(super) struct RecoveryUpdates(RefCell<Vec<AccountUpdate>>);

impl RecoveryUpdates {
    fn push(&self, text: &str) -> Result<(), ExecutionError> {
        let update = AccountUpdate::parse(text)?;
        for order in update.orders.iter().flatten() {
            order.check_account_status()?;
        }
        for trade in update.trades.iter().flatten() {
            trade.check_account_status()?;
        }
        if update.orders.is_some() || update.trades.is_some() {
            self.0.borrow_mut().push(update);
        }
        Ok(())
    }

    /// A REST failure can end a session with frames already queued on the
    /// original socket. Account-wide events may never appear in market REST.
    pub(super) fn drain_original(&self, mut socket: Socket) -> Result<(), ExecutionError> {
        while let Some(Some(Ok(frame))) = socket.next().now_or_never() {
            match frame {
                Message::Text(text) => self.push(&text)?,
                Message::Binary(bytes) => {
                    if let Ok(text) = std::str::from_utf8(&bytes) {
                        self.push(text)?;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        Ok(())
    }

    /// REST only returns the latest page. Include stream trades in each
    /// deduplicated replay before checking cumulative fill quantities.
    pub(super) fn merge_trades(
        &self,
        tracker: &mut OrderTracker,
        trades: &mut Vec<WsTrade>,
    ) -> Result<(), ExecutionError> {
        let mut buffered = self.0.borrow_mut();
        // A stream order may be the only mapping for a trade without an
        // external ID when the order has already fallen off the REST page.
        for orders in buffered
            .iter()
            .filter_map(|update| update.orders.as_deref())
        {
            tracker.index_snapshot(orders)?;
        }
        buffered.retain_mut(|update| {
            if let Some(mut batch) = update.trades.take() {
                trades.append(&mut batch);
            }
            update.orders.is_some()
        });
        Ok(())
    }

    pub(super) fn replay(
        self,
        tracker: &mut OrderTracker,
        output: &WorkerOutput,
    ) -> Result<(), ExecutionError> {
        for update in self.0.into_inner() {
            update.apply(tracker, output)?;
        }
        Ok(())
    }

    pub(super) async fn monitor(
        &self,
        socket: &mut Socket,
        settlement: impl Future<Output = Result<(), Interrupt>>,
    ) -> Result<(), Interrupt> {
        tokio::pin!(settlement);
        loop {
            let frame = tokio::select! {
                // Check queued fatal events before accepting a ready re-arm.
                biased;
                frame = socket.next() => frame,
                result = &mut settlement => return result,
            };
            match frame {
                Some(Ok(Message::Binary(bytes))) => {
                    if let Ok(text) = std::str::from_utf8(&bytes) {
                        self.push(text).map_err(Interrupt::Failed)?;
                    }
                }
                other => {
                    if let Some(text) = read_frame(socket, other, "Extended")
                        .await
                        .map_err(Interrupt::Lost)?
                    {
                        self.push(&text).map_err(Interrupt::Failed)?;
                    }
                }
            }
        }
    }
}
