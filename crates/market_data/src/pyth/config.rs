//! The Pyth recorder's and backfill's settings: the feeds the recorded
//! instruments file lists, their market definitions from Pyth's catalogue,
//! the channel, endpoints, and key.

use crate::recorded_instruments::load_recorded;
use crate::recorder_common::{
    AvroCodecChoice, env_var_any, market_data_root_env, parse_segment_duration_env, rest_client,
    run_seconds_env,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use monte_venues::pyth::{self as definitions, CatalogueFeed, Channel, MarketDefinition};
use serde::Deserialize;
use std::{env, path::PathBuf};
use tokio::time::Duration;

pub(super) const DEFAULT_REST_URL: &str = "https://pyth.dourolabs.app/v1";
/// Pyth asks clients to hold all three: each goes down briefly during a
/// deployment.
pub(super) const DEFAULT_WS_URLS: &[&str] = &[
    "wss://pyth-lazer-0.dourolabs.app/v1/stream",
    "wss://pyth-lazer-1.dourolabs.app/v1/stream",
    "wss://pyth-lazer-2.dourolabs.app/v1/stream",
];
pub(super) const API_KEY_ENV: &str = "PYTH_PRO_API_KEY";

/// The Pyth Pro API key. Never printed: its `Debug` is redacted, and it only
/// leaves the process as an `Authorization` header.
#[derive(Clone)]
pub(super) struct ApiKey(String);

impl ApiKey {
    pub(super) fn from_env() -> Result<Self> {
        let key = env::var(API_KEY_ENV)
            .ok()
            .map(|key| key.trim().to_owned())
            .filter(|key| !key.is_empty())
            .ok_or_else(|| anyhow!("{API_KEY_ENV} is required"))?;
        Ok(Self(key))
    }

    pub(super) fn bearer(&self) -> String {
        format!("Bearer {}", self.0)
    }

    #[cfg(test)]
    pub(super) fn for_test(key: &str) -> Self {
        Self(key.to_owned())
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(<redacted>)")
    }
}

#[derive(Clone, Debug)]
pub(super) struct Config {
    /// The venue's archive tree, `{MARKET_DATA_ROOT}/pyth`.
    pub(super) data_dir: PathBuf,
    pub(super) channel: Channel,
    pub(super) ws_urls: Vec<String>,
    pub(super) rest_url: String,
    pub(super) api_key: ApiKey,
    pub(super) run_seconds: Option<Duration>,
    pub(super) segment_duration: Option<Duration>,
    pub(super) avro_codec: AvroCodecChoice,
    pub(super) markets: Vec<MarketConfig>,
}

impl Config {
    /// The recorder's settings, with the definition of every feed its
    /// recorded instruments file lists, from the catalogue (no key needed).
    pub(super) async fn from_env() -> Result<Self> {
        Self::load(definitions::resolve).await
    }

    /// The settings, with each feed's definition from `resolve`: the
    /// recorder takes only feeds live today, a backfill also those that were.
    async fn load(resolve: Resolve) -> Result<Self> {
        crate::avro_files::require_segment_spool()?;
        let ids = recorded_feed_ids()?;
        let channel = channel_env()?;
        let rest_url = env_var_any(&["PYTH_PRO_REST_URL"])
            .unwrap_or_else(|| DEFAULT_REST_URL.to_owned())
            .trim_end_matches('/')
            .to_owned();
        let ws_urls = match env_var_any(&["PYTH_PRO_WS_URLS"]) {
            Some(value) => {
                let urls: Vec<String> = value
                    .split(',')
                    .map(|url| url.trim().to_owned())
                    .filter(|url| !url.is_empty())
                    .collect();
                ensure!(!urls.is_empty(), "PYTH_PRO_WS_URLS lists no URL");
                urls
            }
            None => DEFAULT_WS_URLS
                .iter()
                .map(|url| (*url).to_owned())
                .collect(),
        };
        for url in &ws_urls {
            ensure!(
                !url.to_ascii_lowercase().contains("token="),
                "PYTH_PRO_WS_URLS must not carry the key: it is sent as a header"
            );
        }
        let api_key = ApiKey::from_env()?;
        let http = rest_client("the Pyth Pro catalogue client")?;
        let catalogue = fetch_catalogue(&http, &rest_url).await?;
        let markets = resolve(&ids, &catalogue, channel)
            .map_err(|error| anyhow!(error))
            .context("failed to resolve the recorded Pyth Pro feeds")?
            .into_iter()
            .map(MarketConfig::new)
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            data_dir: market_data_root_env().join(definitions::ARCHIVE_DIR),
            channel,
            ws_urls,
            rest_url,
            api_key,
            run_seconds: run_seconds_env()?,
            segment_duration: parse_segment_duration_env()?,
            avro_codec: AvroCodecChoice::from_env()?,
            markets,
        })
    }
}

fn channel_env() -> Result<Channel> {
    match env_var_any(&["PYTH_PRO_CHANNEL"]) {
        Some(value) => Channel::parse(&value).ok_or_else(|| {
            anyhow!(
                "unknown PYTH_PRO_CHANNEL {value:?}: expected real_time, fixed_rate@50ms, \
                 fixed_rate@200ms, or fixed_rate@1000ms"
            )
        }),
        None => Ok(Channel::DEFAULT),
    }
}

/// `GET {rest_url}/symbols`: every feed Pyth Pro lists. Needs no key.
pub(super) async fn fetch_catalogue(
    http: &reqwest::Client,
    rest_url: &str,
) -> Result<Vec<CatalogueFeed>> {
    let url = format!("{rest_url}/symbols");
    let response = http
        .get(&url)
        .header(reqwest::header::USER_AGENT, "monte-market-data")
        .send()
        .await
        .with_context(|| format!("Pyth Pro catalogue request {url} failed"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .with_context(|| format!("Pyth Pro catalogue request {url} failed"))?;
    if !status.is_success() {
        bail!("Pyth Pro catalogue request {url} failed: {status}: {body}");
    }
    serde_json::from_str(&body).with_context(|| format!("bad Pyth Pro catalogue from {url}"))
}

/// One entry of the recorded instruments file: a feed's `pyth_lazer_id`,
/// `346`. The instrument ID comes from the naming rule in
/// `monte_venues::pyth`, never from the host.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedFeed {
    pyth_lazer_id: u32,
}

fn recorded_feed_ids() -> Result<Vec<u32>> {
    let mut ids = Vec::new();
    for RecordedFeed { pyth_lazer_id } in load_recorded::<RecordedFeed>()? {
        ensure!(
            !ids.contains(&pyth_lazer_id),
            "Pyth Pro feed {pyth_lazer_id} is listed twice"
        );
        ids.push(pyth_lazer_id);
    }
    Ok(ids)
}

#[derive(Clone, Debug)]
pub(super) struct MarketConfig {
    pub(super) definition: MarketDefinition,
    /// The market's definition, as each segment's `market_definition` header
    /// holds it.
    pub(super) definition_json: String,
}

impl MarketConfig {
    pub(super) fn new(definition: MarketDefinition) -> Result<Self> {
        Ok(Self {
            definition_json: serde_json::to_string(&definition)
                .context("failed to encode a Pyth Pro market definition")?,
            definition,
        })
    }

    pub(super) fn id(&self) -> u32 {
        self.definition.pyth_lazer_id
    }
}

type Resolve = fn(
    &[u32],
    &[definitions::CatalogueFeed],
    Channel,
) -> std::result::Result<Vec<definitions::MarketDefinition>, String>;

#[derive(Clone, Debug)]
pub(super) struct BackfillConfig {
    pub(super) base: Config,
    /// `{PYTH_PRO_ARCHIVE_ROOT}/pyth`: the archive a staged run will be
    /// promoted into, whose recorded channel the backfill must match.
    /// `backfill.py` sets it; a run that writes straight into its archive
    /// needs none.
    pub(super) archive_dir: Option<PathBuf>,
    pub(super) write_start_ns: i64,
    pub(super) write_end_ns: i64,
}

impl BackfillConfig {
    pub(super) async fn from_env() -> Result<Self> {
        let base = Config::load(definitions::resolve_for_history).await?;
        let write_start_ns = parse_i64_env("WRITE_START_NS")?;
        let write_end_ns = parse_i64_env("WRITE_END_NS")?;
        ensure!(write_start_ns >= 0, "WRITE_START_NS must be non-negative");
        ensure!(
            write_start_ns < write_end_ns,
            "WRITE_START_NS must be less than WRITE_END_NS"
        );
        let archive_dir = env::var_os("PYTH_PRO_ARCHIVE_ROOT")
            .filter(|root| !root.is_empty())
            .map(|root| PathBuf::from(root).join(definitions::ARCHIVE_DIR));
        Ok(Self {
            base,
            archive_dir,
            write_start_ns,
            write_end_ns,
        })
    }
}

fn parse_i64_env(name: &str) -> Result<i64> {
    env::var(name)
        .with_context(|| format!("{name} is required"))?
        .parse()
        .with_context(|| format!("invalid {name}"))
}
