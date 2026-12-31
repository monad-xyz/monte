//! Authenticated Coinbase Advanced Trade REST client (`/api/v3/brokerage/...`).

use super::super::orders::{
    CancelOrderResult, CreateOrderReply, RestOrder, classify_create_failure,
};
use super::super::signing::CoinbaseSigner;
use super::super::units::BrokerageProduct;
use crate::order_sender::{OrderRequest, OrderSender, OrderSenderConfig};
use crate::worker::now_timestamp_ns;
use monte_core::Timestamp;
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::Duration;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_PAGES: usize = 20;
/// Enough for a cancel and a few submits at once.
const ORDER_CONNECTIONS: usize = 4;
/// Coinbase closes a connection idle for 400 seconds (measured 2026-12-31).
const ORDER_IDLE_LIMIT: Duration = Duration::from_secs(300);
/// Coinbase closes a connection that has carried no request after 15 seconds,
/// so send one. This endpoint is public.
const WARM_UP_PATH: &str = "/api/v3/brokerage/time";

#[derive(Clone)]
pub(crate) struct Rest {
    /// Every read. Submits and cancels go through `orders`.
    client: reqwest::Client,
    orders: OrderSender,
    base_url: String,
    host: String,
    signer: CoinbaseSigner,
}

/// When a submit or cancel was sent.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SendTimes {
    pub send_start_ts: Timestamp,
    /// Empty if the write did not finish.
    pub send_done_ts: Option<Timestamp>,
}

pub(crate) struct RestCreateOutcome {
    pub reply: CreateOrderReply,
    pub sent: SendTimes,
}

pub(crate) struct RestCancelOutcome {
    pub results: Vec<CancelOrderResult>,
    pub sent: SendTimes,
}

#[derive(Debug)]
pub(crate) enum RestError {
    /// HTTP 401/403 or JWT signing failure (fatal). `sent` is `None` when
    /// signing failed before any network send.
    Auth {
        message: String,
        sent: Option<SendTimes>,
    },
    /// HTTP 429: rate-limited (rejects order(s) as `RateLimited`).
    RateLimited {
        message: String,
        sent: SendTimes,
    },
    /// Network error, timeout, or 5xx: outcome unknown (triggers recovery).
    Transport {
        message: String,
        sent: SendTimes,
    },
}

impl Rest {
    /// Opens the connections orders will use, so call it on the runtime that
    /// sends them.
    pub(crate) async fn connect(base_url: &str, signer: CoinbaseSigner) -> Result<Self, String> {
        let base_url = base_url.trim_end_matches('/').to_owned();
        let host = extract_host(&base_url)?;
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| format!("cannot build Coinbase HTTP client: {e}"))?;
        let orders = OrderSender::connect(OrderSenderConfig {
            venue: "Coinbase",
            base_url: base_url.clone(),
            headers: vec![("content-type", "application/json".to_owned())],
            timeout: REQUEST_TIMEOUT,
            connections: ORDER_CONNECTIONS,
            idle_limit: ORDER_IDLE_LIMIT,
            warm_up_path: Some(WARM_UP_PATH),
        })
        .await?;
        Ok(Self {
            client,
            orders,
            base_url,
            host,
            signer,
        })
    }

    pub(crate) async fn get_product(&self, product_id: &str) -> Result<BrokerageProduct, String> {
        let path = format!("/api/v3/brokerage/products/{product_id}");
        let value = self.get_json(&path, &[]).await?;
        serde_json::from_value(value)
            .map_err(|e| format!("Coinbase product {product_id} decode failed: {e}"))
    }

    /// List every `OPEN`, `PENDING`, `QUEUED`, or `CANCEL_QUEUED` order across
    /// all products.
    ///
    /// Coinbase's `historical/batch` API rejects pairing `OPEN` with any other
    /// `order_status` (HTTP 400), so `OPEN` is queried separately from
    /// `PENDING`/`QUEUED`/`CANCEL_QUEUED` and deduplicated by `order_id`.
    pub(crate) async fn list_open_orders(&self) -> Result<Vec<RestOrder>, String> {
        self.list_open_orders_for(None).await
    }

    /// List every `OPEN`, `PENDING`, `QUEUED`, or `CANCEL_QUEUED` order for
    /// `product_id` (or all products when `None`).
    pub(crate) async fn list_open_orders_for(
        &self,
        product_id: Option<&str>,
    ) -> Result<Vec<RestOrder>, String> {
        let mut open = self
            .list_orders_filtered(product_id, &["OPEN"], None)
            .await?;
        let pending = self
            .list_orders_filtered(product_id, &["PENDING", "QUEUED", "CANCEL_QUEUED"], None)
            .await?;
        let mut seen: HashSet<String> = open
            .iter()
            .filter(|o| !o.order_id.is_empty())
            .map(|o| o.order_id.clone())
            .collect();
        for order in pending {
            if order.order_id.is_empty() || seen.insert(order.order_id.clone()) {
                open.push(order);
            }
        }
        Ok(open)
    }

    /// List orders for `product_id` (all statuses if `statuses` is empty),
    /// optionally bounded by RFC 3339 `start_date`. Fails if pagination would
    /// truncate.
    pub(crate) async fn list_orders_filtered(
        &self,
        product_id: Option<&str>,
        statuses: &[&str],
        start_date: Option<&str>,
    ) -> Result<Vec<RestOrder>, String> {
        let path = "/api/v3/brokerage/orders/historical/batch";
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut query: Vec<(&str, String)> = vec![("limit", "250".to_owned())];
            if let Some(pid) = product_id {
                query.push(("product_ids", pid.to_owned()));
            }
            for status in statuses {
                query.push(("order_status", (*status).to_owned()));
            }
            if let Some(start) = start_date {
                query.push(("start_date", start.to_owned()));
            }
            if let Some(c) = &cursor {
                query.push(("cursor", c.clone()));
            }
            let value = self.get_json(path, &query).await?;
            let page: ListOrdersPage = serde_json::from_value(value)
                .map_err(|e| format!("Coinbase list orders decode failed: {e}"))?;
            all.extend(page.orders);
            if !page.has_next {
                return Ok(all);
            }
            let Some(next) = page.cursor.filter(|c| !c.is_empty()) else {
                return Err(
                    "Coinbase list orders returned has_next=true without a cursor".to_owned(),
                );
            };
            cursor = Some(next);
        }
        Err(format!(
            "Coinbase list orders exceeded {MAX_PAGES} pages ({} orders fetched); refusing to truncate",
            all.len()
        ))
    }

    pub(crate) async fn get_order(&self, order_id: &str) -> Result<Option<RestOrder>, String> {
        let path = format!("/api/v3/brokerage/orders/historical/{order_id}");
        let token = self.signer.build_rest_jwt("GET", &self.host, &path)?;
        let url = format!("{}{path}", self.base_url);
        let response = self
            .client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| format!("Coinbase get_order({order_id}): {}", e.without_url()))?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let text = response
            .text()
            .await
            .map_err(|e| format!("Coinbase get_order({order_id}) body: {e}"))?;
        if !status.is_success() {
            return Err(format!("Coinbase get_order({order_id}) ({status}): {text}"));
        }
        let wrapper: GetOrderWrapper = serde_json::from_str(&text)
            .map_err(|e| format!("Coinbase get_order({order_id}) decode: {e}: {text}"))?;
        Ok(wrapper.order)
    }

    /// Read the total spot balance (`available_balance + hold`) of `currency`
    /// across the account's active spot wallets.
    pub(crate) async fn currency_balance(&self, currency: &str) -> Result<f64, String> {
        let accounts = self.list_accounts().await?;
        sum_currency_balance(&accounts, currency)
    }

    pub(crate) async fn list_accounts(&self) -> Result<Vec<AccountEntry>, String> {
        let path = "/api/v3/brokerage/accounts";
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut query = vec![("limit", "250".to_owned())];
            if let Some(c) = &cursor {
                query.push(("cursor", c.clone()));
            }
            let value = self.get_json(path, &query).await?;
            let page: ListAccountsPage = serde_json::from_value(value)
                .map_err(|e| format!("Coinbase list accounts decode failed: {e}"))?;
            all.extend(page.accounts);
            if !page.has_next {
                return Ok(all);
            }
            let Some(next) = page.cursor.filter(|c| !c.is_empty()) else {
                return Err(
                    "Coinbase list accounts returned has_next=true without a cursor".to_owned(),
                );
            };
            cursor = Some(next);
        }
        Err(format!(
            "Coinbase list accounts exceeded {MAX_PAGES} pages ({} accounts fetched); refusing to truncate",
            all.len()
        ))
    }

    /// Submit one order to `POST /api/v3/brokerage/orders`.
    /// `send_start_ts` is taken after JWT signing, just before the HTTP call.
    pub(crate) async fn create_order(
        &self,
        payload: &Value,
    ) -> Result<RestCreateOutcome, RestError> {
        let path = "/api/v3/brokerage/orders";
        let (status, text, sent) = self
            .post_timed(path, "create_order", payload.to_string())
            .await?;

        if !status.is_success() {
            let reason = parse_http_error_reason(&text);
            return Ok(RestCreateOutcome {
                reply: CreateOrderReply::Rejected { reason },
                sent,
            });
        }

        let parsed: CreateOrderWire = serde_json::from_str(&text).map_err(|e| RestError::Transport {
            message: format!("Coinbase create_order invalid JSON ({e}): {text}"),
            sent,
        })?;
        let reply = if parsed.success {
            let order_id = parsed
                .success_response
                .and_then(|s| s.order_id)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| RestError::Transport {
                    message: format!("Coinbase create_order succeeded without order_id: {text}"),
                    sent,
                })?;
            CreateOrderReply::Accepted { order_id }
        } else {
            let err = parsed.error_response.unwrap_or_default();
            let code = first_non_empty(&[
                &err.new_order_failure_reason,
                &err.preview_failure_reason,
                &err.error,
            ]);
            let msg = first_non_empty(&[&err.error_details, &err.message]);
            CreateOrderReply::Rejected {
                reason: classify_create_failure(code, msg),
            }
        };
        Ok(RestCreateOutcome {
            reply,
            sent,
        })
    }

    /// Cancel one or more orders via `POST /api/v3/brokerage/orders/batch_cancel`.
    pub(crate) async fn batch_cancel(
        &self,
        order_ids: &[String],
    ) -> Result<RestCancelOutcome, RestError> {
        let path = "/api/v3/brokerage/orders/batch_cancel";
        let body = json!({ "order_ids": order_ids }).to_string();
        let (status, text, sent) =
            self.post_timed(path, "batch_cancel", body).await?;

        // Non-5xx 4xx (other than 401/403/429 handled by post_timed) is a
        // client/order refusal, not a transport outage: reject each cancel in
        // the batch instead of tearing down the WebSocket.
        if !status.is_success() {
            let reason = format!("HTTP {status}: {text}");
            let results = order_ids
                .iter()
                .map(|id| CancelOrderResult {
                    success: false,
                    failure_reason: reason.clone(),
                    order_id: id.clone(),
                })
                .collect();
            return Ok(RestCancelOutcome {
                results,
                sent,
            });
        }

        let parsed: BatchCancelWire = serde_json::from_str(&text).map_err(|e| RestError::Transport {
            message: format!("Coinbase batch_cancel invalid JSON ({e}): {text}"),
            sent,
        })?;
        Ok(RestCancelOutcome {
            results: parsed.results,
            sent,
        })
    }

    /// Shared timed POST for `create_order` and `batch_cancel`: signs JWT,
    /// takes `send_start_ts` just before the HTTP send, and maps 401/403, 429,
    /// 5xx, and transport errors uniformly.
    async fn post_timed(
        &self,
        path: &str,
        what: &str,
        body: String,
    ) -> Result<(StatusCode, String, SendTimes), RestError> {
        let token = self
            .signer
            .build_rest_jwt("POST", &self.host, path)
            .map_err(|message| RestError::Auth {
                message,
                sent: None,
            })?;
        let send_start_ts = now_timestamp_ns();
        let result = self
            .orders
            .send(&OrderRequest {
                method: Method::POST,
                path,
                headers: &[("authorization", &["Bearer ", &token])],
                body: body.as_bytes(),
            })
            .await;
        let sent = SendTimes {
            send_start_ts,
            send_done_ts: match &result {
                Ok(reply) => reply.timing.send_done_ts,
                Err(failure) => failure.timing.send_done_ts,
            },
        };
        // Recovery follows even when nothing was sent: it costs little, and
        // means Coinbase cannot be reached.
        let reply = result.map_err(|failure| RestError::Transport {
            message: format!("Coinbase {what} ({}): {}", failure.sent, failure.message),
            sent,
        })?;
        let status = StatusCode::from_u16(reply.status).map_err(|e| RestError::Transport {
            message: format!("Coinbase {what}: {e}"),
            sent,
        })?;
        let text = String::from_utf8_lossy(&reply.body).into_owned();

        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(RestError::Auth {
                message: format!("Coinbase {what} auth refused ({status}): {text}"),
                sent: Some(sent),
            });
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(RestError::RateLimited {
                message: format!("Coinbase {what} rate limited (429): {text}"),
                sent,
            });
        }
        if status.is_server_error() {
            return Err(RestError::Transport {
                message: format!("Coinbase {what} server error ({status}): {text}"),
                sent,
            });
        }
        Ok((status, text, sent))
    }

    async fn get_json(&self, path: &str, query: &[(&str, String)]) -> Result<Value, String> {
        let token = self.signer.build_rest_jwt("GET", &self.host, path)?;
        let url = format!("{}{path}", self.base_url);
        let response = self
            .client
            .get(&url)
            .bearer_auth(&token)
            .query(query)
            .send()
            .await
            .map_err(|e| format!("Coinbase GET {path}: {}", e.without_url()))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|e| format!("Coinbase GET {path} body: {e}"))?;
        if !status.is_success() {
            return Err(format!("Coinbase GET {path} refused ({status}): {text}"));
        }
        serde_json::from_str(&text)
            .map_err(|e| format!("Coinbase GET {path} invalid JSON ({e}): {text}"))
    }
}

pub(crate) fn extract_host(url: &str) -> Result<String, String> {
    let without_scheme = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url);
    let host = without_scheme.split('/').next().unwrap_or("").trim();
    if host.is_empty() {
        return Err(format!("Coinbase URL {url:?} has no host"));
    }
    Ok(host.to_owned())
}

fn first_non_empty<'a>(candidates: &[&'a str]) -> &'a str {
    candidates
        .iter()
        .copied()
        .find(|s| !s.trim().is_empty() && *s != "UNKNOWN_FAILURE_REASON")
        .unwrap_or("")
}

fn parse_http_error_reason(body: &str) -> monte_execution::RejectReason {
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        let code = value["error"].as_str().unwrap_or("");
        let msg = value["message"].as_str().unwrap_or("");
        return classify_create_failure(code, msg);
    }
    classify_create_failure("", body)
}

#[derive(Deserialize)]
struct ListOrdersPage {
    #[serde(default)]
    orders: Vec<RestOrder>,
    #[serde(default)]
    has_next: bool,
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct GetOrderWrapper {
    #[serde(default)]
    order: Option<RestOrder>,
}

#[derive(Deserialize)]
struct CreateOrderWire {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    success_response: Option<CreateOrderSuccessWire>,
    #[serde(default)]
    error_response: Option<CreateOrderErrorWire>,
}

#[derive(Deserialize)]
struct CreateOrderSuccessWire {
    #[serde(default)]
    order_id: Option<String>,
}

#[derive(Default, Deserialize)]
struct CreateOrderErrorWire {
    #[serde(default)]
    error: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    error_details: String,
    #[serde(default)]
    preview_failure_reason: String,
    #[serde(default)]
    new_order_failure_reason: String,
}

#[derive(Deserialize)]
struct BatchCancelWire {
    #[serde(default)]
    results: Vec<CancelOrderResult>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct AccountEntry {
    #[serde(default)]
    pub currency: String,
    #[serde(default, rename = "type")]
    pub account_type: String,
    #[serde(default)]
    pub active: Option<bool>,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub retail_portfolio_id: String,
    #[serde(default)]
    pub available_balance: Option<BalanceAmount>,
    #[serde(default)]
    pub hold: Option<BalanceAmount>,
}

impl AccountEntry {
    /// True if this account entry belongs to the active spot trading wallet
    /// (excluding deleted accounts, vaults, and futures/perp margin accounts).
    fn is_spot_trading(&self) -> bool {
        if self.deleted || self.active == Some(false) {
            return false;
        }
        let ty = self.account_type.trim().to_ascii_uppercase();
        if ty.is_empty() {
            return true;
        }
        matches!(
            ty.as_str(),
            "ACCOUNT_TYPE_CRYPTO" | "ACCOUNT_TYPE_FIAT" | "ACCOUNT_TYPE_UNSPECIFIED"
        )
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct BalanceAmount {
    #[serde(default)]
    pub value: String,
}

#[derive(Deserialize)]
struct ListAccountsPage {
    #[serde(default)]
    accounts: Vec<AccountEntry>,
    #[serde(default)]
    has_next: bool,
    #[serde(default)]
    cursor: Option<String>,
}

fn parse_balance_amount(opt: Option<&BalanceAmount>, field: &str, currency: &str) -> Result<f64, String> {
    let Some(amount) = opt else {
        return Ok(0.0);
    };
    let text = amount.value.trim();
    if text.is_empty() {
        return Ok(0.0);
    }
    let value = text.parse::<f64>().map_err(|_| {
        format!("Coinbase {currency} {field} {text:?} is not a number")
    })?;
    if !value.is_finite() || value < 0.0 {
        return Err(format!("Coinbase {currency} {field} {text:?} is invalid"));
    }
    Ok(value)
}

pub(crate) fn sum_currency_balance(accounts: &[AccountEntry], currency: &str) -> Result<f64, String> {
    let mut total = 0.0;
    for account in accounts {
        if !account.is_spot_trading() || !account.currency.eq_ignore_ascii_case(currency) {
            continue;
        }
        total += parse_balance_amount(account.available_balance.as_ref(), "available_balance", currency)?;
        total += parse_balance_amount(account.hold.as_ref(), "hold", currency)?;
    }
    Ok(total)
}

/// Blocking fetch of `GET /api/v3/brokerage/products/{product_id}` for startup
/// configuration in `crates/runtime`.
pub fn fetch_brokerage_product_blocking(
    rest_url: &str,
    product_id: &str,
    signer: &CoinbaseSigner,
) -> Result<BrokerageProduct, String> {
    let base_url = rest_url.trim_end_matches('/');
    let host = extract_host(base_url)?;
    let path = format!("/api/v3/brokerage/products/{product_id}");
    let token = signer.build_rest_jwt("GET", &host, &path)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| format!("cannot build Coinbase HTTP client: {e}"))?;
    let response = client
        .get(format!("{base_url}{path}"))
        .bearer_auth(&token)
        .send()
        .map_err(|e| format!("Coinbase GET {path}: {}", e.without_url()))?;
    let status = response.status();
    let text = response
        .text()
        .map_err(|e| format!("Coinbase GET {path} body: {e}"))?;
    if !status.is_success() {
        return Err(format!("Coinbase GET {path} refused ({status}): {text}"));
    }
    serde_json::from_str(&text)
        .map_err(|e| format!("Coinbase product {product_id} decode failed: {e}"))
}

fn fetch_accounts_blocking(
    rest_url: &str,
    signer: &CoinbaseSigner,
) -> Result<Vec<AccountEntry>, String> {
    let base_url = rest_url.trim_end_matches('/');
    let host = extract_host(base_url)?;
    let path = "/api/v3/brokerage/accounts";
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| format!("cannot build Coinbase HTTP client: {e}"))?;
    let mut accounts = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let token = signer.build_rest_jwt("GET", &host, path)?;
        let mut query = vec![("limit", "250".to_owned())];
        if let Some(c) = &cursor {
            query.push(("cursor", c.clone()));
        }
        let response = client
            .get(format!("{base_url}{path}"))
            .bearer_auth(&token)
            .query(&query)
            .send()
            .map_err(|e| format!("Coinbase accounts request: {}", e.without_url()))?;
        let status = response.status();
        let text = response
            .text()
            .map_err(|e| format!("Coinbase accounts body: {e}"))?;
        if !status.is_success() {
            return Err(format!("Coinbase accounts refused ({status}): {text}"));
        }
        let page: ListAccountsPage = serde_json::from_str(&text)
            .map_err(|e| format!("Coinbase accounts decode failed: {e}"))?;
        accounts.extend(page.accounts);
        if !page.has_next {
            return Ok(accounts);
        }
        let Some(next) = page.cursor.filter(|c| !c.is_empty()) else {
            return Err(
                "Coinbase accounts returned has_next=true without a cursor".to_owned(),
            );
        };
        cursor = Some(next);
    }
    Err(format!(
        "Coinbase accounts exceeded {MAX_PAGES} pages ({} accounts fetched); refusing to truncate",
        accounts.len()
    ))
}

/// Blocking read of `(base_total, quote_total)` from
/// `GET /api/v3/brokerage/accounts` for `wallet_balances` and startup position.
pub fn fetch_spot_balances_blocking(
    rest_url: &str,
    base_currency: &str,
    quote_currency: &str,
    signer: &CoinbaseSigner,
) -> Result<(f64, f64), String> {
    let accounts = fetch_accounts_blocking(rest_url, signer)?;
    Ok((
        sum_currency_balance(&accounts, base_currency)?,
        sum_currency_balance(&accounts, quote_currency)?,
    ))
}

/// Blocking read of the Coinbase portfolio ID (`retail_portfolio_id`) from
/// `GET /api/v3/brokerage/accounts`, used to lock the portfolio across multiple
/// CDP API keys at live startup.
pub fn fetch_portfolio_id_blocking(
    rest_url: &str,
    signer: &CoinbaseSigner,
) -> Result<Option<String>, String> {
    let accounts = fetch_accounts_blocking(rest_url, signer)?;
    Ok(accounts
        .iter()
        .filter(|a| a.is_spot_trading())
        .map(|a| a.retail_portfolio_id.trim())
        .find(|id| !id.is_empty())
        .map(str::to_owned))
}
