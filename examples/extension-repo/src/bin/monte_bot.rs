use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    monte_runtime::bot::run_cli_with_extension(
        env::args().skip(1),
        &my_signals::signal_registry(),
        my_signals::EXTENSION_BUILD_INFO,
    )
}
