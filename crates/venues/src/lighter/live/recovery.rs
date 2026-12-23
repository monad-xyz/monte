//! Recovering a lost connection, or a batch whose reply never came, without
//! stopping the strategy.
//!
//! Transaction outcomes, order updates, and trades sent while the connection
//! was down are gone, so recovery first makes the account's orders final,
//! then reads how each ended:
//!
//! 1. Reconnect and subscribe, read the API key's nonce again (a batch in
//!    flight may or may not have consumed some), and cancel every order on
//!    the market. Split keys cancel by client ID on the original key so
//!    a late cancel cannot sweep another key's new quotes.
//! 2. Settle each open order from the account's active and recently ended
//!    orders, and count the trades it missed from the trade history, read
//!    back to the oldest open order's submission. Trades already counted are
//!    skipped by ID. An order ends once the venue shows it ended and its
//!    trades add up to what the venue says it filled.
//! 3. Check that the account's position is what the counted trades add up
//!    to. A mismatch means something was missed, and is fatal.
//!
//! A placement still queued when the connection dropped never went out, so it
//! is rejected at once. One sent but never shown may or may not have arrived;
//! absence never proves rejection. Stop on unresolved exposure at the deadline.
//!
//! While recovering, the strategy's submits are refused rather than queued,
//! so no quote goes out at a stale price, and its cancels are recorded as
//! requested: the cancel-all already covers them.

use super::super::orders::{CancelAction, MAX_BATCH, recovery::Recovery};
use super::{Session, VENUE, open_session};
use crate::live_session::{
    Interrupt, SessionEnd, fatal, next_recovery_command, position_confirmed, retry_until,
};
use crate::recovery::{Action, Reply, Step};
use crate::worker::{WorkerCommand, now_timestamp_ns};
use monte_execution::{ExecutionError, OrderEvent, RejectReason};
use std::time::Duration;
use tokio::time::timeout_at;
use tokio::time::{Instant, sleep};

/// Trades read back before the oldest open order's submission, for clock
/// skew between this host and the venue.
pub(super) const TRADE_LOOKBACK_MS: u64 = 5_000;

impl Session {
    /// Reconnect and settle every open order. An error ends the session.
    pub(super) async fn recover(&mut self, reason: String) -> Result<(), SessionEnd> {
        eprintln!(
            "Lighter connection lost ({reason}); reconnecting to settle {} open orders",
            self.orders.open_orders().len()
        );
        let lost = self.orders.lose_connection(now_timestamp_ns());
        self.output.emit_all(lost);
        let started = Instant::now();
        let since = self
            .orders
            .oldest_open_ms()
            .map(|ms| ms.saturating_sub(TRADE_LOOKBACK_MS));
        let mut recovery = Recovery::start(&mut self.orders, self.limits).map_err(fatal)?;
        let mut mismatch = None;
        while let Some(step) = recovery.episode.step {
            let deadline = recovery.episode.deadline();
            let expired = || fatal(ExecutionError::new("Lighter recovery deadline exceeded"));
            if Instant::now() >= deadline {
                return Err(mismatch.map(fatal).unwrap_or_else(expired));
            }
            let actions = match step {
                Step::Connect => {
                    timeout_at(
                        deadline,
                        retry_until(deadline, "Lighter reconnect", async || {
                            self.reconnect().await
                        }),
                    )
                    .await
                    .map_err(|_| expired())?
                    .map_err(|e| fatal(ExecutionError::new(e)))?;
                    recovery.episode.reply(Reply::Connected).map_err(fatal)?
                }
                Step::Read => {
                    let market = self.orders.units().market_index;
                    let token = self
                        .auth
                        .get(&mut self.orders)
                        .map_err(|e| fatal(ExecutionError::new(e)))?;
                    let (inactive, trades, active) = timeout_at(deadline, async {
                        let inactive = self.rest.inactive_orders(market, &token).await;
                        let trades = match since {
                            Some(since) => self.rest.trades_since(market, since, &token).await,
                            None => Ok(Vec::new()),
                        };
                        let active = self.rest.active_orders(Some(market), &token).await;
                        (inactive, trades, active)
                    })
                    .await
                    .map_err(|_| expired())?;
                    let read = |result: Result<Vec<serde_json::Value>, String>| {
                        result
                            .inspect_err(|e| eprintln!("Lighter recovery read failed: {e}"))
                            .ok()
                    };
                    let (events, actions) = recovery
                        .reconcile(
                            &mut self.orders,
                            read(active),
                            read(inactive),
                            read(trades),
                            now_timestamp_ns(),
                        )
                        .map_err(fatal)?;
                    self.output.emit_all(events);
                    actions
                }
                Step::Position => {
                    let read = timeout_at(deadline, self.rest.account())
                        .await
                        .map_err(|_| mismatch.take().map(fatal).unwrap_or_else(expired))?
                        .and_then(|account| self.orders.account_position(&account));
                    mismatch = position_confirmed(
                        VENUE,
                        read.clone(),
                        self.orders.position(),
                        true,
                        |p| self.orders.position_text(p),
                    )
                    .err();
                    recovery
                        .episode
                        .reply(read.map_or(Reply::Failed, Reply::Position))
                        .map_err(|e| fatal(mismatch.take().unwrap_or(e)))?
                }
                Step::Drain => {
                    while let Ok(command) = self.commands.try_recv() {
                        self.output.answered_locally(&command);
                        self.on_recovery_command(command);
                        if Instant::now() >= deadline {
                            return Err(expired());
                        }
                    }
                    recovery.episode.reply(Reply::Drained).map_err(fatal)?
                }
                Step::Arm => return Err(fatal(ExecutionError::new("unexpected Lighter re-arm"))),
            };
            for action in actions {
                let deadline = recovery.episode.deadline();
                let mut retry = false;
                timeout_at(
                    deadline,
                    retry_until(deadline, "Lighter sweep", async || {
                        let refresh = std::mem::replace(&mut retry, true);
                        self.sweep(&recovery, &action, refresh).await
                    }),
                )
                .await
                .map_err(|_| expired())?
                .map_err(|e| fatal(ExecutionError::new(e)))?;
            }
            if matches!(
                (step, recovery.episode.step),
                (Step::Read, Some(Step::Read))
                    | (Step::Position, Some(Step::Position | Step::Read))
            ) {
                match timeout_at(deadline, self.idle(self.limits.poll)).await {
                    Ok(Ok(())) => {}
                    Err(_) => return Err(mismatch.map(fatal).unwrap_or_else(expired)),
                    Ok(Err(Interrupt::Shutdown)) => return Err(SessionEnd::Shutdown),
                    Ok(Err(Interrupt::Failed(e))) => return Err(fatal(e)),
                    Ok(Err(Interrupt::Lost(reason))) => {
                        eprintln!("Lighter connection lost again ({reason})");
                        self.orders.lose_connection(now_timestamp_ns());
                        recovery.episode.lost().map_err(fatal)?;
                    }
                }
            }
        }
        self.last_frame = Instant::now();
        self.opened = Instant::now();
        eprintln!(
            "Lighter reconnected after {:.1}s; position {}",
            started.elapsed().as_secs_f64(),
            self.orders.position_text(self.orders.position())
        );
        Ok(())
    }

    async fn reconnect(&mut self) -> Result<(), String> {
        let token = self.auth.fresh(&mut self.orders)?;
        let market = self.orders.units().market_index;
        self.socket = open_session(&self.websocket_url, &self.rest, market, &token).await?;
        if let Some(taker) = &mut self.taker {
            taker.socket = super::connect(&self.websocket_url).await?;
            taker.last_frame = Instant::now();
            self.orders.reset_nonce(0, self.rest.next_nonce().await?);
            self.orders.reset_nonce(1, taker.rest.next_nonce().await?);
        }
        Ok(())
    }

    async fn sweep(
        &mut self,
        recovery: &Recovery,
        action: &Action,
        refresh: bool,
    ) -> Result<(), String> {
        match action {
            Action::CancelMarket if self.taker.is_none() => self.sweep_key(0).await?,
            Action::CancelByKey(targets) => {
                for (&key, ids) in targets {
                    let rest = if key == 0 {
                        &self.rest
                    } else {
                        &self.taker.as_ref().ok_or("missing Lighter taker key")?.rest
                    };
                    // A failed send can consume any prefix of the batch.
                    if refresh {
                        self.orders.reset_nonce(key, rest.next_nonce().await?);
                    }
                    for chunk in recovery.targets(ids).chunks(MAX_BATCH) {
                        let batch = self.orders.cancel_indexes(key, chunk, now_timestamp_ns())?;
                        if let super::SendReply::Refused { code, message } =
                            rest.send(&batch).await?
                        {
                            return Err(format!(
                                "Lighter refused recovery cancels ({code:?}): {message}"
                            ));
                        }
                    }
                }
            }
            _ => return Err("invalid Lighter recovery sweep".to_owned()),
        }
        Ok(())
    }

    /// Wait `duration`, answering the socket and the strategy's requests.
    async fn idle(&mut self, duration: Duration) -> Result<(), Interrupt> {
        let until = sleep(duration);
        tokio::pin!(until);
        while let Some(command) =
            next_recovery_command(&mut self.socket, &mut self.commands, VENUE, until.as_mut())
                .await?
        {
            self.output.answered_locally(&command);
            self.on_recovery_command(command);
        }
        Ok(())
    }

    fn on_recovery_command(&mut self, command: WorkerCommand) {
        let now = now_timestamp_ns();
        match &command {
            WorkerCommand::Cancel(request) => match self.orders.cancel(request) {
                CancelAction::Queued | CancelAction::Deferred => {
                    // The cancel-all covers it.
                    self.orders.cover_queued_cancels();
                }
                CancelAction::CancelledLocally => {
                    self.output.emit(OrderEvent::CancelAccepted {
                        timestamp: now,
                        internal_order_id: request.internal_order_id.clone(),
                        transaction_hash: None,
                    });
                }
                CancelAction::Refused(reason) => {
                    self.output.emit_all(command.rejected(now, reason));
                }
            },
            WorkerCommand::CancelAll(cancels) => {
                for cancel in cancels {
                    self.on_recovery_command(WorkerCommand::Cancel(cancel.clone()));
                }
            }
            WorkerCommand::Submit(_) | WorkerCommand::Replace(_) => {
                self.output.emit_all(command.rejected(
                    now,
                    RejectReason::Reconnecting("Lighter is reconnecting".to_owned()),
                ));
            }
        }
    }
}
