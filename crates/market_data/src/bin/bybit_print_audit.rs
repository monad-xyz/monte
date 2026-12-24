//! Read-only comparison of Bybit books with and without off-book print filtering.

use anyhow::{Context, Result, anyhow, bail};
use chrono::NaiveDate;
use monte_core::{InstrumentId, Side, Timestamp};
use monte_engine::MarketDataEngine;
use monte_feed::{Feed, MarketDataUpdate, MarketDataUpdatePayload, PublicTradeUpdate};
use monte_market_data::replay::{HistoricalMarketDataReader, HistoricalReplayRun};
use monte_signals::SignalRegistry;
use serde::Serialize;
use std::{env, path::PathBuf};

const EXAMPLE_LIMIT: usize = 10;

#[derive(Debug)]
struct Args {
    instrument: InstrumentId,
    date: NaiveDate,
    market_data_root: PathBuf,
}

impl Args {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut instrument = None;
        let mut date = None;
        let mut market_data_root = None;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--instrument" => instrument = Some(required_arg(&mut args, "--instrument")?),
                "--date" => {
                    let value = required_arg(&mut args, "--date")?;
                    date = Some(
                        NaiveDate::parse_from_str(&value, "%Y-%m-%d").with_context(|| {
                            format!("invalid --date {value}; expected YYYY-MM-DD")
                        })?,
                    );
                }
                "--market-data-root" => {
                    market_data_root = Some(PathBuf::from(required_arg(
                        &mut args,
                        "--market-data-root",
                    )?));
                }
                "--help" | "-h" => {
                    println!(
                        "usage: bybit_print_audit --instrument BYBIT.SYMBOL --date YYYY-MM-DD [--market-data-root PATH]"
                    );
                    std::process::exit(0);
                }
                other => bail!("unknown argument {other}"),
            }
        }
        let instrument = InstrumentId::from(instrument.context("--instrument is required")?);
        if !instrument.as_str().starts_with("BYBIT.") {
            bail!("--instrument must name a Bybit feed");
        }
        Ok(Self {
            instrument,
            date: date.context("--date is required")?,
            market_data_root: market_data_root
                .or_else(|| env::var_os("MARKET_DATA_ROOT").map(PathBuf::from))
                .unwrap_or_else(|| PathBuf::from("data")),
        })
    }

    fn timestamps(&self) -> Result<(Timestamp, Timestamp)> {
        let start = self.date.and_hms_opt(0, 0, 0).unwrap().and_utc();
        let end = self
            .date
            .succ_opt()
            .context("--date has no following day")?
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc();
        let start_ns = start
            .timestamp_nanos_opt()
            .context("--date is out of range")?;
        let end_ns = end
            .timestamp_nanos_opt()
            .context("--date is out of range")?;
        Ok((
            Timestamp::try_from(start_ns).context("--date must be after 1970-01-01")?,
            Timestamp::try_from(end_ns).context("--date must be after 1970-01-01")?,
        ))
    }
}

fn required_arg(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String> {
    args.next()
        .ok_or_else(|| anyhow!("{flag} requires a value"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
struct Level {
    price: f64,
    quantity: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
struct Bbo {
    bid: Option<Level>,
    ask: Option<Level>,
}

impl Bbo {
    fn from_feed(feed: &Feed) -> Self {
        Self {
            bid: feed.best_bid().map(|level| Level {
                price: level.price,
                quantity: level.quantity,
            }),
            ask: feed.best_ask().map(|level| Level {
                price: level.price,
                quantity: level.quantity,
            }),
        }
    }
}

#[derive(Default, Serialize)]
struct FlagCounts {
    yes: u64,
    no: u64,
    missing: u64,
}

impl FlagCounts {
    fn observe(&mut self, flag: Option<bool>) {
        match flag {
            Some(true) => self.yes += 1,
            Some(false) => self.no += 1,
            None => self.missing += 1,
        }
    }
}

#[derive(Serialize)]
struct Example {
    timestamp_ns: Timestamp,
    trade_side: Side,
    trade_price: f64,
    trade_size: f64,
    block_trade: Option<bool>,
    rpi: Option<bool>,
    filtered_bbo: Bbo,
    unfiltered_bbo: Bbo,
}

#[derive(Default, Serialize)]
struct BookComparison {
    /// A print can change depth without changing the best bid or ask.
    flagged_prints_changing_unfiltered_bbo: u64,
    flagged_prints_starting_bbo_divergence: u64,
    updates_with_bbo_divergence: u64,
    updates_with_missing_bid_difference: u64,
    updates_with_missing_ask_difference: u64,
    max_bid_price_difference_bps: f64,
    max_ask_price_difference_bps: f64,
    examples: Vec<Example>,
}

impl BookComparison {
    fn observe(
        &mut self,
        update: &MarketDataUpdate,
        flagged: bool,
        before_filtered: Bbo,
        before_unfiltered: Bbo,
        filtered: Bbo,
        unfiltered: Bbo,
    ) {
        if flagged && before_unfiltered != unfiltered {
            self.flagged_prints_changing_unfiltered_bbo += 1;
        }
        if filtered != unfiltered {
            self.updates_with_bbo_divergence += 1;
            if filtered.bid.is_some() != unfiltered.bid.is_some() {
                self.updates_with_missing_bid_difference += 1;
            }
            if filtered.ask.is_some() != unfiltered.ask.is_some() {
                self.updates_with_missing_ask_difference += 1;
            }
            self.max_bid_price_difference_bps = self
                .max_bid_price_difference_bps
                .max(price_difference_bps(filtered.bid, unfiltered.bid));
            self.max_ask_price_difference_bps = self
                .max_ask_price_difference_bps
                .max(price_difference_bps(filtered.ask, unfiltered.ask));
        }
        if flagged
            && self.examples.len() < EXAMPLE_LIMIT
            && let MarketDataUpdatePayload::PublicTrade(PublicTradeUpdate::Bybit(trade)) =
                &update.payload
        {
            self.examples.push(Example {
                timestamp_ns: update.timestamp(),
                trade_side: trade.trade_update.side,
                trade_price: trade.trade_update.price,
                trade_size: trade.trade_update.size,
                block_trade: trade.block_trade,
                rpi: trade.rpi,
                filtered_bbo: filtered,
                unfiltered_bbo: unfiltered,
            });
        }
        if flagged && before_filtered == before_unfiltered && filtered != unfiltered {
            self.flagged_prints_starting_bbo_divergence += 1;
        }
    }
}

fn price_difference_bps(filtered: Option<Level>, unfiltered: Option<Level>) -> f64 {
    match (filtered, unfiltered) {
        (Some(a), Some(b)) if a.price > 0.0 => ((b.price / a.price) - 1.0).abs() * 10_000.0,
        _ => 0.0,
    }
}

#[derive(Serialize)]
struct Summary {
    instrument: String,
    date: String,
    first_update_ns: Timestamp,
    last_update_ns: Timestamp,
    max_update_gap_ns: Timestamp,
    updates: u64,
    trades: u64,
    block_trade: FlagCounts,
    rpi: FlagCounts,
    both_flags_true: u64,
    block_book_comparison: BookComparison,
    rpi_book_comparison: BookComparison,
}

fn bbo(engine: &MarketDataEngine, instrument: &InstrumentId) -> Result<Bbo> {
    engine
        .feeds
        .get(instrument)
        .map(Bbo::from_feed)
        .ok_or_else(|| anyhow!("missing feed {instrument}"))
}

fn run(args: Args) -> Result<Summary> {
    let (start_ns, end_ns) = args.timestamps()?;
    let reader = HistoricalMarketDataReader::new(Some(args.market_data_root.clone()))?;
    let replay = HistoricalReplayRun::new(reader, [args.instrument.clone()], start_ns, end_ns)?;
    let registry = SignalRegistry::new();
    let mut filtered =
        MarketDataEngine::from_signal_configs(&[], vec![args.instrument.clone()], &registry)?;
    let mut block_unfiltered =
        MarketDataEngine::from_signal_configs(&[], vec![args.instrument.clone()], &registry)?;
    let mut rpi_unfiltered =
        MarketDataEngine::from_signal_configs(&[], vec![args.instrument.clone()], &registry)?;
    let mut summary = Summary {
        instrument: args.instrument.to_string(),
        date: args.date.to_string(),
        first_update_ns: 0,
        last_update_ns: 0,
        max_update_gap_ns: 0,
        updates: 0,
        trades: 0,
        block_trade: FlagCounts::default(),
        rpi: FlagCounts::default(),
        both_flags_true: 0,
        block_book_comparison: BookComparison::default(),
        rpi_book_comparison: BookComparison::default(),
    };

    for packet in replay.load_packet_stream()? {
        for update in packet.into_updates() {
            let timestamp = update.timestamp();
            let in_day = timestamp >= start_ns && timestamp < end_ns;
            let mut block_update = update.clone();
            let mut rpi_update = update.clone();
            let (block_flagged, rpi_flagged) =
                if let MarketDataUpdatePayload::PublicTrade(PublicTradeUpdate::Bybit(trade)) =
                    &update.payload
                {
                    if in_day {
                        summary.trades += 1;
                        summary.block_trade.observe(trade.block_trade);
                        summary.rpi.observe(trade.rpi);
                        if trade.block_trade == Some(true) && trade.rpi == Some(true) {
                            summary.both_flags_true += 1;
                        }
                    }
                    (trade.block_trade == Some(true), trade.rpi == Some(true))
                } else {
                    (false, false)
                };
            if let MarketDataUpdatePayload::PublicTrade(PublicTradeUpdate::Bybit(trade)) =
                &mut block_update.payload
            {
                trade.block_trade = Some(false);
            }
            if let MarketDataUpdatePayload::PublicTrade(PublicTradeUpdate::Bybit(trade)) =
                &mut rpi_update.payload
            {
                trade.rpi = Some(false);
            }
            let before_filtered = bbo(&filtered, &args.instrument)?;
            let before_block_unfiltered = bbo(&block_unfiltered, &args.instrument)?;
            let before_rpi_unfiltered = bbo(&rpi_unfiltered, &args.instrument)?;
            filtered.on_update(update.clone());
            block_unfiltered.on_update(block_update);
            rpi_unfiltered.on_update(rpi_update);
            if in_day {
                if summary.updates == 0 {
                    summary.first_update_ns = timestamp;
                } else {
                    summary.max_update_gap_ns = summary
                        .max_update_gap_ns
                        .max(timestamp.saturating_sub(summary.last_update_ns));
                }
                summary.last_update_ns = timestamp;
                summary.updates += 1;
                let filtered_bbo = bbo(&filtered, &args.instrument)?;
                summary.block_book_comparison.observe(
                    &update,
                    block_flagged,
                    before_filtered,
                    before_block_unfiltered,
                    filtered_bbo,
                    bbo(&block_unfiltered, &args.instrument)?,
                );
                summary.rpi_book_comparison.observe(
                    &update,
                    rpi_flagged,
                    before_filtered,
                    before_rpi_unfiltered,
                    filtered_bbo,
                    bbo(&rpi_unfiltered, &args.instrument)?,
                );
            }
        }
        filtered.on_before_end_of_packet();
        filtered.on_after_packet();
        block_unfiltered.on_before_end_of_packet();
        block_unfiltered.on_after_packet();
        rpi_unfiltered.on_before_end_of_packet();
        rpi_unfiltered.on_after_packet();
    }
    if summary.updates == 0 {
        bail!(
            "no Bybit updates for {} on {} under {}",
            args.instrument,
            args.date,
            args.market_data_root.display()
        );
    }
    Ok(summary)
}

fn main() -> Result<()> {
    let args = Args::parse(env::args().skip(1))?;
    println!("{}", serde_json::to_string_pretty(&run(args)?)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use monte_feed::{BookSnapshot, BybitTradeUpdate, FeedBookLevel, TradeUpdate};

    #[test]
    fn counts_missing_flags_separately() {
        let mut counts = FlagCounts::default();
        for flag in [Some(true), Some(false), None] {
            counts.observe(flag);
        }
        assert_eq!((counts.yes, counts.no, counts.missing), (1, 1, 1));
    }

    #[test]
    fn bbo_difference_uses_filtered_price_as_reference() {
        let filtered = Some(Level {
            price: 100.0,
            quantity: 1.0,
        });
        let unfiltered = Some(Level {
            price: 99.0,
            quantity: 1.0,
        });
        assert!((price_difference_bps(filtered, unfiltered) - 100.0).abs() < 1e-9);
        assert_eq!(price_difference_bps(filtered, None), 0.0);
    }

    #[test]
    fn requires_bybit_instrument() {
        assert!(
            Args::parse(
                ["--instrument", "OKX.BTCUSDT", "--date", "2026-12-04"]
                    .map(str::to_owned)
                    .into_iter()
            )
            .is_err()
        );
    }

    fn assert_flagged_print_changes_only_the_unfiltered_book(
        block_trade: Option<bool>,
        rpi: Option<bool>,
    ) {
        let instrument = InstrumentId::from("BYBIT.BTCUSDT");
        let registry = SignalRegistry::new();
        let mut filtered =
            MarketDataEngine::from_signal_configs(&[], vec![instrument.clone()], &registry)
                .unwrap();
        let mut unfiltered =
            MarketDataEngine::from_signal_configs(&[], vec![instrument.clone()], &registry)
                .unwrap();
        let snapshot = MarketDataUpdate::book_snapshot(BookSnapshot::new(
            1,
            instrument.clone(),
            [FeedBookLevel::aggregate(100.0, 1.0)],
            [
                FeedBookLevel::aggregate(101.0, 1.0),
                FeedBookLevel::aggregate(102.0, 1.0),
            ],
        ));
        filtered.on_update(snapshot.clone());
        unfiltered.on_update(snapshot);
        let trade = MarketDataUpdate::public_trade_update(
            instrument.clone(),
            PublicTradeUpdate::Bybit(BybitTradeUpdate {
                trade_update: TradeUpdate::new(2, Side::Buy, 101.0, 1.0),
                block_trade,
                rpi,
            }),
        );
        let mut legacy_trade = trade.clone();
        if let MarketDataUpdatePayload::PublicTrade(PublicTradeUpdate::Bybit(value)) =
            &mut legacy_trade.payload
        {
            value.block_trade = Some(false);
            value.rpi = Some(false);
        }
        filtered.on_update(trade.clone());
        unfiltered.on_update(legacy_trade);
        let filtered_bbo = bbo(&filtered, &instrument).unwrap();
        let unfiltered_bbo = bbo(&unfiltered, &instrument).unwrap();
        assert_eq!(filtered_bbo.ask.unwrap().price, 101.0);
        assert_eq!(unfiltered_bbo.ask.unwrap().price, 102.0);
        let mut comparison = BookComparison::default();
        comparison.observe(
            &trade,
            true,
            Bbo {
                bid: filtered_bbo.bid,
                ask: Some(Level {
                    price: 101.0,
                    quantity: 1.0,
                }),
            },
            Bbo {
                bid: unfiltered_bbo.bid,
                ask: Some(Level {
                    price: 101.0,
                    quantity: 1.0,
                }),
            },
            filtered_bbo,
            unfiltered_bbo,
        );
        assert_eq!(comparison.flagged_prints_starting_bbo_divergence, 1);
        assert_eq!(comparison.examples.len(), 1);
    }

    #[test]
    fn block_print_changes_only_the_unfiltered_book() {
        assert_flagged_print_changes_only_the_unfiltered_book(Some(true), Some(false));
    }

    #[test]
    fn rpi_print_changes_only_the_unfiltered_book() {
        assert_flagged_print_changes_only_the_unfiltered_book(Some(false), Some(true));
    }
}
