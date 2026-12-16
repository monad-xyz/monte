#[tokio::main]
async fn main() -> anyhow::Result<()> {
    monte_market_data::tardis::run_backfill_from_env().await
}
