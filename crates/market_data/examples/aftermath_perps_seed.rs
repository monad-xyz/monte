//! Check that a seeded Aftermath Perpetuals book, fed events, stays equal to
//! the chain's.
//!
//! ```sh
//! cargo run -p monte-market-data --example aftermath_perps_seed -- \
//!     https://fullnode.mainnet.sui.io:443 --count 300 \
//!     --market 0x05b5c3bea84c4b8f33cf592d899008336dcbae8c9c6c75b2f8e7b8f7878744c1
//! ```
//!
//! For each market it reads every resting order as of checkpoint N over
//! GraphQL, seeds a book with them, applies the order events of checkpoints
//! N+1 through M read over gRPC, then reads every resting order as of M and
//! requires the two books to hold the same orders: the same IDs, accounts,
//! and sizes. A seeded book holds every order, so any event it cannot
//! reconcile is an error too, as is a taker total that disagrees with the
//! maker fills before it.
//!
//! N defaults to `--count` checkpoints before the newest one the GraphQL
//! service has indexed. Read-only: it sends no transaction.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result, bail};
use futures_util::{StreamExt, stream};
use monte_core::Side;
use monte_market_data::aftermath_perps::book::PerpsBook;
use monte_market_data::aftermath_perps::events::{
    EVENTS_MODULE, MarketId, PerpsEvent, decode_event, order_price_raw, order_side, raw_to_f64,
};
use monte_market_data::aftermath_perps::seed::{BookSeed, read_seed};
use monte_venues::sui::chain::objects::{MAINNET_GRAPHQL, ObjectReader};
use monte_venues::sui::chain::{CheckpointEvents, CheckpointFeed};

/// Other readers share the public endpoints' rate limit.
const DEFAULT_IN_FLIGHT: usize = 2;
const MAX_ATTEMPTS: u32 = 8;
/// How many differing orders to print per market.
const SHOWN: usize = 10;

/// One checkpoint's events, retried with backoff while the node throttles.
async fn fetch(mut feed: CheckpointFeed, sequence: u64) -> Result<CheckpointEvents> {
    let mut delay = std::time::Duration::from_millis(250);
    for attempt in 1.. {
        match feed.events(sequence).await {
            Ok(events) => return Ok(events),
            Err(_) if attempt < MAX_ATTEMPTS => {
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(std::time::Duration::from_secs(8));
            }
            Err(err) => {
                return Err(err).with_context(|| format!("checkpoint {sequence}"));
            }
        }
    }
    unreachable!("the loop returns")
}

struct Args {
    endpoint: String,
    graphql: String,
    markets: Vec<MarketId>,
    from: Option<u64>,
    count: u64,
    in_flight: usize,
}

fn parse_args() -> Result<Args> {
    let mut args = std::env::args().skip(1);
    let endpoint = args.next().context(
        "usage: aftermath_perps_seed GRPC_URL --market 0x.. [--market 0x..]... \
         [--count N] [--from SEQ] [--graphql URL] [--in-flight N]",
    )?;
    let mut parsed = Args {
        endpoint,
        graphql: MAINNET_GRAPHQL.to_owned(),
        markets: Vec::new(),
        from: None,
        count: 300,
        in_flight: DEFAULT_IN_FLIGHT,
    };
    while let Some(flag) = args.next() {
        let mut value = || args.next().with_context(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--count" => parsed.count = value()?.parse()?,
            "--from" => parsed.from = Some(value()?.parse()?),
            "--graphql" => parsed.graphql = value()?,
            "--in-flight" => parsed.in_flight = value()?.parse()?,
            "--market" => parsed
                .markets
                .push(MarketId::from_hex(&value()?).context("--market takes a 0x object ID")?),
            other => bail!("unknown argument {other}"),
        }
    }
    if parsed.markets.is_empty() {
        bail!("give at least one --market");
    }
    if parsed.count == 0 {
        bail!("--count must be at least 1");
    }
    Ok(parsed)
}

/// Reads a market's seed and builds its book, checking that the book holds
/// each order read exactly once.
async fn seeded(
    reader: &ObjectReader,
    market: MarketId,
    checkpoint: u64,
) -> Result<(BookSeed, PerpsBook)> {
    let seed = read_seed(reader, market, checkpoint)
        .await
        .with_context(|| format!("seeding {market} at checkpoint {checkpoint}"))?;
    let distinct: HashSet<u128> = seed.resting().map(|(order_id, _, _)| order_id).collect();
    let book = seed.book();
    if distinct.len() != seed.orders().len() || book.order_count() != distinct.len() {
        bail!(
            "{market} at checkpoint {checkpoint}: {} orders read, {} distinct, {} in the book",
            seed.orders().len(),
            distinct.len(),
            book.order_count()
        );
    }
    Ok((seed, book))
}

struct Market {
    book: PerpsBook,
    seeded: usize,
    posted: u64,
    canceled: u64,
    fills: u64,
    /// `PostedOrder` events of size zero, and fills that traded nothing.
    empty_posts: u64,
    empty_fills: u64,
    /// Fills that traded nothing where the maker is also the taker.
    own_empty_fills: u64,
    empty_fill_places: Vec<String>,
    anomalies: Vec<String>,
    /// The last event that named each order, to explain a difference.
    last_event: HashMap<u128, String>,
}

#[derive(Default)]
struct Run {
    markets: BTreeMap<MarketId, Market>,
    /// Maker fills by taker side in the transaction being read, to check
    /// against the taker totals that follow them.
    pending: HashMap<MarketId, (u128, u128)>,
    taker_mismatches: Vec<String>,
    events: u64,
}

impl Run {
    fn apply(&mut self, event: &PerpsEvent, place: &str) {
        match event {
            PerpsEvent::PostedOrder(order) => {
                let Some(market) = self.markets.get_mut(&order.market) else {
                    return;
                };
                self.events += 1;
                market.posted += 1;
                market.empty_posts += u64::from(order.order_size == 0);
                let applied = market.book.apply_posted(order);
                if let Some(anomaly) = applied.anomaly {
                    market.anomalies.push(format!("{place}: {anomaly:?}"));
                }
                market.last_event.insert(
                    order.order_id,
                    format!("{place}: PostedOrder size {}", order.order_size),
                );
            }
            PerpsEvent::CanceledOrder(order) => {
                let Some(market) = self.markets.get_mut(&order.market) else {
                    return;
                };
                self.events += 1;
                market.canceled += 1;
                let applied = market.book.apply_canceled(order);
                if let Some(anomaly) = applied.anomaly {
                    market.anomalies.push(format!("{place}: {anomaly:?}"));
                }
                market.last_event.insert(
                    order.order_id,
                    format!(
                        "{place}: CanceledOrder size {} reason {}",
                        order.size, order.cancelation_reason
                    ),
                );
            }
            PerpsEvent::FilledMakerOrders(makers) => {
                for fill in &makers.fills {
                    let Some(market) = self.markets.get_mut(&fill.market) else {
                        continue;
                    };
                    self.events += 1;
                    market.fills += 1;
                    if fill.filled_size == 0 {
                        market.empty_fills += 1;
                        let own = fill.maker_account_id == fill.taker_account_id;
                        market.own_empty_fills += u64::from(own);
                        // Each removal a match made without trading, so a
                        // real case can be looked up by its digest.
                        market.empty_fill_places.push(format!(
                            "{place}: {} removed without trading, remaining {} canceled {} \
                             reason {:?}, {}",
                            describe(fill.order_id),
                            fill.remaining_size,
                            fill.canceled_size,
                            fill.cancelation_reason,
                            if own {
                                "maker is the taker"
                            } else {
                                "maker is another account"
                            }
                        ));
                    }
                    // A fill that trades nothing need not print a trade, so
                    // the totals come from the event, not from the print.
                    let applied = market.book.apply_fill(fill);
                    if let Some(anomaly) = applied.anomaly {
                        market.anomalies.push(format!("{place}: {anomaly:?}"));
                    }
                    market.last_event.insert(
                        fill.order_id,
                        format!(
                            "{place}: FilledMakerOrder filled {} remaining {} canceled {} reason {:?}",
                            fill.filled_size,
                            fill.remaining_size,
                            fill.canceled_size,
                            fill.cancelation_reason
                        ),
                    );
                    let totals = self.pending.entry(fill.market).or_default();
                    match order_side(fill.order_id) {
                        // The taker sold into a bid.
                        Side::Buy => totals.0 += u128::from(fill.filled_size),
                        // The taker bought from an ask.
                        Side::Sell => totals.1 += u128::from(fill.filled_size),
                    }
                }
            }
            PerpsEvent::FilledTakerOrder(taker) => {
                if !self.markets.contains_key(&taker.market) {
                    return;
                }
                self.events += 1;
                // Taker totals are 18-decimal; maker sizes are 9-decimal.
                let (sold, bought) = self.pending.remove(&taker.market).unwrap_or_default();
                let expected = (
                    taker.base_asset_delta_ask.to_f64(),
                    taker.base_asset_delta_bid.to_f64(),
                );
                let got = (sold as f64 / 1e9, bought as f64 / 1e9);
                let close = |a: f64, b: f64| (a - b).abs() <= 1e-9 * a.abs().max(1.0);
                if !close(expected.0, got.0) || !close(expected.1, got.1) {
                    self.taker_mismatches.push(format!(
                        "{place}: taker sold {} bought {}, maker fills sum to {} and {}",
                        expected.0, expected.1, got.0, got.1
                    ));
                }
            }
        }
    }
}

fn describe(order_id: u128) -> String {
    let side = match order_side(order_id) {
        Side::Buy => "bid",
        Side::Sell => "ask",
    };
    format!(
        "{side} {} id {order_id}",
        raw_to_f64(order_price_raw(order_id))
    )
}

/// Every way the replayed book differs from the chain's, order by order and
/// then level by level.
fn differences(market: &Market, chain: &PerpsBook) -> Vec<String> {
    let last = |order_id: &u128| {
        market
            .last_event
            .get(order_id)
            .map_or("no event in the run", String::as_str)
    };
    let mut found = Vec::new();
    for order in market.book.orders() {
        match chain.order(order.order_id) {
            None => found.push(format!(
                "replayed book holds {} (account {}, size {}), the chain does not; last: {}",
                describe(order.order_id),
                order.account_id,
                order.size_raw,
                last(&order.order_id)
            )),
            Some(on_chain)
                if on_chain.size_raw != order.size_raw
                    || on_chain.account_id != order.account_id =>
            {
                found.push(format!(
                    "{}: replayed account {} size {}, chain account {} size {}; last: {}",
                    describe(order.order_id),
                    order.account_id,
                    order.size_raw,
                    on_chain.account_id,
                    on_chain.size_raw,
                    last(&order.order_id)
                ));
            }
            Some(_) => {}
        }
    }
    for order in chain.orders() {
        if market.book.order(order.order_id).is_none() {
            found.push(format!(
                "chain holds {} (account {}, size {}), the replayed book does not; last: {}",
                describe(order.order_id),
                order.account_id,
                order.size_raw,
                last(&order.order_id)
            ));
        }
    }
    for (label, side) in [("ask", Side::Sell), ("bid", Side::Buy)] {
        let replayed: Vec<_> = market.book.levels(side).collect();
        let on_chain: Vec<_> = chain.levels(side).collect();
        if replayed != on_chain {
            found.push(format!(
                "{label} levels differ: {} replayed, {} on chain",
                replayed.len(),
                on_chain.len()
            ));
        }
    }
    found
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = parse_args()?;
    let reader = ObjectReader::new(args.graphql.clone());
    let feed = CheckpointFeed::connect(&args.endpoint)?;
    let from = match args.from {
        Some(from) => from,
        None => reader
            .latest_checkpoint()
            .await?
            .checked_sub(args.count)
            .context("--count exceeds the chain's length")?,
    };
    let to = from + args.count;
    eprintln!(
        "seeding {} markets at checkpoint {from}, replaying {} checkpoints to {to}",
        args.markets.len(),
        args.count
    );

    let mut run = Run::default();
    for market in &args.markets {
        let (seed, book) = seeded(&reader, *market, from).await?;
        run.markets.insert(
            *market,
            Market {
                book,
                seeded: seed.orders().len(),
                posted: 0,
                canceled: 0,
                fills: 0,
                empty_posts: 0,
                empty_fills: 0,
                own_empty_fills: 0,
                empty_fill_places: Vec::new(),
                anomalies: Vec::new(),
                last_event: HashMap::new(),
            },
        );
    }

    let (mut first_ms, mut last_ms) = (0, 0);
    let mut checkpoints = stream::iter(from + 1..=to)
        .map(|sequence| fetch(feed.clone(), sequence))
        .buffered(args.in_flight.max(1));
    while let Some(checkpoint) = checkpoints.next().await {
        let checkpoint = checkpoint?;
        if first_ms == 0 {
            first_ms = checkpoint.timestamp_ms;
        }
        last_ms = checkpoint.timestamp_ms;
        let mut transaction = u64::MAX;
        for event in &checkpoint.events {
            if !event.event_type.starts_with(EVENTS_MODULE) {
                continue;
            }
            if event.transaction_index != transaction {
                transaction = event.transaction_index;
                run.pending.clear();
            }
            let place = format!(
                "checkpoint {} tx {} event {}",
                checkpoint.sequence, event.transaction_digest, event.event_index
            );
            if let Some(decoded) = decode_event(&event.event_type, &event.contents)
                .with_context(|| format!("decoding {} at {place}", event.event_type))?
            {
                run.apply(&decoded, &place);
            }
        }
    }
    drop(checkpoints);

    println!(
        "{} checkpoints ({}..={to}), {:.1}s of chain time, {} events in {} markets",
        args.count,
        from + 1,
        (last_ms - first_ms) as f64 / 1e3,
        run.events,
        run.markets.len()
    );
    let mut failures = run.taker_mismatches.len();
    for (id, market) in &run.markets {
        let (seed, chain) = seeded(&reader, *id, to).await?;
        let found = differences(market, &chain);
        failures += found.len() + market.anomalies.len();
        println!(
            "\n{id}\n  seeded {} at {from} | posted {} canceled {} fills {} | \
             replayed {} | chain {} at {to} | {} | anomalies {}",
            market.seeded,
            market.posted,
            market.canceled,
            market.fills,
            market.book.order_count(),
            seed.orders().len(),
            if found.is_empty() {
                "IDENTICAL".to_owned()
            } else {
                format!("{} DIFFERENCES", found.len())
            },
            market.anomalies.len()
        );
        if market.empty_posts + market.empty_fills > 0 {
            println!(
                "  {} posts of size zero, {} fills that traded nothing ({} with the maker as taker)",
                market.empty_posts, market.empty_fills, market.own_empty_fills
            );
        }
        for line in market.empty_fill_places.iter().take(SHOWN) {
            println!("  - {line}");
        }
        for line in found.iter().take(SHOWN) {
            println!("  ! {line}");
        }
        for line in market.anomalies.iter().take(SHOWN) {
            println!("  ! {line}");
        }
    }
    for line in run.taker_mismatches.iter().take(SHOWN) {
        println!("! {line}");
    }
    println!("\ntotal failures: {failures}");
    if failures > 0 {
        bail!("{failures} differences between the replayed books and the chain");
    }
    Ok(())
}
