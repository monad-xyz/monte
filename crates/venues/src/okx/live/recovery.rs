//! Recovering a lost OKX private WebSocket connection:
//!
//! 1. Reject every unsent queued request as `NotSent` and drain untimed actions.
//! 2. Reconnect, log in, and resubscribe to `orders`, retrying with backoff up
//!    to `limits.reconnect` while rejecting any incoming commands as `Reconnecting`.
//! 3. Cancel every open order via REST `cancel-batch-orders`.
//! 4. Poll `GET /api/v5/trade/order` (reconciling `Accepted` and any accepted
//!    amend *before* applying fills) and `GET /api/v5/trade/fills` for each
//!    open order until all are settled.
//! 5. Confirm the account's position (perps) or base balance (spot) matches
//!    what the counted fills add up to; any mismatch is fatal.
//! 6. Re-arm OKX's `cancel-all-after` dead-man switch before resuming trading.

use super::{DEAD_MAN_SWITCH_TIMEOUT_SECS, Session, VENUE, open_session};
use crate::live_session::{
    SessionEnd, disconnected, drain_commands_during_recovery, fatal as session_fatal, read_frame,
    reject_command_during_recovery, retry_until_or_shutdown,
};
use crate::okx::MarketKind;
use crate::recovery::native::{Book, Recovery};
use crate::worker::now_timestamp_ns;
use futures_util::StreamExt;
use monte_execution::ExecutionError;
use tokio::time::{Instant, sleep};

/// Base tolerance for spot base balance reconciliation (scaled with balance
/// magnitude for large-unit spot tokens).
const SPOT_BALANCE_TOLERANCE: f64 = 1e-8;

impl Session {
    pub(super) async fn recover(&mut self, reason: String) -> Result<(), SessionEnd> {
        eprintln!("{VENUE} connection lost ({reason}); recovering");
        let disconnected_events = self.orders.clear_queues_on_disconnect(now_timestamp_ns());
        if !disconnected_events.is_empty() {
            self.output.emit_all(disconnected_events);
        }
        self.untimed.drain(&self.output);

        let kind = self.orders.units().kind();
        let inst_id = self.orders.units().inst_id().to_owned();
        let reconnect_deadline = Instant::now() + self.limits.reconnect;
        let url = self.websocket_url.clone();
        let creds = self.credentials.clone();

        // Reconnect while rejecting any strategy commands that arrive in the
        // meantime (and timing each rejected command locally).
        let socket = retry_until_or_shutdown(
            reconnect_deadline,
            "OKX reconnect",
            &mut self.commands,
            &self.output,
            VENUE,
            || async { open_session(&url, &creds, kind, &inst_id).await },
        )
        .await
        .ok_or(SessionEnd::Shutdown)?
        .map_err(|error| {
            session_fatal(ExecutionError::new(format!("OKX reconnect failed: {error}")))
        })?;
        self.socket = socket;
        self.last_frame = Instant::now();

        self.reject_ready_commands()?;

        let settle_deadline = Instant::now() + self.limits.settle;
        self.settle_open_orders(&inst_id, settle_deadline).await?;
        let mut recovery = Recovery::new(VENUE, settle_deadline, true).map_err(session_fatal)?;
        self.confirm_account_state(settle_deadline, &mut recovery)
            .await?;

        self.drain_dead_man_refresh().await;
        if let Err(error) = self
            .rest
            .cancel_all_after(DEAD_MAN_SWITCH_TIMEOUT_SECS)
            .await
        {
            return Err(SessionEnd::Fatal {
                error: ExecutionError::new(format!(
                    "OKX could not re-arm dead-man switch after recovery: {error}"
                )),
                connected: true,
            });
        }

        recovery.armed().map_err(session_fatal)?;
        // Refuse anything queued during settlement, position confirmation, or
        // dead-man switch re-arm so stale pre-recovery orders never enter `trade()`.
        self.reject_ready_commands()?;
        recovery.drained().map_err(session_fatal)?;
        eprintln!("{VENUE} recovered");
        Ok(())
    }

    fn reject_ready_commands(&mut self) -> Result<(), SessionEnd> {
        if drain_commands_during_recovery(&mut self.commands, &self.output, VENUE) {
            Err(SessionEnd::Shutdown)
        } else {
            Ok(())
        }
    }

    fn reject_during_recovery(&mut self, command: crate::worker::WorkerCommand) {
        reject_command_during_recovery(command, &self.output, VENUE);
    }

    /// Wait up to `self.limits.poll` between recovery REST polls while still
    /// draining WebSocket frames (keeping the socket alive and detecting
    /// disconnects) and exiting immediately if the strategy drops the venue.
    async fn wait_poll(&mut self) -> Result<(), SessionEnd> {
        let wake = sleep(self.limits.poll);
        tokio::pin!(wake);
        loop {
            tokio::select! {
                biased;
                _ = &mut wake => return Ok(()),
                command = self.commands.recv() => {
                    let Some(command) = command else {
                        return Err(SessionEnd::Shutdown);
                    };
                    self.reject_during_recovery(command);
                }
                frame = self.socket.next() => {
                    match read_frame(&mut self.socket, frame, VENUE).await {
                        Ok(Some(_)) | Ok(None) => {
                            self.last_frame = Instant::now();
                        }
                        Err(reason) => return Err(disconnected(reason)),
                    }
                }
            }
        }
    }

    async fn settle_open_orders(
        &mut self,
        inst_id: &str,
        deadline: Instant,
    ) -> Result<(), SessionEnd> {
        loop {
            self.reject_ready_commands()?;
            let open = self.orders.open_cl_ord_ids();
            if open.is_empty() {
                return Ok(());
            }
            let _ = self.rest.cancel_batch_by_cl_ord_id(inst_id, &open).await;
            let mut all_settled = true;
            for cl_ord_id in open {
                let status = match self.rest.order_status(inst_id, &cl_ord_id).await {
                    Ok(status) => status,
                    Err(error) => {
                        if Instant::now() >= deadline {
                            return Err(SessionEnd::Fatal {
                                error: ExecutionError::new(format!(
                                    "OKX recovery failed to read order {cl_ord_id}: {error}"
                                )),
                                connected: true,
                            });
                        }
                        all_settled = false;
                        continue;
                    }
                };
                let mut order_events = Vec::new();
                if let Some(ref item) = status {
                    // Reconcile `Accepted` and any accepted amend (`sz`) BEFORE
                    // applying missed fills.
                    self.orders
                        .reconcile_order_pre_fills(
                            &cl_ord_id,
                            item,
                            now_timestamp_ns(),
                            &mut order_events,
                        )
                        .map_err(|e| SessionEnd::Fatal {
                            error: e,
                            connected: true,
                        })?;
                    if let Some(ord_id) = item["ordId"].as_str().filter(|s| !s.is_empty()) {
                        let fills = match self.rest.fills_for_order(inst_id, ord_id).await {
                            Ok(fills) => fills,
                            Err(error) => {
                                if !order_events.is_empty() {
                                    self.output.emit_all(order_events);
                                }
                                if Instant::now() >= deadline {
                                    return Err(SessionEnd::Fatal {
                                        error: ExecutionError::new(format!(
                                            "OKX recovery failed to read fills for {ord_id}: {error}"
                                        )),
                                        connected: true,
                                    });
                                }
                                all_settled = false;
                                continue;
                            }
                        };
                        self.orders
                            .settle_fills(&cl_ord_id, &fills, now_timestamp_ns(), &mut order_events)
                            .map_err(|e| SessionEnd::Fatal {
                                error: e,
                                connected: true,
                            })?;
                    }
                }
                let settled = self
                    .orders
                    .settle_order_status(
                        &cl_ord_id,
                        status.as_ref(),
                        now_timestamp_ns(),
                        &mut order_events,
                    )
                    .map_err(|e| SessionEnd::Fatal {
                        error: e,
                        connected: true,
                    })?;
                if !order_events.is_empty() {
                    self.output.emit_all(order_events);
                }
                if !settled {
                    all_settled = false;
                }
            }
            if all_settled {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(SessionEnd::Fatal {
                    error: ExecutionError::new(format!(
                        "OKX recovery timed out settling {} open orders",
                        self.orders.open_cl_ord_ids().len()
                    )),
                    connected: true,
                });
            }
            self.wait_poll().await?;
        }
    }

    async fn recovery_book(&self) -> Book {
        let inst_id = self.orders.units().inst_id();
        Book::after_sweep(
            VENUE,
            self.orders.has_open_orders(),
            self.rest.pending_orders_for(inst_id).await,
            async |ids| self.rest.cancel_batch_by_ord_id(inst_id, &ids).await,
        )
        .await
    }

    async fn confirm_account_state(
        &mut self,
        deadline: Instant,
        recovery: &mut Recovery,
    ) -> Result<(), SessionEnd> {
        let units = self.orders.units().clone();
        match units.kind() {
            MarketKind::Perp => {
                let expected = self.orders.position_lots();
                loop {
                    self.reject_ready_commands()?;
                    let read = self.rest.position_lots(&units).await;
                    let past_deadline = Instant::now() >= deadline;
                    match recovery.position(
                        self.recovery_book().await,
                        read,
                        expected,
                        past_deadline,
                        |lots| format!("{}", units.signed_lots_to_base(lots)),
                    ) {
                        Ok(true) => return Ok(()),
                        Ok(false) => self.wait_poll().await?,
                        Err(error) => {
                            return Err(SessionEnd::Fatal {
                                error,
                                connected: true,
                            });
                        }
                    }
                }
            }
            MarketKind::Spot => {
                let expected = self.orders.base_balance();
                let tol = SPOT_BALANCE_TOLERANCE.max(expected.abs() * 1e-9);
                let base = units.base().to_owned();
                loop {
                    self.reject_ready_commands()?;
                    let read = self.rest.base_balance(&base).await;
                    let past_deadline = Instant::now() >= deadline;
                    match recovery.balance(
                        self.recovery_book().await,
                        &base,
                        read,
                        expected,
                        tol,
                        past_deadline,
                    ) {
                        Ok(true) => return Ok(()),
                        Ok(false) => self.wait_poll().await?,
                        Err(error) => {
                            return Err(SessionEnd::Fatal {
                                error,
                                connected: true,
                            });
                        }
                    }
                }
            }
        }
    }
}
