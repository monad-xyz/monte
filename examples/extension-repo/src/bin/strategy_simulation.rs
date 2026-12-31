use anyhow::Result;
use std::env;

#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

fn main() -> Result<()> {
    monte_runtime::strategy_simulation::run_cli_with_extension(
        env::args().skip(1),
        &my_signals::signal_registry(),
        my_signals::EXTENSION_BUILD_INFO,
    )
}
