use monte_core::SignalId;
use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct SignalConfig {
    #[serde(default)]
    pub id: Option<SignalId>,
    #[serde(default, rename = "type")]
    pub signal_type: Option<String>,
    #[serde(flatten)]
    pub params: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct GlobalPositionProjectorConfig {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default, rename = "type")]
    pub projector_type: Option<String>,
    #[serde(flatten)]
    pub params: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct SamplerConfig {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default, rename = "type")]
    pub sampler_type: Option<String>,
    #[serde(flatten)]
    pub params: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct LookaheadConfig {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default, rename = "type")]
    pub lookahead_type: Option<String>,
    #[serde(flatten)]
    pub params: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct FeedConfig {
    #[serde(flatten)]
    pub params: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PnlMonitorParams {
    #[serde(default)]
    pub drawdown_reduce: Option<f64>,
    #[serde(default)]
    pub drawdown_shutdown: Option<f64>,
    /// Written `pnl_valuation_resume_delay_seconds` before the glossary
    /// rename; read either way.
    #[serde(default, alias = "pnl_valuation_resume_delay_seconds")]
    pub pnl_mark_resume_delay_seconds: Option<f64>,
}
