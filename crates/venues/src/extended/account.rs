//! Extended account updates shared by live trading and recovery.
use super::orders::{OrderTracker, WsOrder, WsTrade};
use crate::live_session::{Interrupt, Socket, read_frame};
use crate::worker::{WorkerOutput, now_timestamp_ns};
use futures_util::StreamExt;
use monte_execution::ExecutionError;
use serde::Deserialize;
use serde_json::Value;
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

/// REST snapshots cover only the strategy market. Inspect account-wide fatal
/// events immediately, but replay ordinary updates after REST has indexed IDs
/// and reconciled the position.
pub(super) async fn monitor_settlement(
    socket: &mut Socket,
    settlement: impl Future<Output = Result<(), Interrupt>>,
) -> Result<Vec<AccountUpdate>, Interrupt> {
    let mut buffered = Vec::new();
    tokio::pin!(settlement);
    loop {
        let frame = tokio::select! {
            // Check queued fatal events before accepting a ready re-arm.
            biased;
            frame = socket.next() => frame,
            result = &mut settlement => {
                result?;
                return Ok(buffered);
            }
        };
        let update = match frame {
            Some(Ok(Message::Binary(bytes))) => {
                let Ok(text) = std::str::from_utf8(&bytes) else {
                    continue;
                };
                AccountUpdate::parse(text)
            }
            other => {
                let Some(text) = read_frame(socket, other, "Extended")
                    .await
                    .map_err(Interrupt::Lost)?
                else {
                    continue;
                };
                AccountUpdate::parse(&text)
            }
        }
        .map_err(Interrupt::Failed)?;
        for order in update.orders.iter().flatten() {
            order.check_account_status().map_err(Interrupt::Failed)?;
        }
        for trade in update.trades.iter().flatten() {
            trade.check_account_status().map_err(Interrupt::Failed)?;
        }
        if update.orders.is_some() || update.trades.is_some() {
            buffered.push(update);
        }
    }
}
