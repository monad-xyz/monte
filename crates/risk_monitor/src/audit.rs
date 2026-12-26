//! The risk monitor's audit log: one JSON object per line in
//! `<output_dir>/<monitor session ID>-risk_events.jsonl`, also printed to
//! stdout for journald.

use crate::state_file::open_with;
use anyhow::{Context, Result};
use serde::Serialize;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

/// One audit record. Unset fields are left out of the line.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct AuditRecord {
    pub timestamp_ns: u64,
    pub event: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strategy_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sequence: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pnl: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cum_pnl: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drawdown: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl AuditRecord {
    pub fn new(event: &'static str) -> Self {
        Self {
            event,
            ..Self::default()
        }
    }

    pub fn strategy(event: &'static str, strategy_id: &str) -> Self {
        Self {
            strategy_id: Some(strategy_id.to_owned()),
            ..Self::new(event)
        }
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

pub struct AuditLog {
    path: PathBuf,
    file: File,
}

impl AuditLog {
    /// Create `<output_dir>/<session_id>-risk_events.jsonl`, and the
    /// directory if needed.
    pub fn open(output_dir: &Path, session_id: &str) -> Result<Self> {
        fs::create_dir_all(output_dir)
            .with_context(|| format!("failed to create {}", output_dir.display()))?;
        let path = output_dir.join(format!("{session_id}-risk_events.jsonl"));
        let file = open_with(&path, fs::OpenOptions::new().append(true).create(true))?;
        Ok(Self { path, file })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Write one line, stamping it with the current time. A failed write is
    /// reported on stderr and does not stop the monitor.
    pub fn write(&mut self, mut record: AuditRecord) {
        record.timestamp_ns = now_unix_ns();
        let line = match serde_json::to_string(&record) {
            Ok(line) => line,
            Err(error) => {
                eprintln!("risk_monitor: failed to encode audit record: {error}");
                return;
            }
        };
        println!("{line}");
        if let Err(error) = writeln!(self.file, "{line}").and_then(|()| self.file.flush()) {
            eprintln!(
                "risk_monitor: failed to write audit log {}: {error}",
                self.path.display()
            );
        }
    }
}

/// The monitor's session ID: `risk_monitor-<UTC start>-<pid>`, as a strategy
/// process names its own sessions.
pub fn new_monitor_session_id() -> String {
    monitor_session_id_at(chrono::Utc::now(), std::process::id())
}

fn monitor_session_id_at(started_at: chrono::DateTime<chrono::Utc>, pid: u32) -> String {
    format!("risk_monitor-{}-{pid}", started_at.format("%Y%m%dT%H%M%SZ"))
}

pub fn now_unix_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

/// Every line in an audit log, for tests.
pub fn read_records(path: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_reads_as_start_time_and_process() {
        let started_at = chrono::DateTime::from_timestamp(1_795_361_412, 999_000_000).unwrap();
        assert_eq!(
            monitor_session_id_at(started_at, 4242),
            "risk_monitor-20261122T153012Z-4242"
        );
    }

    #[test]
    fn records_are_one_line_each_without_unset_fields() {
        let dir =
            std::env::temp_dir().join(format!("monte-risk-monitor-audit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut audit = AuditLog::open(&dir.join("out"), "risk_monitor-x-1").unwrap();
        audit.write(AuditRecord::new("monitor_started").detail("observe_only=false"));
        audit.write(AuditRecord {
            drawdown: Some(12.5),
            threshold: Some(10.0),
            ..AuditRecord::strategy("latch_set", "Strategy:a")
        });
        assert!(audit.path().ends_with("risk_monitor-x-1-risk_events.jsonl"));
        let text = fs::read_to_string(audit.path()).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(!text.contains("null"), "{text}");
        let records = read_records(audit.path());
        assert_eq!(records[0]["event"], "monitor_started");
        assert!(records[0]["timestamp_ns"].as_u64().unwrap() > 0);
        assert!(records[0].get("strategy_id").is_none());
        assert_eq!(records[1]["strategy_id"], "Strategy:a");
        assert_eq!(records[1]["drawdown"], 12.5);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(audit.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode & 0o007, 0, "{mode:o}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
