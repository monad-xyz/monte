use anyhow::Result;
use std::env;

#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

fn main() -> Result<()> {
    monte_runtime::strategy_simulation::run_cli(env::args().skip(1), &bench_signals::signal_registry())
}
