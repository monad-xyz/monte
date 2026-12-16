//! Recording a Based diff-depth book, reusing [`crate::binance::book_sync::BookSync`]
//! and [`crate::local_book::LocalBook`].

use crate::binance::depth_snapshot::{self, DepthSnapshot, FIRST_RETRY_DELAY, MAX_RETRY_DELAY};
use super::{
    BasedEvent, BasedPayload, BookStream, CategoryApp, VENUE, WsDepth, levels_from_ws,
};
use crate::binance::book_sync::{
    BookSync, DepthDiff, DepthSequencing, DiffOutcome, SnapshotRejection,
};
use crate::level_events::{Level, LevelChange};
use crate::local_book::LocalBook;
use crate::recorder_common::{next_image_ns, now_timestamp_ns, timestamp_ms_to_ns};
use anyhow::Result;
use monte_core::Side;
use monte_venues::based::Category;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::{Duration, Instant};

pub(super) const TICK: Duration = Duration::from_millis(100);

pub(super) struct DiffBook {
    sync: BookSync<BasedEvent>,
    book: LocalBook,
    fetch_in_flight: bool,
    retry_at: Option<Instant>,
    retry_delay: Duration,
    next_image_ns: Option<i64>,
    last_book_received_ns: Option<i64>,
}

impl DiffBook {
    pub(super) fn for_stream(stream: BookStream, category: Category) -> Option<Self> {
        let sequencing = match category {
            Category::Spot => DepthSequencing::Spot,
            Category::Perp => DepthSequencing::Usdm,
        };
        (stream == BookStream::Diff).then(|| Self {
            sync: BookSync::new(sequencing),
            book: LocalBook::default(),
            fetch_in_flight: false,
            retry_at: None,
            retry_delay: FIRST_RETRY_DELAY,
            next_image_ns: None,
            last_book_received_ns: None,
        })
    }

    fn schedule_retry(&mut self, now: Instant) {
        self.retry_at = Some(now + self.retry_delay);
        self.retry_delay = (self.retry_delay * 2).min(MAX_RETRY_DELAY);
    }
}

pub(super) struct SnapshotResult {
    pub(super) symbol: String,
    pub(super) snapshot: Result<DepthSnapshot>,
}

pub(super) struct SnapshotFetcher {
    http: reqwest::Client,
    base_url: String,
    category: Category,
    limit: u16,
    results: UnboundedSender<SnapshotResult>,
}

impl SnapshotFetcher {
    pub(super) fn new(
        http: reqwest::Client,
        base_url: String,
        category: Category,
        limit: u16,
        results: UnboundedSender<SnapshotResult>,
    ) -> Self {
        Self {
            http,
            base_url,
            category,
            limit,
            results,
        }
    }

    fn spawn(&self, symbol: String) {
        let http = self.http.clone();
        let base_url = self.base_url.clone();
        let category = self.category;
        let limit = self.limit;
        let results = self.results.clone();
        tokio::spawn(async move {
            let snapshot = depth_snapshot::fetch_for_venue(
                &http,
                VENUE,
                &base_url,
                category == Category::Perp,
                &symbol,
                limit,
            )
            .await;
            let _ = results.send(SnapshotResult { symbol, snapshot });
        });
    }
}

impl CategoryApp {
    pub(super) fn handle_depth_diff(
        &mut self,
        symbol: String,
        data: WsDepth<'_>,
        received_timestamp_ns: i64,
    ) -> Result<()> {
        let category = self.category;
        let (Some(market), Some(diff_book)) = (
            self.markets.get_mut(&symbol),
            self.diff_books.get_mut(&symbol),
        ) else {
            return Ok(());
        };
        let (Some(first_update_id), Some(final_update_id)) = (data.update_id, data.final_update_id)
        else {
            anyhow::bail!("{VENUE} {symbol} diff is missing U or u");
        };
        let event_timestamp_ns = data
            .event_time_ms
            .map(|value| timestamp_ms_to_ns(VENUE, value))
            .transpose()?;
        let timestamp_ns = data
            .transaction_time_ms
            .map(|value| timestamp_ms_to_ns(VENUE, value))
            .transpose()?
            .or(event_timestamp_ns)
            .unwrap_or(received_timestamp_ns);
        let changes = level_changes(
            levels_from_ws(data.bids, "diff bid")?,
            levels_from_ws(data.asks, "diff ask")?,
        );
        let event = BasedEvent {
            timestamp_ns,
            event_timestamp_ns,
            received_timestamp_ns,
            category,
            symbol: symbol.clone(),
            source_sequence: Some(final_update_id),
            first_update_id: Some(first_update_id),
            previous_final_update_id: data.previous_final_update_id,
            payload: BasedPayload::L2Update { changes },
        };
        let request_snapshot = match diff_book.sync.handle_diff(DepthDiff {
            first_update_id,
            final_update_id,
            previous_final_update_id: data.previous_final_update_id,
            value: event,
        }) {
            DiffOutcome::Apply(event) => {
                let sequence_number = market.publish(&event);
                diff_book.last_book_received_ns = Some(event.received_timestamp_ns);
                apply_changes(&mut diff_book.book, &event);
                market.archive(event, sequence_number)?;
                false
            }
            DiffOutcome::Skip => false,
            DiffOutcome::Buffered { request_snapshot } => request_snapshot,
            DiffOutcome::Gap { request_snapshot } => {
                eprintln!(
                    "{VENUE} {} {symbol} lost a book diff before U={first_update_id}; \
                     clearing the book until a snapshot bridges it",
                    category.as_str()
                );
                diff_book.book.clear();
                diff_book.next_image_ns = None;
                diff_book.last_book_received_ns = None;
                market.append_event(snapshot_event(
                    category,
                    &symbol,
                    received_timestamp_ns,
                    None,
                    None,
                    Vec::new(),
                    Vec::new(),
                ))?;
                request_snapshot
            }
        };
        if request_snapshot && !diff_book.fetch_in_flight {
            diff_book.fetch_in_flight = true;
            diff_book.retry_at = None;
            self.fetcher.spawn(symbol);
        }
        Ok(())
    }

    pub(super) fn handle_depth_snapshot(&mut self, result: SnapshotResult) -> Result<()> {
        let category = self.category;
        let SnapshotResult { symbol, snapshot } = result;
        let (Some(market), Some(diff_book)) = (
            self.markets.get_mut(&symbol),
            self.diff_books.get_mut(&symbol),
        ) else {
            return Ok(());
        };
        diff_book.fetch_in_flight = false;
        let snapshot = match snapshot {
            Ok(snapshot) => snapshot,
            Err(error) => {
                eprintln!("{error:#}; retrying");
                diff_book.schedule_retry(Instant::now());
                return Ok(());
            }
        };
        let replay = match diff_book.sync.accept_snapshot(snapshot.last_update_id) {
            Ok(replay) => replay,
            Err(SnapshotRejection::NotAwaited) => return Ok(()),
            Err(SnapshotRejection::DoesNotBridge {
                last_update_id,
                diff,
            }) => {
                eprintln!(
                    "{VENUE} {} {symbol} snapshot lastUpdateId={last_update_id} does not \
                     bridge buffered diff {diff}; fetching another",
                    category.as_str()
                );
                diff_book.schedule_retry(Instant::now());
                return Ok(());
            }
        };
        diff_book.retry_delay = FIRST_RETRY_DELAY;
        diff_book.retry_at = None;
        let accepted_ns = now_timestamp_ns()?;
        diff_book.book.reset(&snapshot.bids, &snapshot.asks);
        let event_timestamp_ns = snapshot
            .event_time_ms
            .map(|value| timestamp_ms_to_ns(VENUE, value))
            .transpose()?;
        let timestamp_ns = snapshot
            .transaction_time_ms
            .map(|value| timestamp_ms_to_ns(VENUE, value))
            .transpose()?
            .or(event_timestamp_ns);
        let mut event = snapshot_event(
            category,
            &symbol,
            accepted_ns,
            Some(snapshot.last_update_id),
            timestamp_ns,
            snapshot.bids,
            snapshot.asks,
        );
        event.event_timestamp_ns = event_timestamp_ns;
        market.append_event(event)?;
        let replayed = replay.len();
        for mut event in replay {
            event.received_timestamp_ns = accepted_ns;
            let sequence_number = market.publish(&event);
            apply_changes(&mut diff_book.book, &event);
            market.archive(event, sequence_number)?;
        }
        diff_book.last_book_received_ns = Some(accepted_ns);
        diff_book.next_image_ns = Some(next_image_ns(accepted_ns));
        eprintln!(
            "{VENUE} {} {symbol} book in sync at lastUpdateId={} ({replayed} buffered diffs \
             replayed)",
            category.as_str(),
            snapshot.last_update_id
        );
        Ok(())
    }

    pub(super) fn retry_due_snapshots(&mut self, now: Instant) {
        for (symbol, diff_book) in &mut self.diff_books {
            if !self.markets.contains_key(symbol) {
                continue;
            }
            if diff_book.sync.awaiting_snapshot()
                && !diff_book.fetch_in_flight
                && diff_book.retry_at.is_some_and(|at| at <= now)
            {
                diff_book.fetch_in_flight = true;
                diff_book.retry_at = None;
                self.fetcher.spawn(symbol.clone());
            }
        }
    }

    pub(super) fn write_due_images(&mut self, now_ns: i64) -> Result<()> {
        let category = self.category;
        for (symbol, diff_book) in &mut self.diff_books {
            let Some(market) = self.markets.get_mut(symbol) else {
                continue;
            };
            let (Some(due_ns), Some(last_update_id), Some(last_received_ns)) = (
                diff_book.next_image_ns,
                diff_book.sync.last_update_id(),
                diff_book.last_book_received_ns,
            ) else {
                continue;
            };
            if now_ns < due_ns {
                continue;
            }
            let (bids, asks) = diff_book.book.image();
            diff_book.next_image_ns = Some(next_image_ns(now_ns));
            market.append_minute_image(
                snapshot_event(
                    category,
                    symbol,
                    now_ns,
                    Some(last_update_id),
                    None,
                    bids,
                    asks,
                ),
                last_received_ns,
            )?;
        }
        Ok(())
    }
}

fn snapshot_event(
    category: Category,
    symbol: &str,
    received_timestamp_ns: i64,
    last_update_id: Option<i64>,
    timestamp_ns: Option<i64>,
    bids: Vec<Level>,
    asks: Vec<Level>,
) -> BasedEvent {
    BasedEvent {
        timestamp_ns: timestamp_ns.unwrap_or(received_timestamp_ns),
        event_timestamp_ns: None,
        received_timestamp_ns,
        category,
        symbol: symbol.to_string(),
        source_sequence: last_update_id,
        first_update_id: None,
        previous_final_update_id: None,
        payload: BasedPayload::Snapshot { bids, asks },
    }
}

fn level_changes(bids: Vec<Level>, asks: Vec<Level>) -> Vec<LevelChange> {
    let mut changes = Vec::with_capacity(bids.len() + asks.len());
    for level in bids {
        changes.push(LevelChange {
            side: Side::Buy,
            price: level.price,
            size: level.size,
        });
    }
    for level in asks {
        changes.push(LevelChange {
            side: Side::Sell,
            price: level.price,
            size: level.size,
        });
    }
    changes
}

fn apply_changes(book: &mut LocalBook, event: &BasedEvent) {
    if let BasedPayload::L2Update { changes } = &event.payload {
        book.apply(changes);
    }
}
