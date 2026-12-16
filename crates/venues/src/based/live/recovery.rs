//! Recovering a lost Based User Data Stream, dead-man switch refresh failure,
//! `userStreamResync` (`c=false`), or ambiguous REST order reply:
//!
//! 1. Abort in-flight REST tasks, flush untimed records, and reject queued commands.
//! 2. Re-sync server time, mint a fresh `listenKey`, reconnect the User Data Stream,
//!    and re-arm `countdownCancelAll` (perps).
//! 3. Cancel every open order on the symbol over REST (`DELETE /fapi/v1/allOpenOrders`).
//! 4. Poll `GET /fapi/v1/order` and `GET /fapi/v1/userTrades` (paginated at 500/page)
//!    until every tracked order is terminal.
//! 5. Confirm the account's position (Perp) or base balance (Spot) matches startup + fills.

use super::{DEAD_MAN_HORIZON_MS, Session, open_user_stream};
use crate::live_session::{
    Interrupt, balance_confirmed, drain_commands_during_recovery, position_confirmed,
    retry_until_or_shutdown, wait_poll_commands,
};
use crate::worker::now_timestamp_ns;
use monte_execution::ExecutionError;
use tokio::time::Instant;

impl Session {
    pub(super) async fn recover(&mut self, reason: String) -> Result<(), Interrupt> {
        eprintln!("Based: connection lost ({reason}); recovering");
        self.inflight_rest.abort_all();
        while self.inflight_rest.join_next().await.is_some() {}
        self.untimed.drain(&self.output);
        self.reject_queued_commands()?;

        let reconnect_deadline = Instant::now() + self.limits.reconnect;
        let _ = self.rest.sync_server_time().await;
        let user_stream_url = self.user_stream_url.clone();
        let category = self.category;
        let rest = &self.rest;
        let (user_stream, listen_key) = retry_until_or_shutdown(
            reconnect_deadline,
            "Based reconnect",
            &mut self.commands,
            &self.output,
            "Based",
            || async {
                let (ws, listen_key) = open_user_stream(&user_stream_url, rest).await?;
                if category == crate::based::Category::Perp {
                    rest.countdown_cancel_all(DEAD_MAN_HORIZON_MS)
                        .await
                        .map_err(|e| format!("re-arm dead-man switch: {e}"))?;
                }
                Ok((ws, listen_key))
            },
        )
        .await
        .ok_or(Interrupt::Shutdown)?
        .map_err(|e| {
            Interrupt::Failed(ExecutionError::new(format!("Based reconnect failed: {e}")))
        })?;

        self.user_stream = user_stream;
        self.listen_key = listen_key;
        self.last_user_stream_frame = Instant::now();
        self.user_stream_connected_at = Instant::now();
        self.stream_gap_since = None;
        self.keepalive_needed = false;
        self.keepalive_failures = 0;
        self.keepalive_inflight = false;

        let settle_deadline = Instant::now() + self.limits.settle;

        let rest = &self.rest;
        retry_until_or_shutdown(
            settle_deadline,
            "Based recovery cancel-all",
            &mut self.commands,
            &self.output,
            "Based",
            || async { rest.cancel_all_open_orders().await },
        )
        .await
        .ok_or(Interrupt::Shutdown)?
        .map_err(|e| {
            Interrupt::Failed(ExecutionError::new(format!(
                "Based recovery cancel-all failed: {e}"
            )))
        })?;

        loop {
            self.reject_queued_commands()?;
            let now_ns = now_timestamp_ns();

            let orphaned = self.orders.settle_orphaned_modify_children(now_ns);
            if !orphaned.is_empty() {
                self.output.emit_all(orphaned);
            }

            let open = self.orders.open_order_client_ids();
            let mut queried = Vec::with_capacity(open.len());
            let mut all_queries_ok = true;
            for (internal_id, cloid, _) in &open {
                match self.rest.query_order(cloid).await {
                    Ok(status) => {
                        let settle_as = match &status {
                            Some(s) => {
                                let (settle_as, events) =
                                    self.orders.resolve_rest_status(internal_id, s, now_ns);
                                if !events.is_empty() {
                                    self.output.emit_all(events);
                                }
                                settle_as
                            }
                            None => internal_id.clone(),
                        };
                        queried.push((settle_as, status));
                    }
                    Err(error) => {
                        all_queries_ok = false;
                        if Instant::now() >= settle_deadline {
                            return Err(Interrupt::Failed(ExecutionError::new(format!(
                                "Based recovery order query failed: {error}"
                            ))));
                        }
                    }
                }
            }

            let mut trades_ok = false;
            if all_queries_ok {
                let from_id = self
                    .orders
                    .last_trade_id()
                    .and_then(|id| id.checked_add(1));
                match self.rest.user_trades(self.session_start_ms, from_id).await {
                    Ok(trades) => {
                        let events = self
                            .orders
                            .settle_trades(&trades, now_ns)
                            .map_err(Interrupt::Failed)?;
                        if !events.is_empty() {
                            self.output.emit_all(events);
                        }
                        trades_ok = true;
                    }
                    Err(error) => {
                        if Instant::now() >= settle_deadline {
                            return Err(Interrupt::Failed(ExecutionError::new(format!(
                                "Based recovery trade history failed: {error}"
                            ))));
                        }
                    }
                }
            }

            if trades_ok {
                for (internal_id, status) in &queried {
                    let events = self
                        .orders
                        .settle_order(internal_id, status.as_ref(), now_ns);
                    if !events.is_empty() {
                        self.output.emit_all(events);
                    }
                }
            }

            let past_deadline = Instant::now() >= settle_deadline;
            if !self.orders.has_open_orders() {
                let confirmed = match self.category {
                    crate::based::Category::Perp => {
                        let read = self.rest.read_perp_position(&self.orders.units).await;
                        let expected = self.orders.expected_perp_position_steps();
                        let units = &self.orders.units;
                        position_confirmed("Based", read, expected, past_deadline, |steps| {
                            units.signed_qty_to_string(steps)
                        })
                        .map_err(Interrupt::Failed)?
                    }
                    crate::based::Category::Spot => {
                        let expected = self.orders.expected_spot_base_balance();
                        let tolerance = self.orders.units.step_size() * 0.25;
                        let read = self.rest.read_spot_base_balance(&self.orders.base).await;
                        balance_confirmed(
                            "Based spot",
                            &self.orders.base,
                            read,
                            expected,
                            tolerance,
                            past_deadline,
                        )
                        .map_err(Interrupt::Failed)?
                    }
                };
                if confirmed {
                    if self.category == crate::based::Category::Perp
                        && let Err(error) = self
                            .rest
                            .countdown_cancel_all(DEAD_MAN_HORIZON_MS)
                            .await
                    {
                        if past_deadline {
                            return Err(Interrupt::Failed(ExecutionError::new(format!(
                                "Based recovery dead-man switch re-arm failed: {error}"
                            ))));
                        }
                        eprintln!("Based recovery dead-man switch re-arm failed: {error}");
                        wait_poll_commands(
                            self.limits.poll,
                            &mut self.commands,
                            &self.output,
                            "Based",
                        )
                        .await?;
                        continue;
                    }
                    self.orders.clear_stream_gap();
                    eprintln!("Based: connection recovered");
                    return Ok(());
                }
            } else if past_deadline {
                return Err(Interrupt::Failed(ExecutionError::new(
                    "Based recovery timed out with orders still open",
                )));
            }

            wait_poll_commands(self.limits.poll, &mut self.commands, &self.output, "Based").await?;
        }
    }

    fn reject_queued_commands(&mut self) -> Result<(), Interrupt> {
        if drain_commands_during_recovery(&mut self.commands, &self.output, "Based") {
            Err(Interrupt::Shutdown)
        } else {
            Ok(())
        }
    }
}
