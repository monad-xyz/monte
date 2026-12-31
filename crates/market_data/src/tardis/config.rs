//! Environment configuration for `tardis_backfill`.

use crate::recorded_instruments::load_recorded;
use crate::recorder_common::{
    AvroCodecChoice, env_var_any, market_data_root_env, parse_segment_duration_env, rest_client,
};
use anyhow::{Context, Result, anyhow, ensure};
#[cfg(test)]
use monte_venues::tardis::MarketDefinition;
use monte_venues::tardis::{
    self, DEFAULT_API_URL, DEFAULT_DATASETS_URL, DEFAULT_POLYMARKET_GAMMA_URL, RecordedInstrument,
    ResolverUrls, TardisExchange,
};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone)]
pub(crate) struct ApiKey(Option<String>);

impl ApiKey {
    pub(crate) fn from_env() -> Self {
        let value = env_var_any(&["TARDIS_API_KEY"]).and_then(|s| {
            let trimmed = s.trim().to_owned();
            (!trimmed.is_empty()).then_some(trimmed)
        });
        Self(value)
    }

    pub(crate) fn as_deref(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Some(_) => f.write_str("ApiKey(<redacted>)"),
            None => f.write_str("ApiKey(None)"),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct MarketConfig {
    pub(crate) exchange: TardisExchange,
    pub(crate) tardis_symbol: String,
    pub(crate) instrument: String,
    pub(crate) has_trades: bool,
    pub(crate) has_book_ticker: bool,
    pub(crate) definition_json: String,
}

#[derive(Clone, Debug)]
pub(crate) struct BackfillConfig {
    /// Archive tree root for Tardis segments: `{MARKET_DATA_ROOT}/tardis`.
    pub(crate) data_dir: PathBuf,
    pub(crate) datasets_url: String,
    pub(crate) api_key: ApiKey,
    pub(crate) write_start_ns: i64,
    pub(crate) write_end_ns: i64,
    pub(crate) segment_duration: Option<Duration>,
    pub(crate) avro_codec: AvroCodecChoice,
    pub(crate) markets: Vec<MarketConfig>,
}

impl BackfillConfig {
    pub(crate) async fn from_env() -> Result<Self> {
        crate::avro_files::require_segment_spool()?;
        let write_start_ns = parse_required_i64_env("WRITE_START_NS")?;
        let write_end_ns = parse_required_i64_env("WRITE_END_NS")?;
        ensure!(
            write_start_ns >= 0 && write_end_ns > write_start_ns,
            "invalid backfill window: WRITE_START_NS ({write_start_ns}) must be >= 0 and < WRITE_END_NS ({write_end_ns})"
        );

        let recorded: Vec<RecordedInstrument> = load_recorded()?;
        ensure!(
            !recorded.is_empty(),
            "MARKET_DATA_RECORDED_INSTRUMENTS lists no Tardis instruments"
        );

        let datasets_url = env_var_any(&["TARDIS_DATASETS_URL"])
            .unwrap_or_else(|| DEFAULT_DATASETS_URL.to_owned())
            .trim_end_matches('/')
            .to_owned();
        let urls = ResolverUrls {
            tardis_api_url: env_var_any(&["TARDIS_API_URL"])
                .unwrap_or_else(|| DEFAULT_API_URL.to_owned())
                .trim_end_matches('/')
                .to_owned(),
            hyperliquid_info_url: env_var_any(&["HYPERLIQUID_INFO_URL"])
                .unwrap_or_else(|| monte_venues::hyperliquid::DEFAULT_INFO_URL.to_owned()),
            lighter_rest_url: env_var_any(&["LIGHTER_REST_URL"])
                .unwrap_or_else(|| monte_venues::lighter::DEFAULT_REST_URL.to_owned()),
            polymarket_gamma_url: env_var_any(&["POLYMARKET_GAMMA_URL"])
                .unwrap_or_else(|| DEFAULT_POLYMARKET_GAMMA_URL.to_owned()),
        };

        let http = rest_client("the Tardis metadata client")?;
        let resolved = tardis::fetch_definitions(&http, &urls, &recorded)
            .await
            .map_err(|err| anyhow!(err))
            .context("failed to resolve Tardis instruments")?;

        let markets = resolved
            .into_iter()
            .map(|(def, ds)| {
                let definition_json = serde_json::to_string(&def)
                    .context("failed to encode Tardis market_definition")?;
                Ok(MarketConfig {
                    exchange: def.tardis_exchange,
                    tardis_symbol: def.tardis_symbol,
                    instrument: def.instrument,
                    has_trades: ds.has_data_type("trades"),
                    has_book_ticker: ds.has_data_type("book_ticker"),
                    definition_json,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(Self {
            data_dir: market_data_root_env().join("tardis"),
            datasets_url,
            api_key: ApiKey::from_env(),
            write_start_ns,
            write_end_ns,
            segment_duration: parse_segment_duration_env()?,
            avro_codec: AvroCodecChoice::from_env()?,
            markets,
        })
    }

    #[cfg(test)]
    pub(crate) fn for_definition(
        data_dir: PathBuf,
        datasets_url: String,
        write_start_ns: i64,
        write_end_ns: i64,
        segment_duration: Option<Duration>,
        def: MarketDefinition,
        has_trades: bool,
        has_book_ticker: bool,
    ) -> Result<Self> {
        let definition_json = serde_json::to_string(&def)?;
        Ok(Self {
            data_dir,
            datasets_url,
            api_key: ApiKey(None),
            write_start_ns,
            write_end_ns,
            segment_duration,
            avro_codec: AvroCodecChoice::Deflate,
            markets: vec![MarketConfig {
                exchange: def.tardis_exchange,
                tardis_symbol: def.tardis_symbol,
                instrument: def.instrument,
                has_trades,
                has_book_ticker,
                definition_json,
            }],
        })
    }
}

fn parse_required_i64_env(name: &str) -> Result<i64> {
    let raw = env_var_any(&[name]).ok_or_else(|| anyhow!("{name} is required"))?;
    raw.trim()
        .parse::<i64>()
        .with_context(|| format!("invalid {name} value {raw:?}"))
}
