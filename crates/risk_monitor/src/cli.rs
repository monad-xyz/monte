//! `risk_monitor`'s command line, parsed by hand.

use anyhow::{Result, anyhow, bail};
use monte_market_data::nats_auth::{parse_nats_url, redact_nats_url};
use std::env;
use std::path::PathBuf;

const DEFAULT_NATS_URL: &str = "nats://127.0.0.1:4222";
const DEFAULT_STRATEGY_SUBJECT: &str = "strategy.*.status";
const DEFAULT_OUTPUT_DIR: &str = "/data/risk_monitor";
const DEFAULT_CONTROL_SUBJECT: &str = "risk_monitor.control";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliAction {
    Run,
    ValidateOnly,
    /// Ask a running monitor to clear this strategy's latch, then exit.
    ClearLatch(String),
    Help,
}

/// `Debug` is written out to redact `nats_addr`, which carries the NATS
/// credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct CliOptions {
    pub action: CliAction,
    pub config_path: Option<PathBuf>,
    /// `host:port` with any credentials, for `CONNECT`.
    pub nats_addr: String,
    /// The URL with credentials redacted, for printing.
    pub nats_label: String,
    pub allow_unauthenticated_nats: bool,
    pub strategy_subjects: Vec<String>,
    pub output_dir: PathBuf,
    pub state_path: PathBuf,
    pub observe_only: bool,
    pub control_subject: String,
}

impl std::fmt::Debug for CliOptions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CliOptions")
            .field("action", &self.action)
            .field("config_path", &self.config_path)
            .field("nats_addr", &redact_nats_url(&self.nats_addr))
            .field("nats_label", &self.nats_label)
            .field(
                "allow_unauthenticated_nats",
                &self.allow_unauthenticated_nats,
            )
            .field("strategy_subjects", &self.strategy_subjects)
            .field("output_dir", &self.output_dir)
            .field("state_path", &self.state_path)
            .field("observe_only", &self.observe_only)
            .field("control_subject", &self.control_subject)
            .finish()
    }
}

impl CliOptions {
    pub fn from_env_and_args(args: impl IntoIterator<Item = String>) -> Result<Self> {
        Self::from_lookup_and_args(|name| env::var(name).ok(), args)
    }

    pub fn from_lookup_and_args(
        lookup: impl Fn(&str) -> Option<String>,
        args: impl IntoIterator<Item = String>,
    ) -> Result<Self> {
        let mut config_path = None;
        let mut nats_url = None;
        let mut allow_unauthenticated_nats = false;
        let mut strategy_subjects = Vec::new();
        let mut output_dir = None;
        let mut state_path = None;
        let mut observe_only = false;
        let mut control_subject = None;
        let mut clear_latch = None;
        let mut validate_only = false;
        let mut help = false;

        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--config" => config_path = Some(PathBuf::from(next_arg(&mut args, &arg)?)),
                "--nats-url" => nats_url = Some(next_arg(&mut args, &arg)?),
                "--allow-unauthenticated-nats" => allow_unauthenticated_nats = true,
                "--strategy-subject" => strategy_subjects.push(next_arg(&mut args, &arg)?),
                "--output-dir" => output_dir = Some(PathBuf::from(next_arg(&mut args, &arg)?)),
                "--state-path" => state_path = Some(PathBuf::from(next_arg(&mut args, &arg)?)),
                "--observe-only" => observe_only = true,
                "--control-subject" => control_subject = Some(next_arg(&mut args, &arg)?),
                "--clear-latch" => clear_latch = Some(next_arg(&mut args, &arg)?),
                "--validate-only" => validate_only = true,
                "--help" | "-h" => help = true,
                unknown => bail!("unknown argument {unknown}"),
            }
        }

        let action = match (help, validate_only, clear_latch) {
            (true, _, _) => CliAction::Help,
            (false, true, Some(_)) => bail!("--validate-only and --clear-latch are exclusive"),
            (false, true, None) => CliAction::ValidateOnly,
            (false, false, Some(id)) => {
                if id.trim().is_empty() {
                    bail!("--clear-latch requires a strategy ID");
                }
                CliAction::ClearLatch(id)
            }
            (false, false, None) => CliAction::Run,
        };
        let nats_url = nats_url
            .or_else(|| lookup("NATS_URL"))
            .or_else(|| lookup("NATS_ADDR"))
            .unwrap_or_else(|| DEFAULT_NATS_URL.to_owned());
        if strategy_subjects.is_empty() {
            strategy_subjects.push(DEFAULT_STRATEGY_SUBJECT.to_owned());
        }
        let output_dir = output_dir.unwrap_or_else(|| PathBuf::from(DEFAULT_OUTPUT_DIR));
        let state_path = state_path.unwrap_or_else(|| output_dir.join("state.json"));
        let mut options = Self {
            action,
            config_path,
            nats_addr: String::new(),
            nats_label: String::new(),
            allow_unauthenticated_nats,
            strategy_subjects,
            output_dir,
            state_path,
            observe_only,
            control_subject: control_subject.unwrap_or_else(|| DEFAULT_CONTROL_SUBJECT.to_owned()),
        };
        if options.action == CliAction::Help {
            return Ok(options);
        }
        if matches!(options.action, CliAction::Run | CliAction::ValidateOnly)
            && options.config_path.is_none()
        {
            bail!("--config is required");
        }

        let parsed = parse_nats_url(&nats_url).map_err(|error| {
            anyhow!(
                "invalid NATS address {}: {error}",
                redact_nats_url(&nats_url)
            )
        })?;
        if options.action == CliAction::Run
            && !options.observe_only
            && !options.allow_unauthenticated_nats
        {
            let has_auth = parsed
                .auth()
                .map_err(|error| {
                    anyhow!("invalid NATS credentials in {}: {error}", parsed.redacted())
                })?
                .is_some();
            if !has_auth {
                bail!(
                    "an enforcing risk monitor requires credentials in NATS_URL \
                     (nats://user:pass@host:port or nats://token@host:port); pass \
                     --allow-unauthenticated-nats to override, or run --observe-only"
                );
            }
        }
        options.nats_addr = parsed.address();
        options.nats_label = parsed.redacted();
        Ok(options)
    }
}

fn next_arg(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String> {
    args.next()
        .ok_or_else(|| anyhow!("{flag} requires a value"))
}

pub fn usage() -> &'static str {
    "usage: risk_monitor --config PATH [--nats-url nats://USER:PASS@HOST:PORT] \
     [--allow-unauthenticated-nats] [--strategy-subject SUBJECT]... [--output-dir DIR] \
     [--state-path PATH] [--observe-only] [--control-subject SUBJECT]\n\
     \x20      risk_monitor --config PATH --validate-only\n\
     \x20      risk_monitor --clear-latch STRATEGY_ID [--nats-url URL] [--control-subject SUBJECT]\n\
     \n\
     Watches strategy.<id>.status, keeps its own high-water mark and drawdown per\n\
     strategy, and sets a strategy whose drawdown reaches drawdown_shutdown to\n\
     Stopped mode until an operator clears the latch with --clear-latch.\n\
     NATS_URL (or NATS_ADDR) is read when --nats-url is not given."
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(env: &[(&str, &str)], args: &[&str]) -> Result<CliOptions> {
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        CliOptions::from_lookup_and_args(
            move |name| {
                env.iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone())
            },
            args.iter().map(|arg| (*arg).to_owned()),
        )
    }

    #[test]
    fn defaults_for_an_enforcing_run() {
        let options = parse(
            &[("NATS_URL", "nats://user:secret@10.0.0.1:4222")],
            &["--config", "risk.json"],
        )
        .unwrap();
        assert_eq!(options.action, CliAction::Run);
        assert_eq!(options.config_path, Some(PathBuf::from("risk.json")));
        assert_eq!(options.nats_addr, "user:secret@10.0.0.1:4222");
        assert!(!options.nats_label.contains("secret"));
        assert_eq!(options.strategy_subjects, vec!["strategy.*.status"]);
        assert_eq!(options.output_dir, PathBuf::from("/data/risk_monitor"));
        assert_eq!(
            options.state_path,
            PathBuf::from("/data/risk_monitor/state.json")
        );
        assert_eq!(options.control_subject, "risk_monitor.control");
        assert!(!options.observe_only);
        assert!(!format!("{options:?}").contains("secret"));
    }

    #[test]
    fn flags_override_defaults() {
        let options = parse(
            &[("NATS_URL", "nats://ignored:1")],
            &[
                "--config",
                "c.json",
                "--nats-url",
                "nats://127.0.0.1:5000",
                "--observe-only",
                "--strategy-subject",
                "strategy.a.status",
                "--strategy-subject",
                "strategy.b.status",
                "--output-dir",
                "/tmp/out",
                "--control-subject",
                "risk.ctl",
            ],
        )
        .unwrap();
        assert_eq!(options.nats_addr, "127.0.0.1:5000");
        assert_eq!(
            options.strategy_subjects,
            vec!["strategy.a.status", "strategy.b.status"]
        );
        assert_eq!(options.state_path, PathBuf::from("/tmp/out/state.json"));
        assert_eq!(options.control_subject, "risk.ctl");
        assert!(options.observe_only);

        let options = parse(
            &[],
            &[
                "--config",
                "c.json",
                "--observe-only",
                "--state-path",
                "/s.json",
            ],
        )
        .unwrap();
        assert_eq!(options.state_path, PathBuf::from("/s.json"));
    }

    #[test]
    fn nats_addr_falls_back_to_nats_addr_then_the_default() {
        let options = parse(
            &[("NATS_ADDR", "nats://h:1")],
            &["--config", "c", "--observe-only"],
        )
        .unwrap();
        assert_eq!(options.nats_addr, "h:1");
        let options = parse(&[], &["--config", "c", "--observe-only"]).unwrap();
        assert_eq!(options.nats_addr, "127.0.0.1:4222");
    }

    #[test]
    fn an_enforcing_run_requires_nats_credentials() {
        let error = parse(&[], &["--config", "c"]).unwrap_err();
        assert!(
            error.to_string().contains("--allow-unauthenticated-nats"),
            "{error}"
        );
        assert!(parse(&[], &["--config", "c", "--allow-unauthenticated-nats"]).is_ok());
        assert!(parse(&[], &["--config", "c", "--observe-only"]).is_ok());
        assert!(parse(&[("NATS_URL", "nats://token@h:1")], &["--config", "c"]).is_ok());
    }

    #[test]
    fn config_is_required_except_for_help_and_clear_latch() {
        assert!(parse(&[], &["--observe-only"]).is_err());
        assert!(parse(&[], &["--validate-only"]).is_err());
        assert_eq!(parse(&[], &["--help"]).unwrap().action, CliAction::Help);
        assert_eq!(
            parse(&[], &["-h", "--bogus-value-after"])
                .unwrap_err()
                .to_string(),
            "unknown argument --bogus-value-after"
        );
        assert_eq!(
            parse(&[], &["--clear-latch", "Strategy:a"]).unwrap().action,
            CliAction::ClearLatch("Strategy:a".to_owned())
        );
        assert_eq!(
            parse(&[], &["--config", "c", "--validate-only"])
                .unwrap()
                .action,
            CliAction::ValidateOnly
        );
    }

    #[test]
    fn bad_arguments_are_errors() {
        assert!(parse(&[], &["--unknown"]).is_err());
        assert!(parse(&[], &["--config"]).is_err());
        assert!(parse(&[], &["--clear-latch", " "]).is_err());
        assert!(
            parse(
                &[],
                &["--config", "c", "--validate-only", "--clear-latch", "a"]
            )
            .is_err()
        );
        assert!(
            parse(
                &[],
                &["--config", "c", "--observe-only", "--nats-url", "tls://h:1"]
            )
            .is_err()
        );
    }
}
