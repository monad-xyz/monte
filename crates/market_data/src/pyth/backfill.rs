//! Pyth Pro history backfill (`pyth_backfill`): every tick of the recorded
//! feeds in `[WRITE_START_NS, WRITE_END_NS)`, from REST `price/range`, into
//! the segments a live recording would have written.
//!
//! `price/range` serves at most 60 s per request, both bounds inclusive in
//! microseconds, and pages with an opaque `next` cursor. The backfill walks
//! each feed's range in windows `[t, t + 60 s - 1 us]` that tile it without
//! overlap, follows every cursor, and writes the rows through the same tick
//! conversion as live rows (with no local receive time), so the files match a
//! recording's apart from `tsLocalRecvNs`. History repeats carried-forward
//! ticks, so a closed market still returns rows: a minute with none is a gap
//! in Pyth's history, logged and counted, never filled in.

use super::config::{BackfillConfig, MarketConfig};
use super::events::{HistoryRow, PythTick};
use super::writer_spec;
use crate::rotating_writer::RotatingAvroWriter;
use anyhow::{Context, Result, bail};
use apache_avro::Schema as AvroSchema;
use monte_venues::pyth::MarketDefinition;
use reqwest::StatusCode;
use serde::Deserialize;
use std::time::Duration;

/// The widest window `price/range` serves, in microseconds, both ends
/// inclusive.
pub(super) const WINDOW_US: i64 = 60_000_000;
/// Rows per page, the most `price/range` returns.
const PAGE_LIMIT: u32 = 1000;
const MAX_ATTEMPTS: u32 = 8;
const FIRST_BACKOFF: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// The longest `Retry-After` the backfill waits out; a longer one fails the
/// run, naming the wait, rather than sleeping unseen.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(600);

/// How long to wait before retrying: all of the server's `Retry-After` when
/// it gives one, else the backoff.
pub(super) fn retry_wait(retry_after: Option<Duration>, backoff: Duration) -> Result<Duration> {
    match retry_after {
        Some(wait) if wait > MAX_RETRY_AFTER => bail!(
            "Pyth Pro asked to wait {}s before retrying, longer than the {}s the backfill waits",
            wait.as_secs(),
            MAX_RETRY_AFTER.as_secs()
        ),
        Some(wait) => Ok(wait),
        None => Ok(backoff),
    }
}

/// A `Retry-After` value: a number of seconds, or an HTTP date to wait until
/// (a date already past means retry now). `None` when it is neither.
pub(super) fn parse_retry_after(
    value: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let until = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    Some(
        (until.with_timezone(&chrono::Utc) - now)
            .to_std()
            .unwrap_or_default(),
    )
}

#[derive(Deserialize)]
struct RangePage {
    data: Vec<HistoryRow>,
    #[serde(default)]
    next: Option<String>,
}

/// The inclusive microsecond windows that tile the ticks at or after
/// `start_ns` and before `end_ns`.
pub(super) fn windows(start_ns: i64, end_ns: i64) -> Vec<(i64, i64)> {
    let first_us = start_ns.div_euclid(1000) + i64::from(start_ns.rem_euclid(1000) != 0);
    let last_us = (end_ns - 1).div_euclid(1000);
    let mut windows = Vec::new();
    let mut from = first_us;
    while from <= last_us {
        let to = (from + WINDOW_US - 1).min(last_us);
        windows.push((from, to));
        from = to + 1;
    }
    windows
}

pub(super) struct BackfillApp {
    config: BackfillConfig,
    schema: &'static AvroSchema,
    http: reqwest::Client,
}

impl BackfillApp {
    pub(super) fn new(config: BackfillConfig, schema: &'static AvroSchema) -> Result<Self> {
        Ok(Self {
            config,
            schema,
            http: crate::recorder_common::rest_client("Pyth Pro history client")?,
        })
    }

    pub(super) async fn run(&self) -> Result<()> {
        for market in &self.config.base.markets {
            self.refuse_another_channel(&market.definition)?;
        }
        for market in &self.config.base.markets {
            self.backfill_market(market).await?;
        }
        Ok(())
    }

    /// A market is recorded on one channel: a backfill on another would mix
    /// two tick rates in one market directory. Checks the root this run
    /// writes to and, for a staged run, the archive it will be promoted into,
    /// where no other feed may hold the market's name either.
    fn refuse_another_channel(&self, definition: &MarketDefinition) -> Result<()> {
        let roots = std::iter::once(&self.config.base.data_dir).chain(&self.config.archive_dir);
        for root in roots {
            super::refuse_to_mix_archives(root, definition, "backfill")?;
        }
        Ok(())
    }

    async fn backfill_market(&self, market: &MarketConfig) -> Result<()> {
        let id = market.id();
        let mut writer = RotatingAvroWriter::new(writer_spec(
            self.schema,
            self.config.base.avro_codec.codec(),
            self.config.base.data_dir.clone(),
            market,
            self.config.write_start_ns,
            self.config.base.segment_duration,
        ));
        let mut sequence_number = 0i64;
        let mut rows_written = 0u64;
        let mut empty_windows = 0u64;
        let mut last_ts_update_ns = i64::MIN;
        for (from_us, to_us) in windows(self.config.write_start_ns, self.config.write_end_ns) {
            let mut ticks = Vec::new();
            for row in self.fetch_window(id, from_us, to_us).await? {
                if row.price_feed_id != id {
                    bail!(
                        "Pyth Pro history for feed {id} returned feed {}",
                        row.price_feed_id
                    );
                }
                ticks.push(PythTick::from_history(&row)?);
            }
            if ticks.is_empty() {
                empty_windows += 1;
                eprintln!("Pyth Pro feed {id}: no history between {from_us} and {to_us} us: a gap");
                continue;
            }
            ticks.sort_by_key(|tick| (tick.ts_update_ns, tick.price_feed_id));
            for tick in ticks {
                if tick.ts_update_ns < self.config.write_start_ns
                    || tick.ts_update_ns >= self.config.write_end_ns
                {
                    continue;
                }
                // Pages never overlap, but a repeated tick would be one row
                // the live recorder would not have written.
                if tick.ts_update_ns <= last_ts_update_ns {
                    continue;
                }
                last_ts_update_ns = tick.ts_update_ns;
                writer.append(
                    tick.ts_update_ns,
                    tick.to_avro(
                        sequence_number,
                        &market.definition.symbol,
                        &market.definition.channel,
                    ),
                )?;
                sequence_number += 1;
                rows_written += 1;
            }
        }
        // The run stops at its configured end, which need not be a window
        // boundary, so the last file must not claim the rest of its window.
        writer.close_at(self.config.write_end_ns)?;
        eprintln!(
            "Pyth Pro feed {id} ({}): {rows_written} ticks, {empty_windows} empty minutes",
            market.definition.instrument
        );
        Ok(())
    }

    /// Every row of `id` from `from_us` to `to_us` (inclusive), following
    /// the cursor until the last page.
    async fn fetch_window(&self, id: u32, from_us: i64, to_us: i64) -> Result<Vec<HistoryRow>> {
        let url = format!(
            "{}/{}/price/range",
            self.config.base.rest_url, self.config.base.channel
        );
        let mut rows = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let mut query: Vec<(&str, String)> = vec![
                ("ids", id.to_string()),
                ("start_timestamp", from_us.to_string()),
                ("end_timestamp", to_us.to_string()),
                ("limit", PAGE_LIMIT.to_string()),
                ("split_adjusted", "false".to_owned()),
            ];
            if let Some(cursor) = &after {
                query.push(("after", cursor.clone()));
            }
            let page: RangePage = self.get_with_retries(&url, &query, id).await?;
            rows.extend(page.data);
            match page.next {
                Some(next) if !next.is_empty() => {
                    if after.as_deref() == Some(next.as_str()) {
                        bail!("Pyth Pro history for feed {id} repeated cursor {next:?}");
                    }
                    after = Some(next);
                }
                _ => return Ok(rows),
            }
        }
    }

    async fn get_with_retries<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        query: &[(&str, String)],
        id: u32,
    ) -> Result<T> {
        let mut backoff = FIRST_BACKOFF;
        for attempt in 1..=MAX_ATTEMPTS {
            let response = self
                .http
                .get(url)
                .query(query)
                .header(
                    reqwest::header::AUTHORIZATION,
                    self.config.base.api_key.bearer(),
                )
                .header(reqwest::header::USER_AGENT, "monte-market-data")
                .send()
                .await;
            let response = match response {
                Ok(response) => response,
                Err(error) if attempt < MAX_ATTEMPTS => {
                    eprintln!(
                        "Pyth Pro history request for feed {id} failed ({}); retrying",
                        error.without_url()
                    );
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                    continue;
                }
                Err(error) => {
                    bail!(
                        "Pyth Pro history request for feed {id} failed: {}",
                        error.without_url()
                    )
                }
            };
            let status = response.status();
            if status.is_success() {
                let body = match response.text().await {
                    Ok(body) => body,
                    Err(error) if attempt < MAX_ATTEMPTS => {
                        eprintln!(
                            "Pyth Pro history for feed {id} failed to read ({}); retrying",
                            error.without_url()
                        );
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(MAX_BACKOFF);
                        continue;
                    }
                    Err(error) => {
                        bail!(
                            "Pyth Pro history for feed {id} failed to read: {}",
                            error.without_url()
                        )
                    }
                };
                return serde_json::from_str(&body)
                    .with_context(|| format!("bad Pyth Pro history page for feed {id}"));
            }
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| parse_retry_after(value, chrono::Utc::now()));
            let body = response.text().await.unwrap_or_default();
            let retryable = status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error();
            if retryable && attempt < MAX_ATTEMPTS {
                let wait = retry_wait(retry_after, backoff)
                    .with_context(|| format!("Pyth Pro history for feed {id}: {status}"))?;
                eprintln!(
                    "Pyth Pro history for feed {id}: {status}; retrying in {}ms",
                    wait.as_millis()
                );
                tokio::time::sleep(wait).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
                continue;
            }
            let reason = match status {
                StatusCode::UNAUTHORIZED => " (PYTH_PRO_API_KEY was refused)",
                StatusCode::FORBIDDEN => " (the key is not entitled to this feed or channel)",
                StatusCode::NOT_FOUND => " (Pyth Pro has no such feed)",
                _ => "",
            };
            bail!("Pyth Pro history for feed {id} failed: {status}{reason}: {body}");
        }
        unreachable!("the last attempt returns")
    }
}
