//! The risk monitor: a process apart from the strategy processes that
//! watches their status telemetry, keeps its own high-water mark and
//! drawdown per strategy, and sets a strategy whose drawdown reaches its
//! `drawdown_shutdown` to `Stopped` mode, holding it there until an operator
//! clears the latch.

pub mod audit;
pub mod cancel;
pub mod cli;
pub mod config;
pub mod control;
pub mod evaluator;
pub mod monitor;
pub mod run;
pub mod state_file;
