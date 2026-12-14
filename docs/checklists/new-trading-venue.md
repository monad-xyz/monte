# New Trading Venues

- Read `docs/architecture/prod-strategy-architecture.md` and
  `docs/concepts/order-management.md` first. Hyperliquid (#320, then #411)
  is the reference for an off-chain venue, Perpl or Crystal for an on-chain
  one.
- Record the venue first (see [New Market Data Sources](new-market-data-source.md)).
  A strategy trades from its live stream, and simulation replays its recordings.
- Make the venue simulatable before trading it live, so strategies are
  developed in simulation on the same rules. Give it a `SourceExchange`
  variant and classify it in every method there (on-chain, order-by-order,
  book depth cap, snapshot wait, trades leading the book). Then give it a
  queue model in `QueueModel::for_instrument`
  (`crates/simulator/src/simulator/level_queue.rs`): `OrderByOrder` for a
  book keyed by order, or `Levels` for an aggregate book. A level venue is
  enabled only once recordings show how its trades are ordered against the
  book messages that show them. Measure this as described in
  `docs/concepts/simulator-fill-model/level-venue-measurements.md`
  ("Enabling another venue"), record the result there, and set `images`
  (whether the venue sends periodic full-book snapshots) and
  `book_lead_ns` from it. A venue with no queue model is refused by the
  simulation spec, and the queue model must never be guessed: with the wrong
  book lead, a trade the book showed first is counted twice against the
  queue ahead of our order. Add the instrument to
  `accepts_a_simulator_on_an_order_by_order_or_level_venue`, plus a Quoter
  fixture whose fills are checked against the recorded trades (#204 is
  the model).
- Add the venue to the venue capability table
  (`monte_core::venue_capabilities`), with a comment that says how each
  value was established (venue docs, or measured on testnet), and to
  `each_venue_has_its_rules`. Live config validation, the order manager,
  cancel identifiers, and the simulator all read it, so a wrong entry makes
  simulation disagree with live without failing anything. If the adapter
  sets `client_order_ids`, it must put the ID on every order. Leaving a
  venue out gives it `NO_ADAPTER`, which claims client order IDs and modifies.
- Add default fees to `default_fee_bps` in `crates/venues/src/fees.rs`: the
  lowest-volume tier, with the source and date. Where fills carry no fee,
  set `fills_report_fees: false`; the adapter then charges configured or
  default fees.
- Live order size rules and simulated ones must agree. Size the strategy's
  orders with the venue's grid (quantity step), minimum quantity, and minimum
  value (notional, `price × quantity`) from `order_rules`, and record the same
  limits in the market definition so `recorded_size_rules` gives them to
  simulation.
- Avoid duplicating order-entry boilerplate across venues. Order entry runs on
  its own `<venue>-oe` worker thread (`WorkerVenue`), so the main thread only
  enqueues requests and drains events. Reuse shared infrastructure
  (`live_session` for websocket venues, `evm::live` for on-chain venues,
  `UntimedRequests`, `resting_at_startup`), and consolidate common logic into
  shared helpers rather than copy-pasting across adapters. Do not block the
  main thread on the network.
- Startup, before any order: check the configured instrument and tick
  against the venue's own market data, cancel resting orders through
  `resting_at_startup`, and read the starting position from the account
  (perps) or from `target_base_quantity` (spot) in `venue_position`. Refuse
  to start on an order in another market (which signals another strategy or
  trader is sharing this wallet).
- Record all common order-entry timestamps
  (`docs/core-workflow/post-trade-analysis.md`, "Latency Timestamps") and do
  not throw away exchange timestamps. The strategy holds each action record
  until the worker times its request (`WorkerOutput::time`), so time every
  request: `send_start_ts` and `send_done_ts` around the send, after signing
  (plus `receipt_poll_start_ts` when polling on-chain receipts), and default
  timing for one nothing is sent for (refused, already covered, or dropped in
  recovery or after a fatal), or its record is never written. On every
  response, set `answer_observed_ts` when the worker receives the reply or
  update, and map the venue's own timestamp (fill time, order-update time,
  execution-report time, or block time) to `venue_ts` whenever the venue
  provides one. `UntimedRequests` keeps that account for a worker that queues
  requests; test it as `every_request_is_timed_sent_or_not` does, and add
  the venue to the table in `docs/core-workflow/post-trade-analysis.md`
  ("What each venue sets").
- When a venue offers multiple order-entry mechanisms or transport options
  (such as websocket vs. REST, batch vs. single-order endpoints, or direct
  vs. relayed/forwarded submission), benchmark them to see which is faster
  and document the measurements and chosen path on the venue's page under
  `docs/venues/order-entry/`.
- Keep the order-entry hot path allocation-lean and profile it before opening
  a PR:
  - **Local prepare/encode/sign (`action_enqueue_ts -> send_start_ts`):**
    measure wall-clock (`us/op`) and callgrind (`Ir`) on submit, cancel, and
    modify encoding and signing (e.g. against the fake venue or a small release
    benchmark) and remediate clear hotspots — such as recomputing static
    EIP-712 domain separators or key derivations per order, building
    `serde_json::Value` / `json!()` trees instead of typed `Serialize` structs,
    re-parsing config/hex/decimals per request, or making synchronous RPC/REST
    lookups (nonce, gas, metadata) on the hot path instead of caching or
    incrementing locally.
  - **Private response/fill parsing (`answer_observed_ts -> response_apply_ts`)
    and transport reuse:** parse private websocket order-update and fill
    streams with typed `Deserialize` structs rather than `serde_json::Value`
    DOM trees, and keep HTTP/TLS clients and websocket connections persistent
    (never creating a client or handshake per request).
  - **Live/testnet hop breakdown:** during the live/testnet check, inspect and
    report p50/p99 hop latencies from `actions.csv` and `responses.csv`
    (`action_enqueue_ts -> send_start_ts`, `send_start_ts -> send_done_ts`, and
    `send_done_ts -> answer_observed_ts`; see
    `docs/checklists/performance-optimization.md#live-tick-to-trade`) to catch
    head-of-line blocking or slow local signing/serialization.
  - **Offline simulation:** if the venue adds custom simulator or fill-model
    code rather than reusing the shared `Levels` / `OrderByOrder` models, also
    profile `strategy_simulation` with callgrind and `--profile` (see
    `docs/core-workflow/profiling.md`).
- Map every venue refusal to a specific `RejectReason`. Local checks
  (tick, size, minimum value) must be classified as such, so a strategy
  repeating them stops quickly. `VenueError` is for refusals nothing else
  covers, not the default.
- Recover a lost connection, or fail. After a reconnect, settle every open
  order from the venue's order status and fill history. A fill the strategy
  did not place, a liquidation (forced venue close on low margin), or a
  position the fills do not explain is fatal. On a fatal, and on shutdown with
  orders open, cancel them.
- Wire the config through: a `VenueConfig` variant with its `KeyUse`,
  validation, `worker_venue`, `multi_venue`, `venue_position`,
  `wallet_lock` (claim the key, and the account if it differs),
  `wallet_telemetry`, and `wallet_balances`. These matches are exhaustive, so
  the compiler finds them, but check each one's meaning, not just that it
  compiles.
- Test against a fake venue in the venue's crate: replies, rejects, fills,
  reconnect recovery, and the startup and shutdown cancels, including any
  signing checked byte for byte against the venue's reference SDK. Add a
  strategy simulation fixture on the venue's recorded data. Before calling
  it done, check on testnet or with minimum size: fills and position, reject
  texts, startup and shutdown cancels, and recovery after a disconnect.
  Say in the PR which of these was checked live.
- Document it: add a page under `docs/venues/order-entry/` following the
  standard **Order Entry Briefing** format (see `binance.md`, `kuru2.md`, or
  `hyperliquid.md` as templates): 1-line summary + **At a Glance** spec table,
  `::: warning Watch out` caveats callout, `## Orders`, `## Fills and Fees`,
  `## Position and Margin`, `## Startup and Shutdown`,
  `## Failures and Recovery` (with a Failure Handling table), optional
  `## Timestamps`, `## Configuration` (copy-pasteable `runtime.json`, config
  fields table, and secrets/env table), and `## Implementation Notes` (with
  `::: details` blocks for nonces, benchmarks, or live-check records). Add a
  row to `docs/venues/order-entry/README.md`'s venue and comparison tables,
  add the venue to the venue table in `docs/README.md`, the sidebar in
  `apps/docs/.vitepress/config.mts`, and the venue lists in
  `docs/operations/live-strategies.md` and
  `docs/reference/config-schema.md`.
- In the PR description, flag notable design decisions, trade-offs, and
  exchange-specific quirks (for example, order-entry transport or batching
  choices, signing or nonce rules, rate limits, reject semantics, reconnect
  recovery edge cases, and what was checked live) so reviewers do not have to
  infer them from the diff.
