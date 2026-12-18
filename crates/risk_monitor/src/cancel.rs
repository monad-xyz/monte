//! Venue cancel for an offline strategy: run the strategy's own live
//! startup pre-check (`monte_bot --live --max-messages 0`) in a short-lived
//! subprocess, on a worker thread. The pre-check builds every venue from the
//! strategy's runtime config, claiming the same wallet and API-key locks a
//! live strategy holds (so on the same host it refuses while the strategy is
//! alive), cancels the resting orders each venue account has in the
//! strategy's market, reads position, and exits without connecting to NATS.

use monte_core::strategy_subjects::subject_token;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

/// How long one pre-check may run before it is killed.
pub const VENUE_CANCEL_TIMEOUT: Duration = Duration::from_secs(60);
const JOB_QUEUE_CAPACITY: usize = 16;
const POLL_INTERVAL: Duration = Duration::from_millis(25);
/// How long to wait for a killed process's output pipes to close.
const OUTPUT_GRACE: Duration = Duration::from_secs(1);
const SUCCESS_DETAIL_MAX: usize = 300;
const FAILURE_DETAIL_MAX: usize = 600;
const FAILURE_TAIL_LINES: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VenueCancelJob {
    pub strategy_id: String,
    pub runtime_config: PathBuf,
    pub strategy_config: PathBuf,
    pub secrets_env: PathBuf,
    /// The monitor's `--output-dir`; each run gets a fresh directory under
    /// `venue_cancel/` here, removed when it ends.
    pub output_root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VenueCancelOutcome {
    Succeeded { detail: String },
    Failed { detail: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VenueCancelResult {
    pub strategy_id: String,
    pub outcome: VenueCancelOutcome,
}

/// Start the worker. Jobs go in on the returned sender; each one's result
/// comes back on the receiver. The worker ends when the sender is dropped.
pub fn spawn_venue_cancel_worker(
    monte_bot_bin: PathBuf,
    timeout: Duration,
) -> (SyncSender<VenueCancelJob>, Receiver<VenueCancelResult>) {
    let (job_tx, job_rx) = mpsc::sync_channel::<VenueCancelJob>(JOB_QUEUE_CAPACITY);
    let (result_tx, result_rx) = mpsc::channel();
    thread::Builder::new()
        .name("risk-monitor-venue-cancel".to_owned())
        .spawn(move || {
            for job in job_rx {
                let outcome = run_venue_cancel(&monte_bot_bin, &job, timeout);
                let result = VenueCancelResult {
                    strategy_id: job.strategy_id,
                    outcome,
                };
                if result_tx.send(result).is_err() {
                    return;
                }
            }
        })
        .expect("risk monitor venue cancel thread must spawn");
    (job_tx, result_rx)
}

/// Run one pre-check to completion or `timeout`.
pub fn run_venue_cancel(
    monte_bot_bin: &Path,
    job: &VenueCancelJob,
    timeout: Duration,
) -> VenueCancelOutcome {
    let output_dir = match fresh_output_dir(&job.output_root, &job.strategy_id) {
        Ok(dir) => dir,
        Err(error) => {
            return VenueCancelOutcome::Failed {
                detail: format!("failed to create a venue cancel output dir: {error}"),
            };
        }
    };
    let outcome = run_in(monte_bot_bin, job, &output_dir, timeout);
    let _ = std::fs::remove_dir_all(&output_dir);
    outcome
}

fn fresh_output_dir(output_root: &Path, strategy_id: &str) -> std::io::Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let parent = output_root.join("venue_cancel");
    std::fs::create_dir_all(&parent)?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let dir = parent.join(format!(
        "{}-{nanos}-{}",
        subject_token(strategy_id),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&dir)?;
    Ok(dir)
}

/// The pre-check's arguments. Paths only: no secrets, no NATS address.
pub fn venue_cancel_args(job: &VenueCancelJob, output_dir: &Path) -> Vec<std::ffi::OsString> {
    vec![
        "--config".into(),
        job.runtime_config.clone().into(),
        "--strategy".into(),
        job.strategy_config.clone().into(),
        "--secrets-env".into(),
        job.secrets_env.clone().into(),
        "--live".into(),
        "--max-messages".into(),
        "0".into(),
        "--allow-unauthenticated-nats".into(),
        "--output-dir".into(),
        output_dir.as_os_str().to_owned(),
    ]
}

fn run_in(
    monte_bot_bin: &Path,
    job: &VenueCancelJob,
    output_dir: &Path,
    timeout: Duration,
) -> VenueCancelOutcome {
    // The environment is inherited: wallet lock settings such as
    // `MONTE_WALLET_LOCK_DIR` must match the strategy's.
    let mut child = match Command::new(monte_bot_bin)
        .args(venue_cancel_args(job, output_dir))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            return VenueCancelOutcome::Failed {
                detail: format!("failed to spawn {}: {error}", monte_bot_bin.display()),
            };
        }
    };
    // Read both pipes as the process runs so a chatty pre-check never blocks
    // on a full pipe.
    let stdout = read_in_background(child.stdout.take());
    let stderr = read_in_background(child.stderr.take());
    let status = wait_until(&mut child, Instant::now() + timeout);
    let grace = Instant::now() + OUTPUT_GRACE;
    let stdout = collect(stdout, grace);
    let stderr = collect(stderr, grace);
    match status {
        Some(Ok(status)) if status.success() => VenueCancelOutcome::Succeeded {
            detail: truncate(
                last_lines(&stdout, 1)
                    .pop()
                    .unwrap_or("exited 0 with no output"),
                SUCCESS_DETAIL_MAX,
            ),
        },
        Some(Ok(status)) => failed(describe_status(status), &stdout, &stderr),
        Some(Err(error)) => failed(format!("failed to wait: {error}"), &stdout, &stderr),
        None => failed(
            format!("timed out after {}s", timeout.as_secs_f64()),
            &stdout,
            &stderr,
        ),
    }
}

/// The exit status, or `None` after killing a process still running at
/// `deadline`.
fn wait_until(child: &mut Child, deadline: Instant) -> Option<std::io::Result<ExitStatus>> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(Ok(status)),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => thread::sleep(POLL_INTERVAL),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Some(Err(error));
            }
        }
    }
}

fn read_in_background(pipe: Option<impl Read + Send + 'static>) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    if let Some(mut pipe) = pipe {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
        });
    }
    rx
}

/// A pipe's contents; empty if a lingering grandchild keeps it open past
/// `deadline`.
fn collect(output: Receiver<String>, deadline: Instant) -> String {
    output
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap_or_default()
}

fn describe_status(status: ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit code {code}"),
        None => format!("terminated: {status}"),
    }
}

fn failed(reason: String, stdout: &str, stderr: &str) -> VenueCancelOutcome {
    let mut parts = vec![reason];
    parts.extend(
        last_lines(stderr, FAILURE_TAIL_LINES)
            .into_iter()
            .map(str::to_owned),
    );
    parts.extend(
        last_lines(stdout, FAILURE_TAIL_LINES)
            .into_iter()
            .map(str::to_owned),
    );
    VenueCancelOutcome::Failed {
        detail: truncate(&parts.join(" | "), FAILURE_DETAIL_MAX),
    }
}

/// The last `count` non-empty lines, trimmed, oldest first.
fn last_lines(text: &str, count: usize) -> Vec<&str> {
    let mut lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .rev()
        .take(count)
        .collect();
    lines.reverse();
    lines
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "monte-risk-monitor-cancel-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn script(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("fake_monte_bot");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn job(output_root: &Path) -> VenueCancelJob {
        VenueCancelJob {
            strategy_id: "Strategy:test".to_owned(),
            runtime_config: PathBuf::from("/etc/monte/test/runtime.json"),
            strategy_config: PathBuf::from("/etc/monte/test/strategy.json"),
            secrets_env: PathBuf::from("/etc/monte/test/secrets.env"),
            output_root: output_root.to_owned(),
        }
    }

    #[test]
    fn a_successful_pre_check_gets_the_paths_and_a_fresh_output_dir() {
        let dir = temp_dir("success");
        let argv = dir.join("argv");
        let seen = dir.join("output_dir_existed");
        let bin = script(
            &dir,
            &format!(
                "for arg in \"$@\"; do echo \"$arg\"; done > {argv}\n\
                 while [ $# -gt 0 ]; do\n\
                   if [ \"$1\" = --output-dir ] && [ -d \"$2\" ]; then echo yes > {seen}; fi\n\
                   shift\n\
                 done\n\
                 echo 'canceling resting orders'\n\
                 echo 'live runtime assembled: 2 venues'\n\
                 echo",
                argv = argv.display(),
                seen = seen.display(),
            ),
        );
        let (jobs, results) = spawn_venue_cancel_worker(bin, Duration::from_secs(10));
        jobs.send(job(&dir.join("out"))).unwrap();
        let result = results.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(result.strategy_id, "Strategy:test");
        assert_eq!(
            result.outcome,
            VenueCancelOutcome::Succeeded {
                detail: "live runtime assembled: 2 venues".to_owned()
            }
        );

        let args: Vec<String> = std::fs::read_to_string(&argv)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            &args[..11],
            [
                "--config",
                "/etc/monte/test/runtime.json",
                "--strategy",
                "/etc/monte/test/strategy.json",
                "--secrets-env",
                "/etc/monte/test/secrets.env",
                "--live",
                "--max-messages",
                "0",
                "--allow-unauthenticated-nats",
                "--output-dir",
            ]
        );
        assert_eq!(args.len(), 12);
        let output_dir = PathBuf::from(&args[11]);
        assert!(output_dir.starts_with(dir.join("out").join("venue_cancel")));
        assert!(
            output_dir
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("strategy_test-")
        );
        assert!(seen.exists(), "the output dir existed during the run");
        assert!(!output_dir.exists(), "the output dir is removed afterwards");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_nonzero_exit_fails_with_the_code_and_stderr() {
        let dir = temp_dir("nonzero");
        let bin = script(
            &dir,
            "echo 'building venues'\n\
             echo 'warning: something' >&2\n\
             echo 'error: wallet lock held by pid 42' >&2\n\
             exit 3",
        );
        let outcome = run_venue_cancel(&bin, &job(&dir.join("out")), Duration::from_secs(10));
        let VenueCancelOutcome::Failed { detail } = outcome else {
            panic!("{outcome:?}");
        };
        assert!(detail.contains("exit code 3"), "{detail}");
        assert!(detail.contains("wallet lock held by pid 42"), "{detail}");
        assert!(detail.contains("building venues"), "{detail}");
        assert!(!detail.contains('\n'), "{detail}");
        let leftovers = std::fs::read_dir(dir.join("out").join("venue_cancel"))
            .unwrap()
            .count();
        assert_eq!(leftovers, 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_hung_pre_check_is_killed_at_the_timeout() {
        let dir = temp_dir("timeout");
        let pid_file = dir.join("pid");
        let bin = script(
            &dir,
            &format!("echo $$ > {}\nexec sleep 30", pid_file.display()),
        );
        let started = Instant::now();
        let outcome = run_venue_cancel(&bin, &job(&dir.join("out")), Duration::from_millis(200));
        assert!(started.elapsed() < Duration::from_secs(5));
        let VenueCancelOutcome::Failed { detail } = outcome else {
            panic!("{outcome:?}");
        };
        assert!(detail.contains("timed out after 0.2s"), "{detail}");
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let alive = Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "the pre-check process was killed");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_binary_fails_to_spawn() {
        let dir = temp_dir("missing");
        let outcome = run_venue_cancel(
            &dir.join("no_such_monte_bot"),
            &job(&dir.join("out")),
            Duration::from_secs(1),
        );
        let VenueCancelOutcome::Failed { detail } = outcome else {
            panic!("{outcome:?}");
        };
        assert!(detail.contains("failed to spawn"), "{detail}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn details_are_trimmed() {
        let long = "x".repeat(1000);
        assert_eq!(truncate(&long, 300).chars().count(), 300);
        let VenueCancelOutcome::Failed { detail } = failed("exit code 1".to_owned(), &long, "")
        else {
            unreachable!()
        };
        assert_eq!(detail.chars().count(), FAILURE_DETAIL_MAX);
    }
}
