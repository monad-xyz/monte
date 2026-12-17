//! The risk monitor's ledgers on disk, so a restart keeps each strategy's
//! high-water mark, carried PnL, and latch. A state file that is there but
//! cannot be read fails startup: silently starting from an empty state would
//! re-arm a latched strategy.

use crate::evaluator::Ledger;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateFile {
    pub schema_version: u32,
    #[serde(default)]
    pub strategies: BTreeMap<String, PersistedLedger>,
}

impl Default for StateFile {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            strategies: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistedLedger {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub carried_pnl: f64,
    #[serde(default)]
    pub high_water_mark: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_pnl: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sequence: Option<u64>,
    #[serde(default)]
    pub latched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latch_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tripped_at_ns: Option<u64>,
}

impl From<&Ledger> for PersistedLedger {
    fn from(ledger: &Ledger) -> Self {
        Self {
            session_id: ledger.session_id.clone(),
            carried_pnl: ledger.carried_pnl,
            high_water_mark: ledger.high_water_mark,
            last_pnl: ledger.last_pnl,
            last_sequence: ledger.last_sequence,
            latched: ledger.latched,
            latch_reason: ledger.latch_reason.clone(),
            tripped_at_ns: ledger.tripped_at_ns,
        }
    }
}

impl From<PersistedLedger> for Ledger {
    fn from(persisted: PersistedLedger) -> Self {
        Ledger::restored(
            persisted.session_id,
            persisted.carried_pnl,
            persisted.high_water_mark,
            persisted.last_pnl,
            persisted.last_sequence,
            persisted.latched,
            persisted.latch_reason,
            persisted.tripped_at_ns,
        )
    }
}

impl StateFile {
    fn validate(&self) -> Result<()> {
        if self.schema_version != SCHEMA_VERSION {
            bail!(
                "unsupported schema_version {} (expected {SCHEMA_VERSION})",
                self.schema_version
            );
        }
        for (strategy_id, ledger) in &self.strategies {
            let numbers = [
                ("carried_pnl", Some(ledger.carried_pnl)),
                ("high_water_mark", Some(ledger.high_water_mark)),
                ("last_pnl", ledger.last_pnl),
            ];
            for (name, value) in numbers {
                if value.is_some_and(|value| !value.is_finite()) {
                    bail!("{strategy_id}: {name} is not finite");
                }
            }
        }
        Ok(())
    }
}

/// The state at `path`, or an empty state when there is no file yet.
pub fn load(path: &Path) -> Result<StateFile> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(StateFile::default());
        }
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read state {}", path.display()));
        }
    };
    let state: StateFile = serde_json::from_str(&text)
        .with_context(|| format!("invalid state file {}", path.display()))?;
    state
        .validate()
        .with_context(|| format!("invalid state file {}", path.display()))?;
    Ok(state)
}

/// Write `state` to `path` atomically: to a temporary file beside it,
/// synced, then renamed over it.
pub fn save(path: &Path, state: &StateFile) -> Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let tmp = tmp_path(path);
    let mut body = serde_json::to_vec_pretty(state)?;
    body.push(b'\n');
    let mut file = open_private(&tmp)?;
    file.write_all(&body)
        .and_then(|()| file.sync_all())
        .with_context(|| format!("failed to write {}", tmp.display()))?;
    drop(file);
    fs::rename(&tmp, path)
        .with_context(|| format!("failed to rename {} to {}", tmp.display(), path.display()))
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".tmp");
    PathBuf::from(name)
}

/// Created group-readable (0640) on Unix, truncating a leftover.
pub(crate) fn open_private(path: &Path) -> Result<fs::File> {
    open_with(
        path,
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true),
    )
}

pub(crate) fn open_with(path: &Path, options: &mut fs::OpenOptions) -> Result<fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o640);
    }
    options
        .open(path)
        .with_context(|| format!("failed to open {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "monte-risk-monitor-state-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn sample() -> StateFile {
        let mut state = StateFile::default();
        state.strategies.insert(
            "Strategy:a".to_owned(),
            PersistedLedger {
                session_id: Some("a-1".to_owned()),
                carried_pnl: -12.5,
                high_water_mark: 40.0,
                last_pnl: Some(3.0),
                last_sequence: Some(99),
                latched: true,
                latch_reason: Some("drawdown 52 reached drawdown_shutdown 50".to_owned()),
                tripped_at_ns: Some(1_000),
            },
        );
        state
            .strategies
            .insert("Strategy:b".to_owned(), PersistedLedger::default());
        state
    }

    #[test]
    fn a_saved_state_loads_back_the_same() {
        let dir = temp_dir("round-trip");
        let path = dir.join("nested").join("state.json");
        save(&path, &sample()).unwrap();
        assert_eq!(load(&path).unwrap(), sample());
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("null"), "None fields are skipped: {text}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_file_is_an_empty_state() {
        let dir = temp_dir("missing");
        assert_eq!(load(&dir.join("state.json")).unwrap(), StateFile::default());
    }

    #[test]
    fn missing_ledger_fields_take_defaults() {
        let dir = temp_dir("defaults");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        fs::write(
            &path,
            r#"{"schema_version":1,"strategies":{"Strategy:a":{"latched":true}}}"#,
        )
        .unwrap();
        let state = load(&path).unwrap();
        let ledger = &state.strategies["Strategy:a"];
        assert!(ledger.latched);
        assert_eq!(ledger.high_water_mark, 0.0);
        assert_eq!(ledger.session_id, None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_corrupt_or_unsupported_file_is_an_error() {
        let dir = temp_dir("corrupt");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        for body in [
            "{not json",
            r#"{"schema_version":2,"strategies":{}}"#,
            r#"{"strategies":{}}"#,
            r#"{"schema_version":1,"strategies":{"s":{"carried_pnl":"x"}}}"#,
        ] {
            fs::write(&path, body).unwrap();
            assert!(load(&path).is_err(), "{body}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_replaces_the_file_and_leaves_no_temporary() {
        let dir = temp_dir("atomic");
        let path = dir.join("state.json");
        save(&path, &StateFile::default()).unwrap();
        save(&path, &sample()).unwrap();
        assert!(!tmp_path(&path).exists());
        assert_eq!(load(&path).unwrap(), sample());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode & 0o007, 0, "not world-accessible: {mode:o}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ledgers_convert_both_ways() {
        let persisted = sample().strategies["Strategy:a"].clone();
        let ledger = Ledger::from(persisted.clone());
        assert!(ledger.latched);
        assert_eq!(PersistedLedger::from(&ledger), persisted);
    }
}
