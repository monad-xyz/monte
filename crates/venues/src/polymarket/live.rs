//! Live Polymarket CLOB order entry running on a dedicated `polymarket-oe`
//! worker thread (`WorkerVenue`).
//!
//! - **Startup:** validates the configured instrument and tick size against
//!   Polymarket's `/book` and `/markets/{condition_id}`, cancels any resting
//!   orders in this market through `resting_at_startup` (refusing to start if
//!   orders rest in another market), seeds existing trade IDs so historical
//!   fills are never misread on reconnect, reads the starting conditional share
//!   balance, and connects to the authenticated User WebSocket.
//! - **Orders:** submits EIP-712 signed V2/V3 orders over `POST /order`,
//!   cancels via `DELETE /order`, and handles `CancelAll` via
//!   `DELETE /cancel-market-orders` scoped to `(condition_id, token_id)`.
//! - **Timestamps:** times every request via `UntimedRequests` +
//!   `WorkerOutput::time` (`send_start_ts` after signing, `send_done_ts` on
//!   HTTP reply, default timing for local refusals/drops).
//! - **Recovery:** on User WS disconnect or 30 s silence, reconnects with
//!   backoff, reconciles every open order (`GET /data/order/{id}`) and recent
//!   fills (`GET /data/trades`), verifies the share balance matches
//!   `starting_balance + session_net_fill_qty`, and fails fatally on any
//!   unexplained fill or balance mismatch. On fatal or shutdown with open
//!   orders, cancels all orders on the market.

use super::orders::{PolymarketOrderTracker, WsOrderMessage, WsTradeMessage};
use super::rest::{
    PolymarketMarketInfo, PolymarketRestClient, classify_cancel_reject, classify_submit_reject,
};
use super::signing::{
    AMOY_CHAIN_ID, POLYGON_CHAIN_ID, PolymarketApiCredentials, PolymarketSignatureType,
    PolymarketSigner, PostOrderBody, UnsignedOrderV2,
};
use super::units::quantize_limit_order;
use super::{DEFAULT_REST_URL, DEFAULT_USER_WS_URL};
use crate::live_session::{
    self, RecoveryLimits, SessionEnd, Socket, connect, drain_commands_after_fatal,
    drain_commands_during_recovery, retry_until_or_shutdown, send_json, send_text,
    spawn_session_with,
};
use crate::resting_at_startup::{RestingAtStartup, RestingOrders, cancel_resting_at_startup};
use crate::wallet_balances::WalletBalance;
use crate::worker::{
    COMMAND_CAPACITY, UntimedRequests, VenueEvent, WorkerCommand, WorkerOutput, WorkerVenue,
    now_timestamp_ns,
};
use futures_util::StreamExt;
use monte_core::{InstrumentId, OrderType, TimeInForce};
use monte_execution::{ExecutionError, OrderEvent, RejectReason, SubmitOrderRequest};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio::time::{Instant, interval};
use tokio_tungstenite::tungstenite::Message;

const VENUE_NAME: &str = "Polymarket";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const WS_PING_INTERVAL: Duration = Duration::from_secs(10);
const WS_SILENCE_TIMEOUT: Duration = Duration::from_secs(30);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
const BALANCE_TOLERANCE: f64 = 1e-4;

/// Polymarket network selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PolymarketNetwork {
    #[default]
    Mainnet,
    Amoy,
}

impl PolymarketNetwork {
    pub fn chain_id(self) -> u64 {
        match self {
            Self::Mainnet => POLYGON_CHAIN_ID,
            Self::Amoy => AMOY_CHAIN_ID,
        }
    }

    pub fn default_rest_url(self) -> &'static str {
        DEFAULT_REST_URL
    }

    pub fn default_user_ws_url(self) -> &'static str {
        DEFAULT_USER_WS_URL
    }
}

/// Configuration for connecting a live Polymarket order-entry worker.
#[derive(Clone, Debug)]
pub struct PolymarketLiveConfig {
    pub instrument: InstrumentId,
    pub token_id: String,
    pub tick_size: f64,
    pub network: PolymarketNetwork,
    pub signature_type: PolymarketSignatureType,
    pub funder_address: Option<String>,
    pub private_key_hex: String,
    pub credentials: PolymarketApiCredentials,
    /// When `true`, signs against ExchangeV3 (domain version `"3"`); defaults to
    /// `false` (CTF Exchange V2 / NegRisk V2, domain version `"2"`).
    pub use_exchange_v3: bool,
    /// When `true`, sends `POST /v1/heartbeats` every 5 s to keep Polymarket's
    /// server-side dead-man's switch alive.
    pub enable_heartbeats: bool,
    pub rest_url_override: Option<String>,
    pub ws_url_override: Option<String>,
}

/// Parameters for reading Polymarket wallet balances (outcome shares + USDC/pUSD).
#[derive(Clone, Debug)]
pub struct PolymarketBalanceParams {
    pub rest_url: String,
    pub token_id: String,
    pub outcome_label: String,
    pub signer_address: [u8; 20],
    pub signature_type: PolymarketSignatureType,
    pub credentials: PolymarketApiCredentials,
}

/// Synchronous wallet balance read for `wallet_balances.rs` and `venue_position.rs`.
/// Returns the conditional outcome share balance first (base) and collateral
/// USDC/pUSD second (quote), matching every other spot venue reader.
pub fn read_polymarket_wallet_balances(
    params: &PolymarketBalanceParams,
) -> Result<Vec<WalletBalance>, String> {
    let client =
        PolymarketRestClient::new(&params.rest_url, params.signer_address, params.credentials.clone())?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to build Polymarket balance runtime: {e}"))?;
    rt.block_on(async {
        let shares = client
            .get_balance("CONDITIONAL", Some(&params.token_id), params.signature_type)
            .await
            .map_err(|e| format!("Polymarket CONDITIONAL balance: {e}"))?;
        let collateral = client
            .get_balance("COLLATERAL", None, params.signature_type)
            .await
            .map_err(|e| format!("Polymarket COLLATERAL balance: {e}"))?;
        Ok(vec![
            WalletBalance {
                asset: params.outcome_label.clone(),
                kind: "spot".to_owned(),
                amount: format!("{shares:.6}"),
            },
            WalletBalance {
                asset: "USDC".to_owned(),
                kind: "collateral".to_owned(),
                amount: format!("{collateral:.6}"),
            },
        ])
    })
}

/// Connect to Polymarket CLOB, run startup validation and resting-order cleanup,
/// and spawn the `polymarket-oe` worker thread.
pub fn connect_polymarket_live_venue(
    config: PolymarketLiveConfig,
) -> Result<(WorkerVenue, PolymarketMarketInfo), ExecutionError> {
    connect_polymarket_live_venue_with_limits(config, RecoveryLimits::default())
}

pub(crate) fn connect_polymarket_live_venue_with_limits(
    config: PolymarketLiveConfig,
    limits: RecoveryLimits,
) -> Result<(WorkerVenue, PolymarketMarketInfo), ExecutionError> {
    let (tx, rx) = mpsc::channel::<WorkerCommand>(COMMAND_CAPACITY);
    spawn_session_with(
        VENUE_NAME,
        "polymarket-oe",
        tx,
        STARTUP_TIMEOUT,
        move |rt, output| {
            let rest_url = config
                .rest_url_override
                .clone()
                .unwrap_or_else(|| config.network.default_rest_url().to_owned());
            let ws_url = config
                .ws_url_override
                .clone()
                .unwrap_or_else(|| config.network.default_user_ws_url().to_owned());

            let signer = PolymarketSigner::new(
                &config.private_key_hex,
                config.funder_address.as_deref(),
                config.signature_type,
                config.network.chain_id(),
            )?;
            let rest = PolymarketRestClient::new(
                &rest_url,
                signer.signer_address(),
                config.credentials.clone(),
            )?;

            let info = rt.block_on(rest.fetch_market_info(
                &config.token_id,
                config.instrument.as_str(),
                config.tick_size,
            ))?;

            // Cancel any resting orders in our market and refuse to start if
            // orders rest in another market.
            let mut startup_cleaner = PolymarketStartupCleaner {
                rt,
                rest: &rest,
                token_id: &config.token_id,
                condition_id: &info.definition.condition_id,
            };
            cancel_resting_at_startup(&mut startup_cleaner, VENUE_NAME)
                .map_err(|e| e.to_string())?;

            // Read starting conditional share balance and seed existing trade IDs.
            let (starting_balance, existing_trades) = rt.block_on(async {
                let bal = rest
                    .get_balance("CONDITIONAL", Some(&config.token_id), signer.signature_type())
                    .await
                    .map_err(|e| format!("failed to read starting share balance: {e}"))?;
                let trades = rest
                    .get_trades(
                        Some(&info.definition.condition_id),
                        Some(&config.token_id),
                        None,
                    )
                    .await
                    .map_err(|e| format!("failed to read existing trades: {e}"))?;
                Ok::<_, String>((bal, trades))
            })?;

            // Connect and subscribe to the User WebSocket before returning ready.
            let socket = rt.block_on(connect_and_subscribe_user_ws(
                &ws_url,
                &config.credentials,
                &info.definition.condition_id,
            ))?;

            let mut tracker = PolymarketOrderTracker::new(
                config.token_id.clone(),
                info.definition.condition_id.clone(),
            );
            tracker.seed_existing_trades(&existing_trades);

            let worker = PolymarketWorker {
                instrument: config.instrument,
                ws_url,
                rest,
                signer,
                credentials: config.credentials,
                info: info.clone(),
                use_exchange_v3: config.use_exchange_v3,
                enable_heartbeats: config.enable_heartbeats,
                starting_balance,
                tracker,
                untimed: UntimedRequests::default(),
                next_salt: initial_salt(),
                heartbeat_id: None,
                limits,
            };

            Ok((info, worker.run(socket, rx, output)))
        },
    )
}

fn initial_salt() -> u64 {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1);
    // Keep within JS safe integer range (< 2^53) as Polymarket's server parses JSON numbers.
    (now_ms & 0x0000_FFFF_FFFF_FFFF).max(1)
}

struct PolymarketStartupCleaner<'a> {
    rt: &'a tokio::runtime::Runtime,
    rest: &'a PolymarketRestClient,
    token_id: &'a str,
    condition_id: &'a str,
}

impl RestingAtStartup for PolymarketStartupCleaner<'_> {
    type Order = String;

    fn resting_orders(&mut self) -> Result<RestingOrders<Self::Order>, ExecutionError> {
        let all = self
            .rt
            .block_on(self.rest.get_open_orders(None, None))
            .map_err(|e| ExecutionError::new(format!("Polymarket GET /data/orders: {e}")))?;
        let mut own = Vec::new();
        let mut foreign = Vec::new();
        for order in all {
            if order.asset_id == self.token_id {
                own.push(order.id);
            } else {
                foreign.push(format!("{} (asset {})", order.id, order.asset_id));
            }
        }
        let other_market = if foreign.is_empty() {
            None
        } else {
            Some(ExecutionError::new(format!(
                "Polymarket account has {} resting order(s) in another market: {}",
                foreign.len(),
                foreign.join(", ")
            )))
        };
        Ok(RestingOrders::with_other_market(own, other_market))
    }

    fn cancel(&mut self, orders: &[Self::Order]) -> Result<(), ExecutionError> {
        if orders.is_empty() {
            return Ok(());
        }
        self.rt
            .block_on(
                self.rest
                    .cancel_market_orders(self.condition_id, self.token_id),
            )
            .map_err(|e| ExecutionError::new(format!("Polymarket startup cancel failed: {e}")))?;
        Ok(())
    }
}

async fn connect_and_subscribe_user_ws(
    ws_url: &str,
    creds: &PolymarketApiCredentials,
    condition_id: &str,
) -> Result<Socket, String> {
    let mut socket = connect(ws_url).await?;
    let sub = json!({
        "auth": {
            "apiKey": creds.api_key,
            "secret": creds.secret(),
            "passphrase": creds.passphrase(),
        },
        "type": "user",
        "markets": [condition_id],
    });
    send_json(&mut socket, &sub).await?;
    Ok(socket)
}

struct PolymarketWorker {
    instrument: InstrumentId,
    ws_url: String,
    rest: PolymarketRestClient,
    signer: PolymarketSigner,
    credentials: PolymarketApiCredentials,
    info: PolymarketMarketInfo,
    use_exchange_v3: bool,
    enable_heartbeats: bool,
    starting_balance: f64,
    tracker: PolymarketOrderTracker,
    untimed: UntimedRequests,
    next_salt: u64,
    heartbeat_id: Option<String>,
    limits: RecoveryLimits,
}

impl PolymarketWorker {
    async fn run(
        mut self,
        mut socket: Socket,
        mut commands: mpsc::Receiver<WorkerCommand>,
        mut output: WorkerOutput,
    ) {
        loop {
            match self.run_session(&mut socket, &mut commands, &output).await {
                SessionEnd::Shutdown => {
                    self.cancel_all_on_exit().await;
                    self.untimed.drain(&output);
                    return;
                }
                SessionEnd::Fatal { error, .. } => {
                    self.cancel_all_on_exit().await;
                    self.untimed.drain(&output);
                    output.stop(error);
                    drain_commands_after_fatal(&mut commands, &output).await;
                    return;
                }
                SessionEnd::Disconnected(reason) => {
                    eprintln!("{VENUE_NAME}: User WS disconnected ({reason}); recovering");
                    self.untimed.drain(&output);
                    match self.recover(&mut commands, &output).await {
                        Ok(Some(new_socket)) => {
                            socket = new_socket;
                        }
                        Ok(None) => {
                            self.cancel_all_on_exit().await;
                            return;
                        }
                        Err(error) => {
                            self.cancel_all_on_exit().await;
                            output.stop(error);
                            drain_commands_after_fatal(&mut commands, &output).await;
                            return;
                        }
                    }
                }
            }
        }
    }

    async fn run_session(
        &mut self,
        socket: &mut Socket,
        commands: &mut mpsc::Receiver<WorkerCommand>,
        output: &WorkerOutput,
    ) -> SessionEnd {
        let mut ping_tick = interval(WS_PING_INTERVAL);
        ping_tick.tick().await;
        let mut hb_tick = interval(HEARTBEAT_INTERVAL);
        hb_tick.tick().await;
        let mut last_rx = Instant::now();

        loop {
            tokio::select! {
                cmd = commands.recv() => {
                    let Some(command) = cmd else {
                        return SessionEnd::Shutdown;
                    };
                    if let Err(err) = self.handle_command(command, output).await {
                        return live_session::fatal(err);
                    }
                }
                frame = socket.next() => {
                    match frame {
                        Some(Ok(Message::Text(text))) => {
                            last_rx = Instant::now();
                            let trimmed = text.trim();
                            if trimmed.eq_ignore_ascii_case("PONG") || trimmed.is_empty() {
                                continue;
                            }
                            if let Err(err) = self.handle_ws_text(trimmed, output) {
                                return live_session::fatal(err);
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            last_rx = Instant::now();
                            let _ = futures_util::SinkExt::send(socket, Message::Pong(payload)).await;
                        }
                        Some(Ok(Message::Pong(_))) => {
                            last_rx = Instant::now();
                        }
                        Some(Ok(Message::Close(frame))) => {
                            return live_session::disconnected(format!("closed: {frame:?}"));
                        }
                        Some(Ok(_)) => {
                            last_rx = Instant::now();
                        }
                        Some(Err(err)) => {
                            return live_session::disconnected(format!("read error: {err}"));
                        }
                        None => {
                            return live_session::disconnected("EOF".to_owned());
                        }
                    }
                }
                _ = ping_tick.tick() => {
                    if last_rx.elapsed() > WS_SILENCE_TIMEOUT {
                        return live_session::disconnected(format!(
                            "no User WS frame for {}s",
                            WS_SILENCE_TIMEOUT.as_secs()
                        ));
                    }
                    if let Err(err) = send_text(socket, "PING").await {
                        return live_session::disconnected(format!("PING failed: {err}"));
                    }
                }
                _ = hb_tick.tick(), if self.enable_heartbeats => {
                    match self.rest.post_heartbeat(self.heartbeat_id.as_deref()).await {
                        Ok(resp) => self.heartbeat_id = Some(resp.heartbeat_id),
                        Err(err) => {
                            return live_session::disconnected(format!("heartbeat failed: {err}"));
                        }
                    }
                }
            }
        }
    }

    async fn handle_command(
        &mut self,
        command: WorkerCommand,
        output: &WorkerOutput,
    ) -> Result<(), ExecutionError> {
        self.untimed.take(&command);
        match command {
            WorkerCommand::Submit(request) => self.handle_submit(request, output).await,
            WorkerCommand::Cancel(request) => self.handle_cancel(request, output).await,
            WorkerCommand::CancelAll(requests) => self.handle_cancel_all(requests, output).await,
            WorkerCommand::Replace(request) => {
                let now = now_timestamp_ns();
                let reason = RejectReason::InvalidOrder(
                    "Polymarket does not support native order modify".to_owned(),
                );
                let id = request.submit.internal_order_id.clone();
                output.emit_all(
                    request
                        .replacement()
                        .rejected(now, reason, None)
                        .into_iter()
                        .map(VenueEvent::local),
                );
                self.untimed.not_sent(output, &id);
                Ok(())
            }
        }
    }

    async fn handle_submit(
        &mut self,
        request: SubmitOrderRequest,
        output: &WorkerOutput,
    ) -> Result<(), ExecutionError> {
        let internal_id = request.internal_order_id.clone();
        if request.instrument != self.instrument {
            output.emit(VenueEvent::local(OrderEvent::Rejected {
                timestamp: now_timestamp_ns(),
                internal_order_id: internal_id.clone(),
                reason: RejectReason::InvalidOrder(format!(
                    "order instrument {} does not match {}",
                    request.instrument, self.instrument
                )),
                transaction_hash: None,
            }));
            self.untimed.not_sent(output, &internal_id);
            return Ok(());
        }

        let (order_type_str, post_only) = match (request.order_type, request.time_in_force, request.post_only) {
            (OrderType::Limit, TimeInForce::Gtc, true) => ("GTC", Some(true)),
            (OrderType::Limit, TimeInForce::Gtc, false) => ("GTC", None),
            (OrderType::Ioc, _, false) | (OrderType::Limit, TimeInForce::Ioc, false) => ("FAK", None),
            (OrderType::Ioc, _, true) | (OrderType::Limit, TimeInForce::Ioc, true) => {
                output.emit(VenueEvent::local(OrderEvent::Rejected {
                    timestamp: now_timestamp_ns(),
                    internal_order_id: internal_id.clone(),
                    reason: RejectReason::InvalidOrder(
                        "postOnly is only supported on GTC/GTD orders on Polymarket".to_owned(),
                    ),
                    transaction_hash: None,
                }));
                self.untimed.not_sent(output, &internal_id);
                return Ok(());
            }
        };

        let quantized = match quantize_limit_order(
            request.side,
            request.price,
            request.quantity,
            self.info.rounding,
            self.info.min_order_size,
        ) {
            Ok(q) => q,
            Err(reason) => {
                output.emit(VenueEvent::local(OrderEvent::Rejected {
                    timestamp: now_timestamp_ns(),
                    internal_order_id: internal_id.clone(),
                    reason,
                    transaction_hash: None,
                }));
                self.untimed.not_sent(output, &internal_id);
                return Ok(());
            }
        };

        let salt = self.next_salt;
        self.next_salt = self.next_salt.wrapping_add(1).max(1);
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let unsigned = UnsignedOrderV2 {
            salt,
            maker: self.signer.funder_address(),
            signer: self.signer.order_signer_address(),
            token_id: self.info.definition.token_id.clone(),
            maker_amount: quantized.maker_amount,
            taker_amount: quantized.taker_amount,
            side: quantized.side,
            signature_type: self.signer.signature_type(),
            timestamp_ms,
            metadata: [0u8; 32],
            builder: [0u8; 32],
            expiration: 0,
        };
        let signed = match self.signer.sign_order_v2(
            &unsigned,
            self.info.definition.neg_risk,
            self.use_exchange_v3,
        ) {
            Ok(s) => s,
            Err(err) => {
                output.emit(VenueEvent::local(OrderEvent::Rejected {
                    timestamp: now_timestamp_ns(),
                    internal_order_id: internal_id.clone(),
                    reason: RejectReason::InvalidOrder(err),
                    transaction_hash: None,
                }));
                self.untimed.not_sent(output, &internal_id);
                return Ok(());
            }
        };
        let body = PostOrderBody {
            order: signed,
            order_type: order_type_str,
            owner: self.credentials.api_key.clone(),
            post_only,
            defer_exec: None,
        };

        let send_start = now_timestamp_ns();
        let result = self.rest.post_order(&body).await;
        let send_done = now_timestamp_ns();

        match result {
            Ok(resp) => {
                self.untimed
                    .sent(output, [&internal_id], send_start, Some(send_done));
                let events = self.tracker.on_post_order_response(&request, resp);
                output.emit_all(events);
            }
            Err(err) => {
                let done = err.status.map(|_| send_done);
                self.untimed.sent(output, [&internal_id], send_start, done);
                let reason = match err.status {
                    Some(status) => classify_submit_reject(Some(status), &err.message),
                    None => RejectReason::NotSent(err.message),
                };
                output.emit(VenueEvent::local(OrderEvent::Rejected {
                    timestamp: send_done,
                    internal_order_id: internal_id,
                    reason,
                    transaction_hash: None,
                }));
            }
        }
        Ok(())
    }

    async fn handle_cancel(
        &mut self,
        request: monte_execution::CancelOrderRequest,
        output: &WorkerOutput,
    ) -> Result<(), ExecutionError> {
        let internal_id = request.internal_order_id.clone();
        let Some(venue_id) = self
            .tracker
            .mark_cancel_requested(&internal_id)
            .or_else(|| request.venue_order_id.as_ref().map(|v| v.as_str().to_owned()))
        else {
            output.emit(VenueEvent::local(OrderEvent::CancelRejected {
                timestamp: now_timestamp_ns(),
                internal_order_id: internal_id.clone(),
                reason: RejectReason::OrderNotLive("missing Polymarket venue order ID".to_owned()),
                transaction_hash: None,
            }));
            self.untimed.not_sent(output, &internal_id);
            return Ok(());
        };

        let send_start = now_timestamp_ns();
        let result = self.rest.cancel_order(&venue_id).await;
        let send_done = now_timestamp_ns();

        match result {
            Ok(resp) => {
                self.untimed
                    .sent(output, [&internal_id], send_start, Some(send_done));
                let events = self
                    .tracker
                    .on_cancel_order_response(&internal_id, &venue_id, resp);
                output.emit_all(events);
            }
            Err(err) => {
                let done = err.status.map(|_| send_done);
                self.untimed.sent(output, [&internal_id], send_start, done);
                let reason = match err.status {
                    Some(status) => classify_cancel_reject(Some(status), &err.message),
                    None => RejectReason::NotSent(err.message),
                };
                output.emit(VenueEvent::local(OrderEvent::CancelRejected {
                    timestamp: send_done,
                    internal_order_id: internal_id,
                    reason,
                    transaction_hash: None,
                }));
            }
        }
        Ok(())
    }

    async fn handle_cancel_all(
        &mut self,
        requests: Vec<monte_execution::CancelOrderRequest>,
        output: &WorkerOutput,
    ) -> Result<(), ExecutionError> {
        let ids: Vec<_> = requests
            .iter()
            .map(|r| r.internal_order_id.clone())
            .collect();
        self.tracker.mark_cancel_all_requested(&ids);

        let send_start = now_timestamp_ns();
        let result = self
            .rest
            .cancel_market_orders(
                &self.info.definition.condition_id,
                &self.info.definition.token_id,
            )
            .await;
        let send_done = now_timestamp_ns();

        match result {
            Ok(resp) => {
                self.untimed.sent(output, ids.iter(), send_start, Some(send_done));
                let events = self.tracker.on_cancel_all_response(&ids, resp);
                output.emit_all(events);
            }
            Err(err) => {
                let done = err.status.map(|_| send_done);
                self.untimed.sent(output, ids.iter(), send_start, done);
                let reason = match err.status {
                    Some(status) => classify_cancel_reject(Some(status), &err.message),
                    None => RejectReason::NotSent(err.message),
                };
                for id in ids {
                    output.emit(VenueEvent::local(OrderEvent::CancelRejected {
                        timestamp: send_done,
                        internal_order_id: id,
                        reason: reason.clone(),
                        transaction_hash: None,
                    }));
                }
            }
        }
        Ok(())
    }

    fn handle_ws_text(&mut self, text: &str, output: &WorkerOutput) -> Result<(), ExecutionError> {
        let value: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(_) => return Ok(()),
        };
        if let Some(arr) = value.as_array() {
            for item in arr {
                self.handle_ws_value(item, output)?;
            }
        } else if value.is_object() {
            self.handle_ws_value(&value, output)?;
        }
        Ok(())
    }

    fn handle_ws_value(
        &mut self,
        value: &Value,
        output: &WorkerOutput,
    ) -> Result<(), ExecutionError> {
        let Some(event_type) = value.get("event_type").and_then(Value::as_str) else {
            return Ok(());
        };
        match event_type {
            "order" => {
                if let Ok(msg) = serde_json::from_value::<WsOrderMessage>(value.clone()) {
                    let events = self.tracker.on_ws_order(&msg)?;
                    output.emit_all(events);
                }
            }
            "trade" => {
                if let Ok(msg) = serde_json::from_value::<WsTradeMessage>(value.clone()) {
                    let events = self.tracker.on_ws_trade(&msg)?;
                    output.emit_all(events);
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn recover(
        &mut self,
        commands: &mut mpsc::Receiver<WorkerCommand>,
        output: &WorkerOutput,
    ) -> Result<Option<Socket>, ExecutionError> {
        if drain_commands_during_recovery(commands, output, VENUE_NAME) {
            return Ok(None);
        }
        let reconnect_deadline = Instant::now() + self.limits.reconnect;
        let ws_url = self.ws_url.clone();
        let creds = self.credentials.clone();
        let condition_id = self.info.definition.condition_id.clone();

        let socket = match retry_until_or_shutdown(
            reconnect_deadline,
            "Polymarket User WS reconnect",
            commands,
            output,
            VENUE_NAME,
            || connect_and_subscribe_user_ws(&ws_url, &creds, &condition_id),
        )
        .await
        {
            Some(Ok(s)) => s,
            None => return Ok(None),
            Some(Err(err)) => return Err(ExecutionError::new(err)),
        };

        // Reconcile fills from REST trade history.
        let trades = self
            .rest
            .get_trades(
                Some(&self.info.definition.condition_id),
                Some(&self.info.definition.token_id),
                None,
            )
            .await
            .map_err(|e| ExecutionError::new(format!("Polymarket reconnect trades read: {e}")))?;
        for trade in &trades {
            let events = self.tracker.reconcile_trade(trade)?;
            output.emit_all(events);
        }

        // Reconcile every open order from REST.
        for venue_id in self.tracker.open_venue_order_ids() {
            let record = self
                .rest
                .get_order(&venue_id)
                .await
                .map_err(|e| ExecutionError::new(format!("Polymarket reconnect order read: {e}")))?;
            let events = self
                .tracker
                .reconcile_order_status(&venue_id, record.as_ref());
            output.emit_all(events);
        }

        // Verify share balance matches starting_balance + session_net_fill_qty.
        let actual_balance = self
            .rest
            .get_balance(
                "CONDITIONAL",
                Some(&self.info.definition.token_id),
                self.signer.signature_type(),
            )
            .await
            .map_err(|e| ExecutionError::new(format!("Polymarket reconnect balance read: {e}")))?;
        let expected_balance = self.starting_balance + self.tracker.session_net_fill_qty();
        if (actual_balance - expected_balance).abs() > BALANCE_TOLERANCE {
            return Err(ExecutionError::new(format!(
                "Polymarket balance mismatch after reconnect: expected {expected_balance:.6} shares, account holds {actual_balance:.6}"
            )));
        }

        if drain_commands_during_recovery(commands, output, VENUE_NAME) {
            return Ok(None);
        }

        Ok(Some(socket))
    }

    async fn cancel_all_on_exit(&self) {
        if !self.tracker.has_open_orders() {
            return;
        }
        let _ = self
            .rest
            .cancel_market_orders(
                &self.info.definition.condition_id,
                &self.info.definition.token_id,
            )
            .await;
    }
}
