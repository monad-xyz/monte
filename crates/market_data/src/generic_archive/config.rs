use crate::avro_files::require_segment_spool;
use crate::live_publish::nats_addr_from_url;
use crate::nats_auth::redact_nats_url;
use crate::recorder_common::{
    AvroCodecChoice, env_var_any, market_data_root_env, parse_segment_duration_env, run_seconds_env,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::{env, path::PathBuf, time::Duration};

pub const EXTERNAL_ARCHIVE_DIR: &str = "external";

#[derive(Clone, Debug)]
pub struct ArchiverConfig {
    pub market_data_root: PathBuf,
    pub archive_dir: PathBuf,
    pub nats_addr: String,
    pub subjects: Vec<String>,
    pub segment_duration: Option<Duration>,
    pub codec: AvroCodecChoice,
    pub run_seconds: Option<Duration>,
}

impl ArchiverConfig {
    pub fn from_env() -> Result<Self> {
        // Validate the segment spool up front so a misconfigured archiver fails
        // immediately rather than writing unregistered segments.
        let _ = require_segment_spool()?;
        let market_data_root = market_data_root_env();
        let archive_dir = market_data_root.join(EXTERNAL_ARCHIVE_DIR);
        let nats_url = env_var_any(&["MARKET_DATA_NATS_URL", "NATS_URL", "NATS_ADDR"])
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                anyhow!(
                    "MARKET_DATA_NATS_URL or NATS_URL is required for envelope_archiver"
                )
            })?;
        let nats_addr = nats_addr_from_url(&nats_url).map_err(|error| {
            anyhow!(
                "invalid NATS URL {}: {error}",
                redact_nats_url(&nats_url)
            )
        })?;
        let raw_subjects = env::var("ARCHIVE_NATS_SUBJECTS")
            .context("ARCHIVE_NATS_SUBJECTS is required (comma-separated NATS subjects)")?;
        let subjects = parse_subjects(&raw_subjects)?;
        let segment_duration = parse_segment_duration_env()?;
        let codec = AvroCodecChoice::from_env()?;
        let run_seconds = run_seconds_env()?;
        Ok(Self {
            market_data_root,
            archive_dir,
            nats_addr,
            subjects,
            segment_duration,
            codec,
            run_seconds,
        })
    }
}

pub(crate) fn parse_subjects(raw: &str) -> Result<Vec<String>> {
    let mut subjects = Vec::new();
    for entry in raw.split(',') {
        let subject = entry.trim();
        if subject.is_empty() {
            continue;
        }
        ensure!(
            !subject.chars().any(char::is_whitespace),
            "invalid NATS subject in ARCHIVE_NATS_SUBJECTS: {subject:?}"
        );
        if !subjects.iter().any(|existing| existing == subject) {
            subjects.push(subject.to_owned());
        }
    }
    if subjects.is_empty() {
        bail!("ARCHIVE_NATS_SUBJECTS must contain at least one NATS subject");
    }
    Ok(subjects)
}
