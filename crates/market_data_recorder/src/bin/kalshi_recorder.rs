#[tokio::main]
async fn main() {
    if let Err(err) = monte_market_data::kalshi::run_from_env().await {
        eprintln!("kalshi_recorder error: {err:#}");
        std::process::exit(1);
    }
}
