#[tokio::main]
async fn main() -> anyhow::Result<()> {
    monte_market_data::slipstream::run_from_env().await
}
