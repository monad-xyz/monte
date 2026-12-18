use monte_risk_monitor::cli::{CliAction, CliOptions, usage};
use monte_risk_monitor::config::RiskMonitorConfig;
use monte_risk_monitor::control::request_clear_latch;
use monte_risk_monitor::run::{RunSettings, run};
use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    let options = match CliOptions::from_env_and_args(env::args().skip(1)) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("risk_monitor: {error:#}\n{}", usage());
            return ExitCode::from(2);
        }
    };
    if options.action == CliAction::Help {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }
    println!("{}", monte_core::startup_line!());
    if let CliAction::ClearLatch(strategy_id) = &options.action {
        return match request_clear_latch(&options.nats_addr, &options.control_subject, strategy_id)
        {
            Ok(reply) => {
                println!(
                    "{}: {}",
                    if reply.accepted {
                        "accepted"
                    } else {
                        "rejected"
                    },
                    reply.message
                );
                if reply.accepted {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                }
            }
            Err(error) => {
                eprintln!("risk_monitor: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let config_path = options
        .config_path
        .as_deref()
        .expect("--config is checked for run and --validate-only");
    let config = match RiskMonitorConfig::load(config_path) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("risk_monitor: {error:#}");
            return ExitCode::FAILURE;
        }
    };
    if options.action == CliAction::ValidateOnly {
        println!("OK: {}", config.summary());
        return ExitCode::SUCCESS;
    }
    match run(&RunSettings::new(&options), config, || false) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("risk_monitor: {error:#}");
            ExitCode::FAILURE
        }
    }
}
