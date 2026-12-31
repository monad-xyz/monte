//! Print (checkpoint, transaction, event index, Move type) from a finalized checkpoint.
use monte_venues::sui::chain::CheckpointFeed;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let endpoint = args.next().ok_or("required: GRPC_URL CHECKPOINT")?;
    let sequence = args.next().ok_or("missing checkpoint")?.parse()?;
    let mut feed = CheckpointFeed::connect(&endpoint)?;
    let cp = feed.checkpoint(sequence).await?;
    if cp.sequence_number != Some(sequence) {
        return Err("checkpoint sequence mismatch".into());
    }
    for tx in cp.transactions {
        let digest = tx.digest.ok_or("missing transaction digest")?;
        if let Some(events) = tx.events {
            for (index, event) in events.events.into_iter().enumerate() {
                println!(
                    "{sequence}\t{digest}\t{index}\t{}",
                    event.event_type.ok_or("missing event type")?
                );
            }
        }
    }
    Ok(())
}
