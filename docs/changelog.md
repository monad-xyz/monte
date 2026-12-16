# Changelog

Daily summary of product, venue, signal, simulator, and runtime changes in **monte** since its public release on 2026-12-08.

---

## 2026-12-15

### Market Data & Signals
- **[Pendle V2](venues/market-data/pendle.md)** now publishes paired PT and YT books and trades on Monad. [`TimeToExpiry`](signals/time-to-expiry.md) measures remaining time to maturity, and [`ImpliedApy`](signals/implied-apy.md) converts PT or YT prices to annualized yields. Signal Viewer sums quantities at the same displayed price ([#853](https://github.com/monad-xyz/monte/pull/853)).
- **[External feeds](operations/external-feeds.md)** can publish books, trades, and scalar values over NATS. Read scalar values with [`ExternalScalar`](signals/external-scalar.md) and archive feeds to Avro with `envelope_archiver` for replay ([#772](https://github.com/monad-xyz/monte/pull/772)).
- **[On-chain recorders](operations/recorder-setup/chain-event-stream.md)** can now follow a push-based chain event stream over TCP or a Unix socket and use RPC to recover missing finalized blocks or incomplete logs ([#773](https://github.com/monad-xyz/monte/pull/773)).

### Runtime
- **[Headless Signal runner](operations/signal-runner.md)** runs a live Signal graph without a Strategy or Actors. `monte_signal_runner` publishes named outputs to stdout, TCP, or NATS ([#775](https://github.com/monad-xyz/monte/pull/775)).
- **[Feed configuration](concepts/strategies/config.md)** now applies `feed_settings` consistently across live trading, signal sampling, and strategy simulation. Runtime `feed_overrides` can change individual settings per instrument ([#774](https://github.com/monad-xyz/monte/pull/774)).

### Replay & Simulation
- **[Historical candle replay](core-workflow/candle-replay.md)** now imports closed OHLCV candles from Binance, Bybit, OKX, and Hyperliquid. Sample [`CandleField`](signals/candle-field.md) once per completed candle and simulate fills at the next open with volume limits, slippage, and fees ([#780](https://github.com/monad-xyz/monte/pull/780)).
- **Multi-instrument simulation** regained regression coverage for a shared global position across `HYPERLIQUID.MONUSDCP` and `LIGHTER.MONUSDCP` using overlapping recordings from both venues ([#852](https://github.com/monad-xyz/monte/pull/852)).

### Order Entry
- **[Hyperliquid pipelined modifies](venues/order-entry/hyperliquid.md)** now reuse the same client order ID across a chain of modifies. The adapter matches replies and fills by venue order ID to determine which quote remains live when replies arrive out of order ([#854](https://github.com/monad-xyz/monte/pull/854), [#856](https://github.com/monad-xyz/monte/pull/856)).
- **Hyperliquid recovery** now keeps exposure reserved for unresolved orders ([#863](https://github.com/monad-xyz/monte/pull/863)).
- **[Polymarket NEX support](venues/order-entry/polymarket.md)** now covers partial fills, deferred cancellations, and settlement retries. The adapter tracks trades marked `FAILED` until NEX confirms settlement. Feed subscribers resubscribe after sequence gaps or publisher restarts and reject stale recovery snapshots ([#857](https://github.com/monad-xyz/monte/pull/857)).

### Performance & Research
- **Feed updates** now use a single price-level lookup per order update. Replay decodes Hyperliquid trade hashes and user addresses into fixed-size arrays. Python research tools also concatenate CSV shards faster and batch upload progress writes ([#837](https://github.com/monad-xyz/monte/pull/837)).

---

## 2026-12-14

### Venues & Market Data
- **Tardis.dev backfill & fallback**: Added [Tardis.dev](venues/market-data/tardis.md) historical backfill (`tardis_backfill`) and replay across 13 crypto venues (19 exchange feeds) under colo `trds`, Tier B per-segment fallback with colo-to-colo timestamp shifting for missing primary recordings, and `source_manifest.json` replay provenance manifests ([#819](https://github.com/monad-xyz/monte/pull/819)).
- **Hyperliquid HIP-4 outcomes**: Added [market data](venues/market-data/hyperliquid.md), replay, simulator, and [order entry](venues/order-entry/hyperliquid.md) support for HIP-4 binary outcomes (`HYPERLIQUID.OUTCOME.<ID>_<SIDE>`), including `outcomeMeta` resolution, `l2`-only book recording, `spotClearinghouseState` share-position reconciliation, `(0, 1)` probability price bounds, and `1.0 USDC` minimum notional checks ([#823](https://github.com/monad-xyz/monte/pull/823), [#829](https://github.com/monad-xyz/monte/pull/829)).
- **ATLAS**: Arbitrated real-time `bbo` over 50 ms `order_book` updates via `MergedBook` with gapped-depth fallback, parsed `sourceSequence` from trade IDs, and added sequence-gated leading-trade cleaning ([#832](https://github.com/monad-xyz/monte/pull/832)).
- **Testnet support & EVM chain registry**: Unified venue `NetworkConfig` (`mainnet` / `testnet`), added a shared EVM chain registry with `Monad Testnet` (`10143`) and fail-fast `eth_chainId` verification, documented testnet workflows in the [testnet guide](operations/testnets.md) ([#833](https://github.com/monad-xyz/monte/pull/833)), and added `"network": "testnet"` order-entry support to [Crystal](venues/order-entry/crystal.md) ([#831](https://github.com/monad-xyz/monte/pull/831)).
- **Perpl removed**: Removed Perpl market data, replay, order entry, runtime, and config support ([#842](https://github.com/monad-xyz/monte/pull/842)).

### Performance & Research
- **Parallel sharded sampling**: Added opt-in parallel shard execution (`max_workers` / `--max-workers`) to historical dispatch and sharded remote signal sampling, with upfront prefetching and deterministic shard ordering ([#841](https://github.com/monad-xyz/monte/pull/841)).
- **Replay, simulator & sampling**: Reused thread-local zstd decoders across Avro blocks, decoded Tardis payloads by Avro union branch index, replaced `O(N^2)` lookahead scans in `signal_sampling` with FIFO queues and min-heaps, and added `O(1)` uncrossed fast paths in `LevelBook` ([#835](https://github.com/monad-xyz/monte/pull/835)).
- **KURU2 replay & build**: Added a compact KURU2 replay projection that parses numeric strings directly and skips unused columns, enabled `lto = "thin"` in release builds, and guarded `Feed::apply_book_update_uncrossed` with `touch_may_cross()` ([#836](https://github.com/monad-xyz/monte/pull/836)).

### Runtime
- **KURU2 Relay telemetry**: Omitted `native_balance` for gasless KURU2 Kuru Relay strategies so wallet telemetry does not report `0 MON` and trigger false out-of-gas alerts ([#838](https://github.com/monad-xyz/monte/pull/838)).

---

## 2026-12-13

### New Venues
- **ATLAS**: Added [market data](venues/market-data/atlas.md) (`0ms` 500-level diffs and trades) and [order entry](venues/order-entry/atlas.md) with delegated instruction keys, multi-writer nonce channels, and cursor-resumable `afterReportNo` execution-report replay ([#792](https://github.com/monad-xyz/monte/pull/792)).
- **Based (Atlas)**: Added [market data](venues/market-data/based.md) and [order entry](venues/order-entry/based.md) for Based on Zero, including atomic perp modifies and a 30 s dead-man's switch ([#757](https://github.com/monad-xyz/monte/pull/757)).
- **QFEX**: Added [market data](venues/market-data/qfex.md) and [order entry](venues/order-entry/qfex.md) for QFEX perpetuals, with Trade WebSocket execution, pre-ack client-order-ID cancels, `cancel_on_disconnect`, and `ALO` speed-bump handling ([#806](https://github.com/monad-xyz/monte/pull/806)).
- **Aerodrome / Aero Slipstream**: Added [market data](venues/market-data/slipstream.md) recording for Slipstream CLMM pools on Base and Elysium ([#785](https://github.com/monad-xyz/monte/pull/785)).

### Signals & Order Entry
- **Venue-specific raw market-data updates**: Enabled Signals to subscribe directly to raw market-data updates carrying venue-specific trade metadata across live recording and replay (Binance, Bybit, Coinbase, Hyperliquid, Lighter, and OKX), alongside faster offline replay via direct Avro decoding ([#810](https://github.com/monad-xyz/monte/pull/810)).
- **`AggressorTradeImpulse` Signal**: Added the [`AggressorTradeImpulse`](signals/aggressor-trade-impulse.md) Signal to reconstruct multi-print aggressor sweeps across packet boundaries using venue-specific grouping keys (such as taker order IDs on Coinbase and Lighter, transaction/taker identity on Hyperliquid and on-chain venues, or venue timestamp and side elsewhere) ([#810](https://github.com/monad-xyz/monte/pull/810)).
- **Polymarket**: Added opt-in `bytes32` `builder_code` attribution for V2/V3 orders ([#816](https://github.com/monad-xyz/monte/pull/816)).
- **Reconnect recovery**: Drained queued commands after the final recovery await so pre-disconnect intents are not sent into a new session ([#817](https://github.com/monad-xyz/monte/pull/817)).

### Market Data & Performance
- **OKX**: Split `bbo-tbt` and `trades` onto a dedicated fast WebSocket separate from 400-level `books` ([#809](https://github.com/monad-xyz/monte/pull/809)).
- **Kraken**: Published non-crossed diffs before CRC32 verification and lowered default book depth to 500 ([#807](https://github.com/monad-xyz/monte/pull/807)).
- **Binance**: Bypassed `LocalBook` when overlays are inactive and indexed overlays in a `BTreeMap` ([#813](https://github.com/monad-xyz/monte/pull/813)).
- **ATLAS**: Switched WebSocket frame parsing to single-pass typed borrowed structs ([#811](https://github.com/monad-xyz/monte/pull/811)).
- **Replay**: Read Avro header metadata without full schema parsing ([#815](https://github.com/monad-xyz/monte/pull/815)) and eliminated per-row replay allocations on Aftermath Perps ([#814](https://github.com/monad-xyz/monte/pull/814)).

---

## 2026-12-12

### New Venues & Multi-Chain Support
- **Extended**: Added [market data](venues/market-data/extended.md) (10 ms BBO merged over 100 ms full book) and [order entry](venues/order-entry/extended.md) with SNIP-12 Starknet signing, `massCancel`, and a 30 s dead-man's switch ([#769](https://github.com/monad-xyz/monte/pull/769)).
- **Polymarket**: Added [market data](venues/market-data/polymarket.md) with same-timestamp sweep coalescing and BBO verification ([#766](https://github.com/monad-xyz/monte/pull/766)), plus [order entry](venues/order-entry/polymarket.md) and simulator support ([#791](https://github.com/monad-xyz/monte/pull/791)).
- **Aftermath Perps (Sui)**: Added order-by-order [market data](venues/market-data/aftermath-perps.md) (Sui gRPC v2 checkpoints and GraphQL B+ tree seeding) and direct Move PTB [order entry](venues/order-entry/aftermath-perps.md) with `AddressBalanceGas` and Ed25519/ML-DSA-65/Hybrid signing ([#758](https://github.com/monad-xyz/monte/pull/758)).
- **Multi-chain CLMMs**: Added multi-chain EVM naming (`Ethereum`, `Monad`, `HyperEVM`, `Base`, `Arbitrum One`, `Elysium`), inverted `UNIV3` pools, per-chain RPCs, and deployments ([#784](https://github.com/monad-xyz/monte/pull/784)).

### Binary SBE & Low-Latency Market Data
- **Binance**: Arbitrated `@bookTicker` over depth, added USD-M `@depth@0ms` fast lane, and added Spot SBE binary streams ([#803](https://github.com/monad-xyz/monte/pull/803)).
- **OKX**: Arbitrated 10 ms `bbo-tbt` over 100 ms `books`, added VIP WebSocket login (`books-l2-tbt` / `books50-l2-tbt`), and dropped port `8443` ([#802](https://github.com/monad-xyz/monte/pull/802)).
- **Bybit**: Split fast and deep WebSocket lanes and added an optional MMWS SBE binary fast lane ([#799](https://github.com/monad-xyz/monte/pull/799)).
- **Bitget & KuCoin**: Switched Bitget to v3 binary SBE (`books1` and `books50`) and arbitrated KuCoin UTA `obu` `depth=1` over `increment@10ms` ([#800](https://github.com/monad-xyz/monte/pull/800)).
- **Gate**: Switched market data recording to v4 binary SBE ([#798](https://github.com/monad-xyz/monte/pull/798)).
- **Coinbase**: Switched trades from Advanced Trade to Coinbase Exchange `matches`, added `takerOrderId`/`makerOrderId`, and added single-pass JSON routing ([#796](https://github.com/monad-xyz/monte/pull/796)).
- **Lighter**: Arbitrated per-nonce `ticker` BBO over 50 ms `order_book`, added trade account/order IDs and WebSocket auth ([#797](https://github.com/monad-xyz/monte/pull/797)), and filtered older trades on startup to seed `seen_trades` ([#793](https://github.com/monad-xyz/monte/pull/793)).
- **Hyperliquid**: Ignored duplicate or older `l2` diffs arriving after an initial snapshot ([#777](https://github.com/monad-xyz/monte/pull/777)).

### Simulation, Strategy & Tools
- **`--live-sim`**: Added simulated fill latency, overdue timer priority, and backlog recovery ([#779](https://github.com/monad-xyz/monte/pull/779)).
- **Empty-book recording**: Recorded strategy actions and fills while the quoted book is empty ([#771](https://github.com/monad-xyz/monte/pull/771), [#778](https://github.com/monad-xyz/monte/pull/778)).
- **KURU2**: Included reconciliation block height in fatal shutdown reasons ([#781](https://github.com/monad-xyz/monte/pull/781)).
- **`feed_replay`**: Printed `MultiLevelUpdate` level entries ([#776](https://github.com/monad-xyz/monte/pull/776)).

---

## 2026-12-11

### New Venues
- **Travix**: Added [market data](venues/market-data/travix.md) (with FNV-1a checksums) and [order entry](venues/order-entry/travix.md) for Travix perpetuals ([#764](https://github.com/monad-xyz/monte/pull/764)).
- **Pyth Pro**: Added [Pyth Pro](venues/market-data/pyth.md) (`PYTH`) aggregated price feeds across three redundant WebSocket endpoints with historical REST backfill ([#760](https://github.com/monad-xyz/monte/pull/760)).

### Venues & Tools
- **KURU2**: Batched slot and balance reconciliation via Multicall3 and added `--disable-kuru2-reconcile` ([#762](https://github.com/monad-xyz/monte/pull/762)).
- **Uniswap v4**: Added support for inverted quote-`currency0` pools ([#761](https://github.com/monad-xyz/monte/pull/761)).
- **`feed_replay`**: Printed `venue_timestamp` in replay output ([#767](https://github.com/monad-xyz/monte/pull/767)).

---

## 2026-12-10

### Execution & Live Paper Trading
- **`--live-sim` mode**: Added `--live-sim` execution mode to run strategies against live NATS market data with the exchange simulator ([#721](https://github.com/monad-xyz/monte/pull/721)).
- **Dead-man's switches**: Armed venue-side dead-man's switches on Hyperliquid (`scheduleCancel`) and OKX (`cancel-all-after`) ([#741](https://github.com/monad-xyz/monte/pull/741)).
- **Risk controls**: Added per-instrument price collars and valued order notional at `max(price, reference)` ([#746](https://github.com/monad-xyz/monte/pull/746)).
- **Venue reliability**:
  - KURU2: Added periodic in-run slot/position reconciliation, fill-price validation, `https://` RPC enforcement, and Relay resend restrictions with on-chain verification of superseded intents ([#730](https://github.com/monad-xyz/monte/pull/730), [#732](https://github.com/monad-xyz/monte/pull/732), [#737](https://github.com/monad-xyz/monte/pull/737)).
  - Crystal & Perpl: Verified empty `eth_getLogs` against `logsBloom`, failed closed on Crystal no-op cancels/replaces ([#734](https://github.com/monad-xyz/monte/pull/734)), cancelled own-market orders before refusing startup on foreign resting orders, and filtered fatal sweeps ([#738](https://github.com/monad-xyz/monte/pull/738)).
  - Binance: Reconciled execution-status-unknown replies and guarded rejected orders ([#735](https://github.com/monad-xyz/monte/pull/735)).
  - EVM gas: Capped default EIP-1559 max fee and priority tip ([#740](https://github.com/monad-xyz/monte/pull/740)).

### Market Data, Security & Operations
- **Market data**: Prevented off-chain minute book images from resetting staleness timers on frozen books ([#731](https://github.com/monad-xyz/monte/pull/731)); bounded on-chain verification walks with a deadline ([#733](https://github.com/monad-xyz/monte/pull/733)); and clamped Perpl Avro `u64` fields to `i64::MAX` ([#750](https://github.com/monad-xyz/monte/pull/750)).
- **NATS & `LiveViewer`**: Enforced NATS authorization with zero-downtime rollout ([#728](https://github.com/monad-xyz/monte/pull/728)); required control tokens, read-only mode, and non-loopback bind guards in `LiveViewer` ([#729](https://github.com/monad-xyz/monte/pull/729)); and prevented mid-price truncation while keeping the mid row fixed ([#752](https://github.com/monad-xyz/monte/pull/752)).
- **Deployment & file safety**: Added `SHA256SUMS` and bundle hash checks to `ship-release` ([#748](https://github.com/monad-xyz/monte/pull/748)); tightened `monte.env` and `rclone.conf` permissions to `0600` ([#751](https://github.com/monad-xyz/monte/pull/751)); hardened wallet/archive lock files ([#736](https://github.com/monad-xyz/monte/pull/736)); ran remote SSH commands as the service user ([#739](https://github.com/monad-xyz/monte/pull/739)); prevented tarfile symlink escapes in manifest extraction ([#747](https://github.com/monad-xyz/monte/pull/747)); and confined signal sampling output paths with CSV escaping and atomic writes ([#749](https://github.com/monad-xyz/monte/pull/749)).

---

## 2026-12-09

### Venues, Signals & Simulation
- **Uniswap v3 & v4 order entry**: Added on-chain CLMM order entry on Monad via `MonteClmmExecutor`, supporting single-sided LP range limits, atomic replaces, swaps, and `cancelAll` ([#692](https://github.com/monad-xyz/monte/pull/692)).
- **`TreeEnsemble` Signal**: Added the [`TreeEnsemble`](signals/tree-ensemble.md) Signal and `xgboost_to_signal` converter for running gradient-boosted tree models in the Rust Signal graph ([#723](https://github.com/monad-xyz/monte/pull/723)).
- **Cross-platform determinism**: Switched Signals and the simulator to pure-Rust `libm` ([#715](https://github.com/monad-xyz/monte/pull/715)).
- **Hyperliquid**: Switched the recorder to the WebSocket `l2` stream ([#720](https://github.com/monad-xyz/monte/pull/720)) and enabled the `"f": true` fast-cancel flag on `cancelByCloid` ([#716](https://github.com/monad-xyz/monte/pull/716)).
- **Lighter**: Modeled `account_type` speed bumps, single-key FIFO ordering, and tier fees in the simulator ([#722](https://github.com/monad-xyz/monte/pull/722)); validated `order_book` `begin_nonce` continuity ([#719](https://github.com/monad-xyz/monte/pull/719)); and mapped error code `23000` to `RateLimited` ([#718](https://github.com/monad-xyz/monte/pull/718)).

### Runtime, Security & CLI
- **Runtime & recorder safety**: Always drained `eventfd` in `LiveWake::take` ([#724](https://github.com/monad-xyz/monte/pull/724)); validated runtime configs against the signal registry ([#685](https://github.com/monad-xyz/monte/pull/685)); enforced `Host` allowlist and strict `Origin` checks in `LiveViewer` ([#726](https://github.com/monad-xyz/monte/pull/726)); prevented `MIN_TICK` panics and isolated per-pool failures in the CLMM recorder ([#725](https://github.com/monad-xyz/monte/pull/725)); and enforced segment path containment with upload SHA-256 verification ([#727](https://github.com/monad-xyz/monte/pull/727)).
- **Extension repos**: Added extension-repo commit stamping in CLIs and staging ([#686](https://github.com/monad-xyz/monte/pull/686)).

---

## 2026-12-08

Public release of **monte**.

### Performance
- **Order-entry parsing**: Parsed incoming order-entry WebSocket frames into typed borrowed structs ([#646](https://github.com/monad-xyz/monte/pull/646)).
- **Lighter & HelloTrade**: Precomputed Lighter Schnorr commitments in idle time with a 7-bit generator table ([#647](https://github.com/monad-xyz/monte/pull/647)), and cleared loopback NATS busy-polling while reducing Lighter/HelloTrade order-entry latency ([#661](https://github.com/monad-xyz/monte/pull/661)).
- **Hyperliquid**: Emitted compact `BookDelta` updates for BBO frames ([#653](https://github.com/monad-xyz/monte/pull/653)).

### Execution, Signals & Safety
- **Runtime hardening**: Added runtime safety guards ([#662](https://github.com/monad-xyz/monte/pull/662)), finite-snapshot assertions, and a malformed-envelope circuit breaker ([#668](https://github.com/monad-xyz/monte/pull/668)).
- **Signals**: Interleaved EOP dependency propagation in topological order ([#649](https://github.com/monad-xyz/monte/pull/649)).
- **Order management & control**: Rolled back order state on aborted intent batches and failed sends ([#663](https://github.com/monad-xyz/monte/pull/663)), and verified target `strategy_id` on strategy control requests ([#631](https://github.com/monad-xyz/monte/pull/631)).
- **On-chain & venue fixes**: Anchored KURU2 Relay shutdown sweep slot reads to finalized blocks ([#641](https://github.com/monad-xyz/monte/pull/641)); settled unconfirmed nonces and bypassed latched `RpcTransport` faults during on-chain fatal sweeps ([#638](https://github.com/monad-xyz/monte/pull/638), [#652](https://github.com/monad-xyz/monte/pull/652)); avoided resetting EVM poll failure streaks on async RPC waits ([#655](https://github.com/monad-xyz/monte/pull/655)); walked the chain on fresh Perpl follow with an empty archive ([#664](https://github.com/monad-xyz/monte/pull/664)); seeded untracked Crystal fills and suppressed deferred same-tx `Place` entries ([#636](https://github.com/monad-xyz/monte/pull/636)); and fixed HelloTrade object-typed report messages and reconnect fee accounting ([#648](https://github.com/monad-xyz/monte/pull/648), [#651](https://github.com/monad-xyz/monte/pull/651)).
