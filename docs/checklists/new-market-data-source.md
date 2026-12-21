# New Market Data Sources

- Read `docs/architecture/recording.md` first: it explains the model behind
  the rules below.
- Every recorder, and every backfill path for it, must write one segment per
  instrument and stream per UTC-aligned 15-minute window (`SEGMENT_SECONDS=900`,
  the production setting for every service). Request batching, polling
  intervals, catch-up, and restarts must not change segment boundaries: buffer
  or append until the window closes, and never let a segment span two windows.
  Only the first window of a recording or backfill may be partial. A restart
  mid-window splits a window only where data is really missing: a venue that
  can re-fetch the window (an on-chain recorder, from its newest archived book
  snapshot) resumes into its single segment, while a live-only venue ends the
  earlier segment where that run stopped and starts a new one where the restart
  began, so the gap shows in the names. Recorders finalize their open segments on SIGINT and
  SIGTERM, and on start finalize any segment a crashed run left open.
- A live-only recorder must exit with an error when any required connection
  closes (including a WebSocket Close frame), fails or times out. Multiple
  sockets may share a process if each has independent liveness checks and any
  failure stops the whole recorder. Test that closing one socket while another
  remains healthy ends the process and finalizes all open segments. Use
  separate units when independent restarts matter. See
  [Connections](../architecture/recording.md#connections).
- Order-by-order venues must also write a full book snapshot every minute,
  in their own snapshot stream (so also one segment per window), so replay can
  seed close to any start time.
- New on-chain (EVM log) venues should implement `OnchainVenue` on the shared
  on-chain recorder in `crates/market_data/src/onchain/` rather than a new
  recording loop; it already provides finality, windows, snapshots,
  resume, the spool, and the live stream.
- Avoid duplicating recorder, parser, or replay logic across venues. Reuse
  existing shared helpers (`OnchainVenue`, `SequencedObuVenue`,
  `RotatingAvroWriter`, `LiveBatcher`, `ReadyFrames`, `BackgroundAvroWriter`,
  etc.), and before opening a PR, audit the new code against existing venues
  for duplicated logic or boilerplate and refactor shared pieces into common
  helpers rather than copy-pasting.
- Do not throw away exchange timestamps. Map venue timestamps onto the common
  archive fields in `docs/reference/market-data-spec/README.md` ("Clock field
  per venue"): `receivedTimestampNs` (recorder receive time, the replay
  clock), `timestampNs` (venue matching-engine or execution time, exposed as
  `venue_timestamp_ns`), and `eventTimestampNs` (venue publish/message time,
  when reported separately from execution time). Preserve any additional
  distinct venue timestamps rather than dropping them, and update the
  clock-field table in `docs/reference/market-data-spec/README.md`.
- Check `supports_venue_time` in `crates/simulator/src/venue_time.rs`.
  Enable venue time whenever the simulator has a fill model and replay can
  supply `venue_timestamp_ns` on any stream. Document timestamp coverage,
  clock drift and delivery delays on the venue page so users can judge
  whether venue time suits their simulation.
- When a venue offers multiple feed or transport options (such as diff vs.
  snapshot depth streams, combined vs. per-symbol streams, or different
  endpoints/encodings), benchmark them to see which is faster and document the
  measurements and chosen option on the venue's page under
  `docs/venues/market-data/`.
- Every recorder must announce each finalized segment to the segment spool
  (`MARKET_DATA_SEGMENT_SPOOL`). The variable is required: resolve it with
  `avro_files::require_segment_spool` at startup so a misconfigured recorder
  fails immediately instead of recording into a tree nothing registers. A run
  that means to go unregistered, including a test, sets `none`. Rotating
  recorders get this from `avro_files::finalize_avro_file`; recorders that
  publish complete segments directly must call
  `avro_files::write_segment_spool_event`. Without it, segments stay on the
  recording host: they are never registered in the segment index
  (`market_data_segments`), never uploaded, and never shown on the Data
  Dashboard.
- No recorder reads a checked-in market config, and none may be added.
  `crates/market_data/config/` holds only `instrument-metadata.json`
  (quantity multipliers that are not 1).
- Every recorder records only its recorded instruments, from the file
  `MARKET_DATA_RECORDED_INSTRUMENTS` names (each unit's `instruments` in the
  production services config); there is no "all". The host lists the venue's
  native IDs. The venue resolves each market's definition at startup in
  `crates/venues` and names it by a checked-in rule, with tests pinning every
  existing name. Every segment carries the definition in its header
  (`market_definition`). See `docs/architecture/market-definitions.md`; the
  Hyperliquid recorder is the reference.
- Add the venue to `BASE_UNIT_VENUES` or `CONTRACT_SIZED_VENUES` in
  `crates/market_data/src/instrument_metadata.rs` (venues whose quantities are
  reported in base tokens vs. fixed-size derivative contracts, e.g. 1 contract
  = 10 MON, that need a constant multiplier); a venue in neither cannot
  replay or be consumed live. For `CONTRACT_SIZED_VENUES`, also populate
  `crates/market_data/config/instrument-metadata.json`, add a live-API fetcher
  in `src/monte/market_data/_metadata_check_sources.py`, and refuse to start
  the recorder when a recorded contract's multiplier is missing or mismatched
  (e.g. via `check_contract_multipliers`).
- Add a `SourceExchange` variant in `crates/engine/src/market_data.rs` and set
  `caps_book_depth` (whether the venue only publishes top-N levels),
  `feed_waits_for_a_snapshot`, and `trades_lead_the_book`
  from live-recording measurements (documenting `trades_lead_the_book` in
  `docs/analysis/leading-trades.md`). Sequenced diff / order-book-update (OBU)
  recorders whose feeds wait for a snapshot should emit an empty-snapshot unseed
  marker on a sequence gap so live and replay consumers hold the feed invalid
  until the resubscribe snapshot arrives; see
  `docs/architecture/feed-validity.md`.
- Add the venue's lowest-tier (VIP 0) default maker/taker fees with source and
  date (or an explicit `None`) in `crates/venues/src/fees.rs`.
- Publish the frames of one socket read as one envelope per market, as
  replay merges their rows into one packet: add each event to the market's
  `LiveBatcher`, hold its archive row with `BackgroundAvroWriter::hold_with`,
  take the rest of the read with `ReadyFrames`, and flush every market
  (publish, then release the held rows) once nothing is left. A websocket recorder that
  publishes per frame gives a live strategy one cycle per frame where replay
  gives one.
- Keep live wire parsing allocation-lean on the hot path: do not parse incoming
  market-data frames through `serde_json::Value` DOM trees. Use single-pass
  routing and typed `#[derive(Deserialize)]` structs with borrowed string
  fields (`&'a str` / `Cow<'a, str>` / `WsStr`) and allocation-free side/enum
  parsing (see `crates/market_data/src/coinbase.rs` and
  `crates/market_data/src/lighter.rs`), reserving `serde_json::Value` for
  startup, control, or error frames. Extract only what `LiveBatcher` needs
  before publishing and defer `apache_avro::types::Value` construction into
  `BackgroundAvroWriter::hold_with`.
- Every `publisher_sequence` a recorder takes must reach the live stream. A
  recorder that numbers a message and then does not publish it leaves a hole
  the strategy reads as lost messages, which holds its feed invalid; publish
  the envelope even when the message normalizes to no updates, which consumers
  parse to no packet. See `docs/architecture/feed-validity.md`.
- Every update a recorder normalizes must come off the live stream exactly as
  replay builds it. Build `MarketDataUpdate`s with the same normalizer replay
  uses and publish them with `live_updates_from_market_data_updates`, which
  sends each one whole through its serde derive; do not write per-venue JSON
  for them. A new field or variant on `MarketDataUpdate` needs a serde derive
  and, for a raw amount wider than `u64`, `crate::decimal_string`. Add a case
  for it, with every optional field set, to
  `every_update_round_trips_through_the_live_envelope`. A consumer drops an
  envelope it cannot parse, which holds its feed invalid, so a change to these
  types ships to consumers before the recorders that publish it. See the live
  stream section of `docs/architecture/market-data-correctness.md`. The one
  exception is the on-chain proposed channel, which can publish an abandoned
  proposal's updates before resyncing; keep it to the shared engine.
- Add the recorder's on-disk layout of market directories to
  `classify_partition` in `src/monte/market_data/catalog.py`. It, like
  replay, names a market from its segments' headers, then from its market
  directory's `legacy-market.json` sidecar, which exists only for segments
  recorded before their venue wrote definitions. Spool ingestion leaves
  unmapped events queued.
- Wire the recorder into deployment and UI lists:
  `src/monte/deployment/recorded_instruments.py`,
  `src/monte/deployment/services.py`, `src/monte/deployment/cpu_isolation.py`,
  and `supportedExchanges` in `data-dashboard/index.html`.
- Validate against a live recording before opening a PR: commit a short live
  fixture under `tests/fixtures/market_data/<venue>/`, run `feed_replay` on a
  few seconds of data and inspect the output to confirm it matches
  expectations:
  - book granularity: level books do not print `orders=[...]`, while
    order-by-order books do print real venue order IDs (no stray
    `aggregate:...` entries) whose quantities sum to `total`;
  - timestamps: `timestamp` is monotonic in the right unit (nanoseconds) and
    `venue_timestamp` is populated where the venue provides one;
  - book state and updates: both sides populate promptly with plausible depth
    and spreads. Investigate crosses (`best_bid > best_ask`) and locks
    (`best_bid == best_ask`). Preserve locks when the venue legitimately
    publishes them, as [Pendle LOB](../venues/market-data/pendle-lob.md) does.
    Document the exception and test that the Feed stays valid. Check that
    `qty_before`/`qty_after` match the transition and zero-quantity levels
    are removed;
  - units and trades: prices, book quantities, and `trade_size` are in the
    expected quote/base units (e.g. contract multipliers applied), and
    `trade_side` is the aggressor side (`Buy` near/at ask, `Sell` near/at bid,
    and reducing opposite-side liquidity in the same packet for combined
    trade+book feeds);
  - update types, metadata, and packets: `update_type` and `source_event_type`
    match the feed model, venue-specific fields (such as on-chain
    `block_number`/`transaction_index`/`log_index`/`transaction_hash` or
    `trade_id`/`owner`/`maker`) are populated when available, and atomic venue
    events stay grouped in one packet (`updates: N`).
  When reporting back to the user on the integration, include a few packets of
  `feed_replay` output so the normalized updates and resulting book can be
  reviewed directly. Confirm deterministic replay and book/trade invariants (no
  crossed books or unexplained locks, strictly ordered levels with bids descending
  and asks ascending, trade notional/size reconciliation), and add a
  `tests/test_<venue>_signal_sampling.py` fixture test.
- Profile the new parser and replay path before opening a PR: run a 5-minute
  `signal_sampling` job on a live recording of an active instrument on the new
  venue, invoking a representative set of standard Signals on that instrument:
  - top-of-book & imbalance: `Midpoint`, `Microprice`
    (`exclude_own_orders=True`), and `TopOfBookImbalanceFitSignal`;
  - depth walk: `PriceForNotionalFitSignal` (e.g. `max_depth_bps=25`);
  - book-change order flow: `PassiveOFIImpulse`;
  - trade flow: `TradeFlowImbalanceFitSignal` and
    `EventWeightedEMATradePriceFitSignal` (or `CumulativeTradeVolumeFitSignal`),
  sampled on a lightweight `ClockSampler` (e.g. 1s) so CSV serialization does
  not mask parser and book-maintenance cost. Measure the release binary using
  **both** callgrind instruction counts (`valgrind --tool=callgrind` +
  `callgrind_annotate` with `CARGO_PROFILE_RELEASE_DEBUG=true`, without
  `--features profiling`) **and** wall-clock timing paired with the built-in
  `--features profiling` counters (`MONTE_PROFILE=1`); see
  `docs/core-workflow/profiling.md`. Inspect the top hotspots (especially in
  `historical_replay.avro_read`, `historical_replay.packet_normalize`, and
  `feed_apply` / `feed_mutate` — such as avoidable allocations, wire/JSON
  parsing, decimal parsing, or redundant book work), remediate any clear
  hotspots, re-measure on the same 5-minute window to confirm the gain with
  unchanged output, and include the profiling summary in the PR description.
  Because `signal_sampling` exercises Avro replay rather than live wire
  framing, for high-rate feeds or complex wire formats also spot-check the live
  frame parser (e.g. a small benchmark or callgrind pass over captured frames)
  so `feed_receive_ts -> packet_publish_ts` stays lean.
- Run the recorder as a service that sets `MARKET_DATA_SEGMENT_SPOOL`, for
  example one generated from the production services config (currently under
  `recorders`, as `monte-recorder-<name>.service`). Then confirm
  its rows appear in `market_data_segments` with status `uploaded`.
- Add `docs/venues/market-data/<venue>.md` using the
  [Market data page standard](#market-data-page-standard) below.
  Link it from `docs/venues/market-data/README.md`, the venue table in `docs/README.md`,
  and the sidebar in `apps/docs/.vitepress/config.mts`.

## PR description

Include the following in the PR description.

- **Scope and size** — List the main directories or modules changed and what
  changed in each. Report total lines added and removed separately across the
  full PR. Use `git diff --stat origin/main...HEAD` for a PR targeting `main`.
- **Decisions and trade-offs** — Explain each nontrivial decision, why you
  chose that approach and any venue-specific constraints or consequences.
  Cover feed and transport choices, timestamp behavior, contract multipliers,
  sequence gaps, snapshot handling and any exceptions to documented invariants
  where relevant.
- **Symbology** — Explain how native IDs map to symbols and full instrument
  IDs. Show concrete native ID → instrument ID examples from the new venue
  for each supported product type. Include any fields or suffixes needed to
  distinguish markets that share a ticker.

## Market data page standard

Use [Binance Market Data](../venues/market-data/binance.md) as the
model for the **Feed Briefing**. Start with `# <Venue> Market Data`
and one sentence identifying the products and feed coverage.

Follow with a two-column **At a Glance** table. Use these rows in order.
Distinguish products and streams where their behavior differs. State when a
capability is absent or unknown.

| Row | What to document |
| --- | --- |
| **Products & IDs** | Supported products and an instrument ID example for each. |
| **Book** | Book model, streams, cadence, snapshot source, depth limits and overlays. |
| **Trades vs. book** | Which stream leads and how the Engine applies trades to the book. |
| **Per-event updates** | Separately for book and trades, whether updates represent individual events, batches or sampled state. |
| **Same-event correlation** | Which IDs or sequence ranges link rows within or across streams, and where matching is ambiguous. |
| **Venue time ⇒ distinct event** | Whether a venue timestamp identifies a single event and where batching, precision or fallback clocks break that assumption. |
| **Clock** | Replay clock, preserved venue timestamps and `supports_venue_time`. |
| **Seeding & backfill** | Live and replay seed sources, lookback limits and whether missing history can be recovered. |
| **Simulation & trading** | Simulator queue model, book lead and a link to the order entry page if supported. |
| **Units** | Quantity units, contract multipliers and required instrument metadata. |
| **Config hot-reload** | Which changes take effect live, how soon and what requires a restart. |
| **Tardis support** | Availability and a link to [Tardis](../venues/market-data/tardis.md) when supported. |

Put a `::: warning Watch out` callout immediately below the table. Explain
the consequences of feed quirks for recording, replay and simulation.

Use these level-two headings in order.

1. **How the Feed Works**
   - **Instruments** maps native IDs to instrument IDs and explains validation
     and unit conversion.
   - **Book** walks through snapshot seeding, update ordering, depth and how
     the Engine combines streams.
   - **Trades and book alignment** explains trade filtering, deduplication
     and how to interpret the book at a trade.
   - **Clock and latency** maps wire timestamps to recorded fields by stream.
     Include fallbacks, measured clock drift and delivery delays.
2. **Gaps and Validity** explains how gaps are detected, when the book
   becomes invalid and how validity returns. Add **Recording history** for
   dated changes that affect interpretation of older recordings.
3. **Simulation** is required even when the venue has no live order entry.
   State separately whether the simulator can match on receive time and on
   [venue time](../concepts/execution-and-simulator-semantics.md#venue-time).
   If simulation is unsupported, say so and explain why. Otherwise, name
   the queue model and book lead, explain how the fill model uses book
   updates and trades, and describe its assumptions. Flag any feed quirks
   or limitations that affect simulated fill timing or quantity.
4. **Recording and Development** includes **Configuration** with a copyable
   `production-services.json` `recorders[]` entry and environment variables,
   **Output** with file layout and stream contents, and **Venue documentation**
   with links to the upstream specifications. Summarize transport choices
   inline and use `::: details` for wire mappings and benchmark tables.
