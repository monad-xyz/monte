//! Configuration and startup resolution for the Polymarket CLOB market-data
//! recorder.

use crate::recorded_instruments::load_recorded;
use crate::recorder_common::{
    AvroCodecChoice, env_var_any, initial_lookback_env, market_data_root_env,
    parse_segment_duration_env, rest_client, run_seconds_env,
};
use anyhow::{Context, Result, anyhow};
use monte_venues::polymarket::{self, MarketId};
use std::path::PathBuf;
use tokio::time::Duration;

pub(crate) const POLYMARKET_DATA_DIR_NAME: &str = "polymarket";
pub(crate) const DEFAULT_WS_URL: &str = "wss://ws-subscriptions-clob.polymarket.com/ws/market";

#[derive(Clone, Debug)]
pub(crate) struct Config {
    pub(crate) data_dir: PathBuf,
    pub(crate) ws_url: String,
    pub(crate) run_seconds: Option<Duration>,
    pub(crate) segment_duration: Option<Duration>,
    pub(crate) initial_lookback: Duration,
    pub(crate) avro_codec: AvroCodecChoice,
    pub(crate) markets: Vec<MarketConfig>,
}

#[derive(Clone, Debug)]
pub(crate) struct MarketConfig {
    /// Polymarket native CLOB token ID (`asset_id`).
    pub(crate) token_id: String,
    /// Normalized instrument symbol after `POLYMARKET.`.
    pub(crate) instrument_symbol: String,
    /// Full instrument ID, e.g. `POLYMARKET.CS2-FURIA-TS7-2026-12-11_FURIA_A1B2C3D4`.
    pub(crate) instrument: String,
    /// Serialized `MarketDefinition` written into each segment's Avro header.
    pub(crate) definition_json: String,
    /// Minimum price increment resolved at startup, used to seed archived `tickSize`.
    pub(crate) tick_size: String,
}

impl Config {
    pub(crate) async fn from_env() -> Result<Self> {
        crate::avro_files::require_segment_spool()?;
        let data_dir = market_data_root_env().join(POLYMARKET_DATA_DIR_NAME);
        let ws_url =
            env_var_any(&["POLYMARKET_WS_URL"]).unwrap_or_else(|| DEFAULT_WS_URL.to_string());
        let rest_url = env_var_any(&["POLYMARKET_REST_URL"])
            .unwrap_or_else(|| polymarket::DEFAULT_REST_URL.to_string());
        let run_seconds = run_seconds_env()?;
        let segment_duration = parse_segment_duration_env()?;
        let initial_lookback = initial_lookback_env()?;
        let avro_codec = AvroCodecChoice::from_env()?;

        let recorded: Vec<MarketId> = load_recorded()?;
        let client = rest_client("Polymarket")?;
        let definitions = polymarket::fetch_definitions(&client, &rest_url, &recorded)
            .await
            .map_err(|err| anyhow!("{err}"))
            .with_context(|| format!("failed to resolve Polymarket markets from {rest_url}"))?;

        let markets = definitions
            .into_iter()
            .map(|def| {
                let definition_json = serde_json::to_string(&def)
                    .context("failed to serialize Polymarket definition")?;
                let instrument_symbol = def.instrument_symbol().to_string();
                Ok(MarketConfig {
                    token_id: def.token_id,
                    instrument_symbol,
                    instrument: def.instrument,
                    definition_json,
                    tick_size: def.tick_size,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(Self {
            data_dir,
            ws_url,
            run_seconds,
            segment_duration,
            initial_lookback,
            avro_codec,
            markets,
        })
    }
}
