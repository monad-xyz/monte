---
name: adding-a-market-data-source
description: Add or upgrade a market-data source in monte, including smart-contract and data-format migrations, and validate raw data, reconstructed books, signal sampling output, and hourly statistics.
---

# Adding or upgrading a market-data source

A working decoder is only the beginning of a venue integration. Establish that recorded source events reconstruct the intended market, that signals observe that market correctly, and that aggregate statistics remain plausible. Use this workflow for new venues and for changes to contracts, ABIs, endpoints, schemas, units, or event semantics.

## Establish the source contract and baseline

Identify the instruments, source identifiers, price and quantity units, precision, timestamp units, and ordering rules. Determine whether book messages carry absolute quantities, deltas, individual orders, or snapshots. Establish the source's trade-side convention and normalize it to aggressor side: buys consume asks, sells consume bids.

For contract changes, identify the chain, addresses, ABI versions, activation block or time, and any changes to event meanings or token decimals. Define how old and new historical data will be distinguished. Preserve historical decoding unless an intentional compatibility change is part of the task. Consider block/transaction/log ordering, finality and reorg handling where relevant.

Before modifying an existing parser, inspect its signal sampling test coverage. If it does not sufficiently show current behavior, add the missing signal sampling tests and commit them before changing the parser, as required by `AGENTS.md`. Include pre-upgrade data and fixtures that exercise the changed format or transition where available.

Inspect nearby implementations in `crates/market_data/src`, venue resolvers in `crates/venues/src`, replay adapters in `crates/market_data/src/replay`, and the archive schemas. Read [market-data correctness](../../docs/architecture/market-data-correctness.md) for the repository's normalization contract and [live recording setup](../../docs/operations/recorder-setup/README.md) when wiring a recorder.

## Prefer the most granular representation the source offers

Ingest the finest-grained feed the venue exposes; everything coarser can be derived from it, but not the reverse. In order of preference:

1. **Order-by-order incremental updates** — individual add/change/cancel events carrying an order id and remaining quantity, plus per-fill trade events. These preserve per-order identity, queue position, and exact causality that aggregated feeds discard.
2. **Aggregate level deltas** — per-price quantity changes when order-level data is unavailable.
3. **Periodic full snapshots** — only when nothing finer exists; a pulsed snapshot loses every intra-interval change.

Choose the richest available source channel even when a simpler one exists (for example, prefer a per-order stream over a throttled depth stream, and a full-precision channel over a truncated top-N one). If the venue publishes order data only through on-chain logs or a verbose stream, decode that rather than settling for a coarsened summary.

Model order-by-order venues on the existing on-chain integrations (Kuru, KURU2, Crystal). Emit engine `Order` add/change/cancel updates that carry the order id and the order's remaining quantity, and a combined trade-and-order (`TradeOrder`) update whenever one source event both mutates the book and prints a trade, so the book reduction and the public trade stay in a single atomic update. Because an order-by-order book is reconstructed from an incremental stream, define explicitly how it is seeded (a periodic full snapshot the recorder emits, or an on-chain/REST state read) and how replay resumes: seed from the latest snapshot at or before the requested start, then apply only incrementals after that snapshot's position. Add the venue to `SourceExchange::is_order_by_order`, implement `RecorderBook` (`crates/market_data/src/stale_orders.rs`) for the recorder's book, and call `remove_stale_orders` with each event's updates, so snapshots drop the stale orders every consumer's feed removes; see [Removal of stale orders and levels](../../docs/architecture/market-update-types.md#removal-of-stale-orders-and-levels). See [market update types](../../docs/architecture/market-update-types.md) for the payload families and the per-venue pages in [market data by venue](../../docs/venues/market-data/README.md) for worked examples.

## Implement the complete ingestion path

Implement decoding and normalization, instrument routing, archive writing/reading, and replay support as required. Preserve atomic source boundaries in `MarketDataPacket`: a transaction or message containing a trade and book mutation must retain both and their intended ordering.

Handle snapshot initialization, the incremental boundary after a snapshot, reconnects, duplicate events, sequence gaps, and resynchronization explicitly. Do not silently continue from an incomplete book. Test creates, changes, cancels, partial fills, full fills, and resets that the source supports. Keep raw inputs available so normalization errors can be traced to source events.

Write archives as Avro OCF using the shared `AVRO_CODEC` selection so files stay consistent and compressed like every other recorder's: accept `null`, `deflate`, and `zstandard`, and default to `zstandard` when the variable is unset. Do not write uncompressed Avro just because it is the library default. Follow the existing day-partitioned path and file-naming conventions, and make writes restart-safe — a live recorder runs under `Restart=always`, so it must resume after the last persisted position (a checkpoint, or the newest snapshot on disk) and treat re-emitting an already-written file as a no-op rather than an error. The recorder contracts, including the `AVRO_CODEC` and resume behavior, are specified in [market data spec](../../docs/reference/market-data-spec/README.md), with each venue's on its [market data page](../../docs/venues/market-data/README.md).

Write exactly one file per instrument and stream per UTC-aligned 15-minute window (`SEGMENT_SECONDS=900`), in live recording and in backfill alike. File boundaries must not depend on request batch sizes, polling cadence, or catch-up: buffer or append until the window closes, never let a file span two windows, and let only the first window of a run be partial. A mid-window restart splits a window only where data is really missing: a source that can re-fetch the window (an on-chain recorder, from its newest archived book snapshot) resumes into its single file, while a live-only source ends the earlier file where that run stopped and starts a new one where the restart began, so the gap shows in the names. Order-by-order sources also write a full book snapshot every minute in their snapshot stream. For on-chain sources, implement `OnchainVenue` on the shared engine in `crates/market_data/src/onchain/` instead of writing a new recording loop.

Announce every finalized file to the segment spool (`MARKET_DATA_SEGMENT_SPOOL`), through `avro_files::finalize_avro_file` or, for recorders that publish complete files directly, `avro_files::write_segment_spool_event`. Resolve the spool with `avro_files::require_segment_spool` at startup so a misconfigured recorder fails immediately; a run that means to go unregistered, including a test, sets `none`. Teach `classify_partition` in `src/monte/market_data/catalog.py` the new path layout. It, like replay, names a market from its segments' `market_definition` headers, then from its market directory's `legacy-market.json` sidecar, which exists only for segments recorded before their venue wrote definitions; a new venue never needs one. Without the layout, spool ingestion never registers the files in the segment index (`market_data_segments`), and they are never uploaded or shown on the Data Dashboard. Do not check in a market config: no recorder reads one, and none may be added. Run the recorder as a service that sets `MARKET_DATA_SEGMENT_SPOOL` (one generated from the production services config under `recorders`), then confirm its rows reach `market_data_segments` with status `uploaded`.

Record only the recorded instruments (`MARKET_DATA_RECORDED_INSTRUMENTS`), following the Hyperliquid reference (`crates/venues/src/hyperliquid.rs`) and [market definitions](../../docs/architecture/market-definitions.md): the host lists the venue's native IDs, the venue resolves each market's definition at startup in `crates/venues` and names it by a checked-in rule with tests pinning every existing name, and every segment carries the definition in its `market_definition` header. Add the venue to `BASE_UNIT_VENUES` or `CONTRACT_SIZED_VENUES` in `crates/market_data/src/instrument_metadata.rs`; a venue in neither cannot replay or be consumed live.

Finalize open segments on SIGINT and SIGTERM, and on start finalize any segment a crashed run left open. Publish every `publisher_sequence` the recorder takes to the live stream, even when the message normalizes to no updates; a hole reads as lost messages and holds the strategy's feed invalid (see [feed validity](../../docs/architecture/feed-validity.md)).

## Recording real raw data after implementation

Record a representative active window from the source, including the seed snapshot and incremental history needed to replay it correctly. Preserve original messages or logs as well as replayable archives; a derived CSV alone cannot establish whether the decoder interpreted the source correctly.

Record the instrument, UTC window, source configuration, contract/schema version, and sequence or block boundaries. Include trades, book changes, and meaningful state transitions. For upgrades, cover both versions and the transition when possible. Use enough data to produce at least 200 useful validation events or sample rows per instrument; a quiet window with hundreds of redundant rows is not sufficient evidence.

Run the following two checks against the same recorded data. If source access or a required snapshot is unavailable, report the unverified stage rather than claiming the integration is validated.

## Check 1: validate feeds and reconstructed books

Replay through the normal market-data path and inspect the feed-owned book before downstream signal or strategy adjustments. Use `feed_replay` to isolate suspicious events; its filters control output, not which updates are applied. See [feed replay](../../docs/core-workflow/feed-replay.md) for commands and output semantics.

Check:

- Finite, correctly scaled values; positive prices and trade sizes; non-negative displayed quantities; removal of zero-size levels.
- Correct side ordering, unique levels or order IDs, and agreement between order quantities and aggregate depth.
- Monotonic source ordering, explicit gap recovery, no duplicated trades, and complete snapshot initialization.
- Trade direction against the immediately preceding book. Atomic trade/book events should agree with the liquidity removed. Separate streams may differ because of latency or throttling; quantify and explain those mismatches.
- Locked books (`best_bid == best_ask`) and crossed books (`best_bid > best_ask`) once both sides are valid. Inspect each occurrence, including intermediate updates and packet-final state. On an order-by-order venue the feed removes the orders a trade or resting order crosses before a crossing can show, so count the recorder's `removed N stale orders` log lines too and inspect each like a crossing. Trace failures to source messages, snapshot boundaries, side mapping, delete semantics, or update ordering. Do not hide them with clipping or dropped rows. Any legitimate source exception needs evidence and a reported rate and representative examples.

When an independent snapshot service exists, compare reconstructed BBO and available depth at a matching sequence, block, or timestamp. Align units, depth limits, and whether the snapshot is before or after the boundary event. An unaligned current snapshot is not an exact historical oracle; document its limitations. Investigate mismatches rather than assuming that either source is correct.

Replay the recorded window twice and compare counts and final state to verify determinism. Retain timestamps, source IDs, and reproduction commands for anomalies.

## Check 2: sample standard signals and verify invariants

Build a `SignalSamplingSpec` and inspect the resulting rows, not just whether signal sampling succeeds. Include at least:

- `BookField` values for best bid price and quantity and best ask quantity and price, labeled `BP`, `BQ`, `AQ`, `AP`.
- `TradeAttrImpulse` for `signed_quantity` and `price`; add `quantity` and `side` to check normalization independently.
- Midpoint and spread expressions.
- Bid/ask `PriceForNotional` signals at several depths, with explicit insufficient-depth behavior.
- `MarketDataCounter` for packets and updates.

Choose sampling to expose the source's behavior: `BookSampler` for book changes, `TradeSampler` for trades, and `ClockSampler` for quiet or stale periods. `EOPSignalSampler` can focus on changes in suspicious conditions. Book and trade samplers default to packet-end sampling; use `intra_packet=True` when individual updates or trades must be examined. Preserve both useful routine context and failure examples.

Define invariants for every output signal using its actual semantics, validity, and sampling phase. Examples include:

- For a valid, uncrossed two-sided book, `BP < AP`, midpoint equals `(BP + AP) / 2`, and spread equals `AP - BP`. Check basis-point spread against its stated denominator.
- Top quantities match the reconstructed book. Signals become invalid when required book state is unavailable rather than silently retaining a plausible-looking value.
- Trade signed quantity has the aggressor sign and the expected magnitude for that impulse's semantics. Check packet accumulation and reset behavior so stale or repeated impulses cannot double-count trades.
- With adequate depth and the same pricing metric, bid execution prices do not improve as requested size increases, and ask execution prices do not improve as size increases. Insufficient-depth values follow the configured invalid/clamping policy; do not treat invalid values as zero spreads.
- Counters advance according to their documented packet/update semantics, without unexpected resets or synthetic-event inflation.

Use numeric tolerances appropriate to tick/lot precision. Compare suspicious rows back to feed replay at the same observation phase. A correct raw book with incorrect output values points toward callback timing, validity propagation, sampling, or signal behavior. Keep a reproducible signal sampling fixture with at least 200 meaningful rows and review every changed row, column, timestamp, and value when regenerating expectations. Unexplained fixture churn blocks acceptance.

## Final validation: run hourly-stats-style signal sampling

Run the actual hourly stats job on the recorded data when practical, or signal sampling with the same signals, samplers, and aggregation rules. Reuse `market_stats_signals` and `market_stats_signal_sampling_spec` in `src/monte/market_stats/hourly_market_stats.py`. The CLI is `scripts/market_data/hourly_market_stats.py`; [market stats](../../docs/operations/market-stats.md) documents its options.

Cover multiple hour boundaries when available, including active and quiet periods. The standard market stats spec combines book, trade, and clock sampling, trade side/quantity/price, midpoint and BBO spread, packet/update counters, and depth spreads at quote notionals of 100, 1,000, 10,000, 25,000, 50,000, and 100,000. Default spread sampling is every 60 seconds (`--sample-interval-ms 60000`).

Inspect the resulting hourly rows and reconcile them with the underlying samples:

- Trade counts, base volume, and notional have plausible magnitudes and reconcile under the sampling semantics. Check multi-trade packets for dropped or double-counted prints.
- Buy and sell notional sum to total notional within numeric tolerance; quantities, price scales, and trade-price ranges agree with source data.
- BBO and depth spreads are plausible, with no unexplained locked/crossed values. Compare depth relationships on jointly valid individual samples; hourly averages over different valid subsets need not preserve their ordering.
- Missing depth produces missing statistics when no valid samples exist, rather than zero. Report coverage and initialization gaps so missing data is distinguishable from a quiet market.
- Packet/update counts and hour boundaries make sense, including warmup exclusion and counter baselines. Compare source-reported volume or an independent market summary where definitions and windows can be aligned.

Generating CSVs does not establish correctness: explain unexpected distributions and discrepancies. This validation stage requires no database upload or production rollout.

## Verification and handoff

Run the relevant Rust parser/replay tests and every signal sampling test (`PYTHONPATH=src python3 -m unittest discover -s tests -p 'test_*signal_sampling*.py'`), and the hourly-stats tests when its integration or aggregation changes. If actor or strategy logic changes, also follow the repository's simulation-test requirements. Before opening a PR, run the full suites: `cargo test --workspace` and `PYTHONPATH=src python3 -m unittest discover -s tests`.

Report source/version support, raw-data and fixture locations, reproduction commands, snapshot comparisons, book and signal invariant results, hourly-stat findings, and any remaining limitations. Accept the integration only when failures are resolved or explicitly explained by supported source semantics.
