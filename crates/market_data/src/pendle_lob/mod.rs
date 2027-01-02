//! Pendle Limit Order Book (`PENDLELOB`) Socket.IO market data recorder.
//!
//! Connects to Pendle's Engine.IO v4 / Socket.IO v4 WebSocket
//! (`wss://api-v2.pendle.finance/socket.io/?EIO=4&transport=websocket`,
//! namespace `/pendle-v2`) with one connection per market, because Pendle's
//! `"order-book"` payload omits market identifiers.
//!
//! A market has one book, in which makers quote an implied yield. The recorder
//! archives each book message, and each on-chain fill, in Pendle's own fields
//! under `pendlelob/events/<chain_id>_<market_address>/`. It publishes them
//! live as a book and trades in implied yield, exactly as replay reads them
//! back from the archive (see [`yield_book`]).

mod archive;
pub(crate) mod config;
pub(crate) mod fills;
mod parse;
mod ws;
pub(crate) mod yield_book;

#[cfg(test)]
mod tests;

use crate::background_avro_writer::BackgroundAvroWriter;
use crate::level_events::{ArchivedTradeSide, LevelPayload, full_level_updates};
use crate::live_publish::{
    BestEffortNatsPublisher, LiveBatcher, LiveEnvelopeHeader, LiveMarketDataUpdate,
    new_publisher_session_id,
};
use crate::recorder_common::{ShutdownSignal, now_timestamp_ns};
use crate::recorder_websocket::drain_ready_frames;
use crate::rotating_writer::{RotatingAvroWriter, RotatingWriterSpec};
use anyhow::{Context, Result, bail};
use apache_avro::{Codec, Schema};
use archive::{Payload, RowHeader};
use config::{Config, InstrumentConfig};
use dotenvy::dotenv;
use futures_util::{Stream, StreamExt, stream};
use monte_venues::pendle_lob::VENUE;
use parse::{BookEntry, WireFrame, namespace_connect_packet, parse_wire_frame, subscribe_packet};
use std::path::PathBuf;
use tokio::time::{Duration, Instant, interval, sleep_until};
use ws::{AnyConnection, HANDSHAKE_TIMEOUT, HandshakeState, MarketConnection};
use yield_book::{FillAmounts, YieldBook};

pub async fn run_from_env() -> Result<()> {
    dotenv().ok();

    let config = Config::from_env().await?;
    crate::archive_lock::claim(&config.data_dir)?;
    let schema = Box::leak(Box::new(
        Schema::parse_str(include_str!("../../schemas/pendle_lob_event.avsc"))
            .context("failed to parse PENDLELOB Avro schema")?,
    ));
    let publisher = BestEffortNatsPublisher::from_env("pendle-lob-market-data-writer");
    App::from_config(config, schema, publisher)?.run().await
}

struct InstrumentRuntime {
    config: InstrumentConfig,
    live: LiveBatcher,
    writer: BackgroundAvroWriter,
    receive_floor_ns: i64,
}

impl InstrumentRuntime {
    /// Archive one event and add it to the live stream. Its receive time is
    /// raised to `min_received_ns`, and to the previous row's, so rows stay in
    /// order and never land in a finalized segment. `event_ns` is the event's
    /// own time, if it has one.
    fn record(
        &mut self,
        received_ns: i64,
        min_received_ns: i64,
        event_ns: Option<i64>,
        payload: Payload,
    ) -> Result<()> {
        let received_ns = received_ns.max(min_received_ns).max(self.receive_floor_ns);
        self.receive_floor_ns = received_ns;
        let event_ns = event_ns.unwrap_or(received_ns);
        let updates = live_updates(
            &self.config.yield_book,
            self.live.instrument_id(),
            &payload,
            event_ns,
            received_ns,
        )?;
        let header = RowHeader {
            sequence_number: self.live.add(event_ns, received_ns, None, updates),
            timestamp_ns: event_ns,
            received_ns,
            symbol: self.config.instrument_symbol.clone(),
            precision_decimal: self.config.precision_decimal,
        };
        self.writer
            .hold_with(received_ns, move || archive::row(header, payload));
        Ok(())
    }

    /// Publish what was added, then let the writer have its rows.
    fn flush(&mut self) -> Result<()> {
        self.live.flush();
        // Replay makes one packet of the rows with one receive time. The next
        // row belongs to another envelope, so it must not share this one's.
        self.receive_floor_ns = self.receive_floor_ns.saturating_add(1);
        self.writer.release()
    }
}

/// The updates replay reads back from the same archive row.
fn live_updates(
    yield_book: &YieldBook,
    instrument: &monte_core::InstrumentId,
    payload: &Payload,
    event_ns: i64,
    received_ns: i64,
) -> Result<Vec<LiveMarketDataUpdate>> {
    fn entries(side: &Option<Vec<BookEntry>>) -> impl Iterator<Item = (Option<f64>, &str)> {
        side.iter()
            .flatten()
            .map(|entry| (entry.implied_apy, entry.py_size.as_str()))
    }
    match payload {
        Payload::Book(book) => Ok(LevelPayload::<()>::Snapshot {
            bids: yield_book.bids(entries(&book.long_yield_entries)),
            asks: yield_book.asks(entries(&book.short_yield_entries)),
        }
        .live_updates(ArchivedTradeSide::Aggressor)),
        Payload::Fill { fill, py_index } => {
            let amounts = FillAmounts {
                order_type: fill.order_type,
                token: &fill.token,
                net_input_from_maker: &fill.net_input_from_maker,
                net_output_to_maker: &fill.net_output_to_maker,
                notional_volume: &fill.notional_volume,
                py_index,
            };
            let Some(trade) = yield_book.trade(&amounts, event_ns) else {
                return Ok(Vec::new());
            };
            // One envelope can hold fills of several blocks, so each trade
            // carries its own block time.
            full_level_updates(
                instrument,
                &LevelPayload::<()>::Trade {
                    side: trade.side,
                    price: trade.implied_yield,
                    size: trade.size,
                    trade_id: String::new(),
                    extra: (),
                },
                event_ns,
                received_ns,
            )
        }
    }
}

fn new_background(
    schema: &'static Schema,
    codec: Codec,
    data_dir: PathBuf,
    instrument: &InstrumentConfig,
    recording_start_ns: i64,
    segment_duration: Option<Duration>,
) -> Result<BackgroundAvroWriter> {
    let writer = RotatingAvroWriter::new(RotatingWriterSpec {
        schema,
        codec,
        dataset_dir: data_dir.join("events"),
        market_dir: instrument.market_dir.clone(),
        metadata: vec![
            ("exchange".to_owned(), VENUE.to_owned()),
            ("stream".to_owned(), "events".to_owned()),
            ("symbol".to_owned(), instrument.instrument_symbol.clone()),
            (
                "market_definition".to_owned(),
                instrument.definition_json.clone(),
            ),
        ],
        recording_start_ns,
        segment_duration,
        label: VENUE,
    });
    BackgroundAvroWriter::spawn(
        VENUE,
        format!("pendlelob-avro-{}", instrument.instrument_symbol),
        writer,
    )
}

struct App {
    config: Config,
    instruments: Vec<InstrumentRuntime>,
    /// Lower bound enforced on every dispatched snapshot/fill timestamp so a
    /// fill delayed across a segment rotation tick can never reopen a finalized
    /// Avro segment.
    last_rotation_ns: i64,
}

impl App {
    fn from_config(
        config: Config,
        schema: &'static Schema,
        publisher: BestEffortNatsPublisher,
    ) -> Result<Self> {
        let recording_start_ns = now_timestamp_ns()?;
        let session_id = new_publisher_session_id("pendlelob");
        let instruments = config
            .instruments
            .iter()
            .map(|inst| {
                Ok(InstrumentRuntime {
                    config: inst.clone(),
                    live: LiveBatcher::new(
                        publisher.clone(),
                        LiveEnvelopeHeader::for_market(
                            VENUE,
                            &inst.instrument_symbol,
                            Some("spot"),
                            &session_id,
                        ),
                    ),
                    writer: new_background(
                        schema,
                        config.avro_codec.codec(),
                        config.data_dir.clone(),
                        inst,
                        recording_start_ns,
                        config.segment_duration,
                    )?,
                    receive_floor_ns: 0,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            config,
            instruments,
            last_rotation_ns: recording_start_ns,
        })
    }

    async fn run(mut self) -> Result<()> {
        let result = self.run_loop().await;
        let flush_result = self.flush_all();
        let close_result = self.close_writers();
        result.and(flush_result).and(close_result)
    }

    async fn run_loop(&mut self) -> Result<()> {
        let mut shutdown = ShutdownSignal::new()?;
        let mut opening = self.open_connections(now_timestamp_ns()?).fuse();
        let mut connections = Vec::new();
        let mut fill_rx = fills::spawn_fill_watchers(self.config.fill_chains.clone());
        let stop_at = self
            .config
            .run_seconds
            .map(|duration| Instant::now() + duration);
        let mut rotate_tick = interval(Duration::from_secs(1));
        rotate_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut poll_start = 0usize;

        loop {
            tokio::select! {
                _ = rotate_tick.tick() => {
                    let now_ns = now_timestamp_ns()?;
                    // A matured market goes quiet for good. Keep the others.
                    connections.retain(|conn: &MarketConnection| !self.matured(conn.target, now_ns));
                    check_liveness(&connections)?;
                    self.close_expired_writers(now_ns)?;
                }
                _ = shutdown.recv() => break,
                _ = async {
                    if let Some(stop_at) = stop_at {
                        sleep_until(stop_at).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => break,
                fill_msg = async {
                    match fill_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let batch = fill_msg
                        .ok_or_else(|| anyhow::anyhow!("{VENUE} on-chain fill watcher stopped unexpectedly"))??;
                    let min_received_ns = self.last_rotation_ns;
                    for item in batch {
                        self.instruments[item.target_index].record(
                            item.received_ns,
                            min_received_ns,
                            Some(item.block_ns),
                            Payload::Fill {
                                fill: item.fill,
                                py_index: item.py_index,
                            },
                        )?;
                    }
                    self.flush_all()?;
                }
                // Service completed rooms while other upgrades are in flight.
                Some(result) = opening.next() => connections.push(result?),
                (conn_idx, first_msg) = AnyConnection {
                    connections: &mut connections,
                    start: poll_start,
                } => {
                    if self.matured(connections[conn_idx].target, now_timestamp_ns()?) {
                        connections.remove(conn_idx);
                        continue;
                    }
                    poll_start = (conn_idx + 1) % connections.len();
                    let conn = &mut connections[conn_idx];
                    conn.last_inbound = Instant::now();
                    // Bound the whole batch, including WebSocket pongs inside
                    // drain_ready_frames and Socket.IO writes after the drain.
                    let deadline = match conn.state {
                        HandshakeState::Subscribed { .. } => conn.last_inbound + HANDSHAKE_TIMEOUT,
                        _ => conn.connected_at + HANDSHAKE_TIMEOUT,
                    };
                    tokio::time::timeout_at(deadline, async {
                        let mut outbound: Vec<String> = Vec::new();
                        let label = conn.label.clone();
                        let room = conn.room.clone();
                        let min_received_ns = self.last_rotation_ns;
                        let instrument = &mut self.instruments[conn.target];
                        let mut state = conn.state;
                        let mut silence_update: Option<(u64, u64)> = None;

                        drain_ready_frames(
                            &mut conn.ws,
                            &conn.clock,
                            first_msg,
                            VENUE,
                            |text, received_ns| {
                                handle_text(
                                    &label,
                                    &room,
                                    instrument,
                                    &mut state,
                                    conn.last_inbound,
                                    min_received_ns,
                                    &mut silence_update,
                                    &mut outbound,
                                    text,
                                    received_ns,
                                )
                            },
                        )
                        .await?;

                        conn.state = state;
                        if let Some((ping_interval_ms, ping_timeout_ms)) = silence_update {
                            conn.update_silence_from_open(ping_interval_ms, ping_timeout_ms);
                        }
                        instrument.flush()?;
                        for reply in outbound {
                            conn.send_text(reply).await?;
                        }
                        Ok::<_, anyhow::Error>(())
                    }).await.with_context(|| format!("{VENUE} ({}) control write timed out", conn.label))??;
                }
            }
        }
        Ok(())
    }

    fn matured(&self, target: usize, now_ns: i64) -> bool {
        self.instruments[target].config.expiry_ns <= now_ns
    }

    fn open_connections(
        &self,
        now_ns: i64,
    ) -> impl Stream<Item = Result<MarketConnection>> + use<> {
        let mut rooms = Vec::new();
        for (target, inst) in self.instruments.iter().enumerate() {
            let market = &inst.config;
            if self.matured(target, now_ns) {
                eprintln!(
                    "{VENUE} {}: matured, not recording its book",
                    market.instrument_symbol
                );
                continue;
            }
            let label = format!(
                "{}:{}:p{}",
                market.chain_id, market.market_address, market.precision_decimal
            );
            rooms.push((label, market.room.clone(), target));
        }
        const MAX_CONNECTING: usize = 16;
        let ws_url = self.config.ws_url.clone();
        let silence_limit = self.config.silence_limit;
        stream::iter(rooms)
            .map(move |(label, room, target)| {
                let url = ws_url.clone();
                async move { ws::connect(&url, label, room, target, silence_limit).await }
            })
            .buffer_unordered(MAX_CONNECTING)
    }

    fn flush_all(&mut self) -> Result<()> {
        for inst in &mut self.instruments {
            inst.flush()?;
        }
        Ok(())
    }

    fn close_expired_writers(&mut self, now_ns: i64) -> Result<()> {
        self.last_rotation_ns = self.last_rotation_ns.max(now_ns);
        for inst in &mut self.instruments {
            inst.writer.close_expired(now_ns)?;
        }
        Ok(())
    }

    fn close_writers(&mut self) -> Result<()> {
        let mut first_error = None;
        for inst in &mut self.instruments {
            if let Err(err) = inst.writer.close()
                && first_error.is_none()
            {
                first_error = Some(err);
            }
        }
        if let Some(err) = first_error {
            return Err(err);
        }
        Ok(())
    }
}

fn check_liveness(connections: &[MarketConnection]) -> Result<()> {
    for conn in connections {
        if let HandshakeState::Subscribed { last_book } = conn.state {
            if last_book.elapsed() > conn.max_silence {
                bail!(
                    "{VENUE} ({}) no order-book snapshot for {:?}",
                    conn.label,
                    last_book.elapsed()
                );
            }
        } else if conn.connected_at.elapsed() > HANDSHAKE_TIMEOUT {
            bail!(
                "{VENUE} ({}) Socket.IO handshake did not complete within {}s",
                conn.label,
                HANDSHAKE_TIMEOUT.as_secs()
            );
        }
        if conn.last_inbound.elapsed() > conn.silence_limit {
            bail!(
                "{VENUE} ({}) Socket.IO silent for {}s",
                conn.label,
                conn.silence_limit.as_secs()
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_text(
    label: &str,
    room: &str,
    instrument: &mut InstrumentRuntime,
    state: &mut HandshakeState,
    inbound: Instant,
    min_received_ns: i64,
    silence_update: &mut Option<(u64, u64)>,
    outbound: &mut Vec<String>,
    text: &str,
    received_ns: i64,
) -> Result<()> {
    match parse_wire_frame(text)? {
        WireFrame::Open {
            ping_interval_ms,
            ping_timeout_ms,
        } => {
            *silence_update = Some((ping_interval_ms, ping_timeout_ms));
            if *state == HandshakeState::WaitingOpen {
                *state = HandshakeState::WaitingNamespace;
                outbound.push(namespace_connect_packet());
            }
        }
        WireFrame::NamespaceConnected => {
            if *state == HandshakeState::WaitingNamespace {
                *state = HandshakeState::Subscribed { last_book: inbound };
                outbound.push(subscribe_packet(room));
            }
        }
        WireFrame::Ping => {
            outbound.push("3".to_owned());
        }
        WireFrame::Close => {
            bail!("{VENUE} ({label}) server sent Engine.IO close");
        }
        WireFrame::NamespaceDisconnected => {
            bail!("{VENUE} ({label}) server disconnected Socket.IO namespace");
        }
        WireFrame::NamespaceError(msg) => {
            bail!("{VENUE} ({label}) Socket.IO namespace error: {msg}");
        }
        WireFrame::Ignored => {}
        WireFrame::OrderBook(book) => {
            let HandshakeState::Subscribed { last_book } = state else {
                bail!("{VENUE} ({label}) order-book before subscription");
            };
            *last_book = inbound;
            instrument.record(received_ns, min_received_ns, None, Payload::Book(book))?;
        }
    }
    Ok(())
}
