//! The risk monitor's JSON config: the drawdown each strategy may lose from
//! its high-water mark before the monitor sets it to `Stopped` mode, and when
//! its telemetry counts as stale or offline.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

const DEFAULT_STALE_WARN_SECONDS: f64 = 3.0;
const DEFAULT_STALE_OFFLINE_SECONDS: f64 = 10.0;

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskMonitorConfig {
    /// The drawdown, in the strategy's quote currency, at which a strategy
    /// not listed in `strategies` is set to `Stopped` mode. Same meaning as
    /// the strategy's own `drawdown_shutdown`.
    pub drawdown_shutdown: f64,
    /// Whether strategies not listed in `strategies` are monitored at all.
    #[serde(default = "default_true")]
    pub monitor_unlisted: bool,
    #[serde(default = "default_stale_warn_seconds")]
    pub stale_warn_seconds: f64,
    #[serde(default = "default_stale_offline_seconds")]
    pub stale_offline_seconds: f64,
    /// Per-strategy overrides, keyed by exact strategy ID.
    #[serde(default)]
    pub strategies: BTreeMap<String, StrategyRiskConfig>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrategyRiskConfig {
    pub drawdown_shutdown: f64,
}

fn default_true() -> bool {
    true
}

fn default_stale_warn_seconds() -> f64 {
    DEFAULT_STALE_WARN_SECONDS
}

fn default_stale_offline_seconds() -> f64 {
    DEFAULT_STALE_OFFLINE_SECONDS
}

impl RiskMonitorConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read config {}", path.display()))?;
        Self::from_json(&text).with_context(|| format!("invalid config {}", path.display()))
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let config: Self = serde_json::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<()> {
        require_positive("drawdown_shutdown", self.drawdown_shutdown)?;
        require_positive("stale_warn_seconds", self.stale_warn_seconds)?;
        require_positive("stale_offline_seconds", self.stale_offline_seconds)?;
        if self.stale_offline_seconds <= self.stale_warn_seconds {
            bail!(
                "stale_offline_seconds ({}) must be greater than stale_warn_seconds ({})",
                self.stale_offline_seconds,
                self.stale_warn_seconds
            );
        }
        for (strategy_id, strategy) in &self.strategies {
            require_positive(
                &format!("strategies.{strategy_id}.drawdown_shutdown"),
                strategy.drawdown_shutdown,
            )?;
        }
        Ok(())
    }

    /// The drawdown that sets `strategy_id` to `Stopped` mode, or `None` when
    /// the monitor leaves it alone.
    pub fn threshold_for(&self, strategy_id: &str) -> Option<f64> {
        match self.strategies.get(strategy_id) {
            Some(strategy) => Some(strategy.drawdown_shutdown),
            None => self.monitor_unlisted.then_some(self.drawdown_shutdown),
        }
    }

    /// One line for the startup audit record.
    pub fn summary(&self) -> String {
        let overrides = self
            .strategies
            .iter()
            .map(|(id, strategy)| format!("{id}={}", strategy.drawdown_shutdown))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "drawdown_shutdown={} monitor_unlisted={} stale_warn_seconds={} \
             stale_offline_seconds={} strategies=[{overrides}]",
            self.drawdown_shutdown,
            self.monitor_unlisted,
            self.stale_warn_seconds,
            self.stale_offline_seconds,
        )
    }
}

fn require_positive(name: &str, value: f64) -> Result<()> {
    if !value.is_finite() || value <= 0.0 {
        bail!("{name} must be finite and greater than 0, got {value}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_fields_take_their_defaults() {
        let config = RiskMonitorConfig::from_json(r#"{"drawdown_shutdown": 500.0}"#).unwrap();
        assert_eq!(config.drawdown_shutdown, 500.0);
        assert!(config.monitor_unlisted);
        assert_eq!(config.stale_warn_seconds, 3.0);
        assert_eq!(config.stale_offline_seconds, 10.0);
        assert!(config.strategies.is_empty());
        assert_eq!(config.threshold_for("Strategy:any"), Some(500.0));
    }

    #[test]
    fn a_listed_strategy_uses_its_override() {
        let config = RiskMonitorConfig::from_json(
            r#"{
                "drawdown_shutdown": 500.0,
                "monitor_unlisted": true,
                "stale_warn_seconds": 2.0,
                "stale_offline_seconds": 4.0,
                "strategies": {"Strategy:example": {"drawdown_shutdown": 250.0}}
            }"#,
        )
        .unwrap();
        assert_eq!(config.threshold_for("Strategy:example"), Some(250.0));
        assert_eq!(config.threshold_for("Strategy:other"), Some(500.0));
        assert_eq!(config.stale_warn_seconds, 2.0);
        assert_eq!(config.stale_offline_seconds, 4.0);
    }

    #[test]
    fn unlisted_strategies_are_skipped_when_monitor_unlisted_is_false() {
        let config = RiskMonitorConfig::from_json(
            r#"{"drawdown_shutdown": 500.0, "monitor_unlisted": false,
                "strategies": {"Strategy:example": {"drawdown_shutdown": 250.0}}}"#,
        )
        .unwrap();
        assert_eq!(config.threshold_for("Strategy:example"), Some(250.0));
        assert_eq!(config.threshold_for("Strategy:other"), None);
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(
            RiskMonitorConfig::from_json(r#"{"drawdown_shutdown": 500.0, "drawdown_reduce": 1.0}"#)
                .is_err()
        );
        assert!(
            RiskMonitorConfig::from_json(
                r#"{"drawdown_shutdown": 500.0,
                    "strategies": {"Strategy:x": {"drawdown_shutdown": 1.0, "extra": 2}}}"#
            )
            .is_err()
        );
        assert!(RiskMonitorConfig::from_json(r#"{}"#).is_err());
    }

    #[test]
    fn non_positive_or_non_finite_thresholds_are_rejected() {
        for bad in ["0.0", "-1.0", "\"NaN\"", "1e400"] {
            let json = format!(r#"{{"drawdown_shutdown": {bad}}}"#);
            assert!(RiskMonitorConfig::from_json(&json).is_err(), "{json}");
            let json = format!(
                r#"{{"drawdown_shutdown": 1.0,
                    "strategies": {{"Strategy:x": {{"drawdown_shutdown": {bad}}}}}}}"#
            );
            assert!(RiskMonitorConfig::from_json(&json).is_err(), "{json}");
        }
        assert!(
            RiskMonitorConfig::from_json(r#"{"drawdown_shutdown": 1.0, "stale_warn_seconds": 0}"#)
                .is_err()
        );
    }

    #[test]
    fn stale_offline_must_exceed_stale_warn() {
        for offline in ["3.0", "2.0"] {
            let json = format!(
                r#"{{"drawdown_shutdown": 1.0, "stale_warn_seconds": 3.0,
                    "stale_offline_seconds": {offline}}}"#
            );
            assert!(RiskMonitorConfig::from_json(&json).is_err(), "{json}");
        }
    }

    #[test]
    fn validate_reports_the_bad_field() {
        let error = RiskMonitorConfig::from_json(r#"{"drawdown_shutdown": -5}"#).unwrap_err();
        assert!(
            format!("{error:#}").contains("drawdown_shutdown"),
            "{error:#}"
        );
    }
}
