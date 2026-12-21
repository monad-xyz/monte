# Kalshi Market Data

Live-only incremental L2 order book and real-time public trade stream for Kalshi Event / prediction markets (`wss://external-api-ws.kalshi.com/trade-api/ws/v2`) and Perp / Margin markets (`wss://external-api-margin-ws.kalshi.com/trade-api/ws/v2/margin`) over authenticated WebSocket.

| | |
| --- | --- |
| **Products & IDs** | Binary event markets (`KALSHI.<TICKER>`, e.g. `KALSHI.KXBTC-26DEC31-T100000`) and perpetuals (`KALSHI.PERP.<BASE><QUOTE>P`, e.g. `KALSHI.PERP.BTCUSDP`, `KALSHI.PERP.EURUSDP`, `KALSHI.PERP.BRENTUSDP`) |
| **Book** | Initial full snapshot (`orderbook_snapshot`) + signed contract deltas (`orderbook_delta`) + 1-minute UTC book images; `caps_book_depth = false` |
| **Trades vs. book** | **Unmeasured** (`trades_lead_the_book = false` until measured on a live recording) |
| **Per-event updates** | **Yes** — `orderbook_delta` emits per-level signed changes and `trade` emits individual match prints. |
| **Same-event correlation** | **Partial** — `sourceSequence` (`seq`) is per-subscription (`sid`) monotonic, and event book messages carry `exchangeClock` (`clock`), while `trade` archives `tradeId` and `isBlockTrade`, but no match ID joins a trade print to its book delta. |
| **Venue time ⇒ distinct event** | **Unmeasured** — clock monotonicity and skew have yet to be measured. |
| **Clock** | Replay on `receivedTimestampNs`; event/perp `ts_ms` (or `sending_ts_ms`) is archived in `timestampNs` (`venue_timestamp_ns`); `supports_venue_time`: **no** |
| **Seeding & backfill** | Seeds on the first `orderbook_snapshot` (`feed_waits_for_a_snapshot = true`); **live-only** (no backfill) |
| **Simulation & trading** | **Not yet simulatable** (`QueueModel::for_instrument` returns `None` until live recordings calibrate book-vs-trade lead) · [Kalshi Order Entry](../order-entry/kalshi.md) |
| **Units** | Base units (`BASE_UNIT_VENUES`): event markets use `contract_size = 1.0`; perp/margin markets archive raw wire contract prices/sizes in Avro and normalize to 1 base unit (`price / contract_size`, `size * contract_size`) per segment on replay and on live NATS publish |
| **Config hot-reload** | No — restart the category recorder to pick up new tickers |

::: warning Watch out
- **Authenticated market data:** both Event (`trade-api/ws/v2`) and Perp (`trade-api/ws/v2/margin`) WebSockets require signed `KALSHI-ACCESS-KEY` / `KALSHI-ACCESS-TIMESTAMP` / `KALSHI-ACCESS-SIGNATURE` headers on the HTTP upgrade handshake.
- **Single YES book for event markets:** Kalshi represents binary event books as YES bids (`yes_dollars_fp`) and NO bids (`no_dollars_fp`). `kalshi_recorder` normalizes every event market into a single YES-side book by inverting NO bids at `p_no` into YES asks at `$1.0000 - p_no`.
- **Perp `contract_size` scaling:** Kalshi margin contracts are fractional-sized (e.g. `KXBTCPERP` = `0.0001 BTC` per contract, `KXAAPLPERP` = `0.02` shares). Avro segments archive raw wire values alongside `contract_size` in each segment's `market_definition` header; live NATS publish and per-segment historical replay convert to 1 base unit (`price / contract_size`, `size * contract_size`) so `KALSHI.PERP.BTCUSDP` matches other venues and stays continuous across any contract-size change.
- **Recording and fixtures** — Live testing covered REST market discovery for Events and Perps and a short authenticated Event recording. The checked-in Avro and signal sampling fixtures are reconstructed from the Kalshi schemas. Measuring trade and book timing and characterizing the venue clock still require further data.
- **Live-only:** a stopped recorder leaves a permanent gap that only an independent recording can fill.
:::

## How the Stream Works

### Instruments

- **Native ID:** Kalshi market ticker (`{"category": "event", "ticker": "KXBTC-26DEC31-T100000"}` or `{"category": "perp", "ticker": "KXBTCPERP"}`).
- **Instrument ID:**
  - Event markets: `KALSHI.<TICKER>` (e.g. `KALSHI.KXBTC-26DEC31-T100000`).
  - Perp/margin markets: `KALSHI.PERP.<BASE><QUOTE>P` — stripping `KX` and trailing `PERP`/`FUTURE` (plus any demo version digits), appending `USDP` for USD-quoted equities, crypto, metals, indices, and rolling energy futures (`KXBTCPERP` → `KALSHI.PERP.BTCUSDP`, `KXAAPLPERP` → `KALSHI.PERP.AAPLUSDP`, `KXBRENTFUTURE` → `KALSHI.PERP.BRENTUSDP`), and appending `P` for FX pairs that already include their quote (`KXEURUSDPERP` → `KALSHI.PERP.EURUSDP`, `KXUSDJPYPERP` → `KALSHI.PERP.USDJPYP`). The `PERP.` namespace also prevents event tickers that happen to end in `P` from being misclassified by `is_perp_instrument`.
- **Market definitions:** fetched at startup from `GET /trade-api/v2/markets/{ticker}` (event) or `GET /trade-api/v2/margin/markets/{ticker}` (perp) and embedded under `market_definition` in every segment header (`instrument`, `category`, `ticker`, `kind`, `quote`, `tick_size`, `price_ranges`, `fractional_trading_enabled`, `min_order_size`, `contract_size`, `underlying_multiplier`, `exchange_index`, `market_version`); see [Market Definitions](../../architecture/market-definitions.md).

### Book

- **Event markets (`KALSHI_CATEGORY=event`):**
  - `orderbook_snapshot` delivers `yes_dollars_fp` and `no_dollars_fp` (`[price, qty]` fixed-point decimal strings).
  - `orderbook_delta` delivers signed `delta_fp` on `side: "yes" | "no"` at `price_dollars`.
  - `kalshi_recorder` maintains an exact fixed-point `KalshiLocalBook` (`1e-4` dollar ticks, `1e-2` contract lots), inverting `no` levels to YES asks at `1.0000 - price`, and archives/publishes post-delta absolute level sizes through the shared `LevelPayload` normalizer so live NATS output matches replay byte for byte.
- **Perp/margin markets (`KALSHI_CATEGORY=perp`):**
  - `orderbook_snapshot` delivers `bid` and `ask` arrays, and `orderbook_delta` delivers signed `delta` on `side: "bid" | "ask"` at `price` (dollars per contract).
- Every minute the recorder archives a full `Snapshot` for each seeded market and publishes it to NATS for late subscribers. The live snapshot retains the last real book update’s receive time so a frozen book stays stale.

### Trades and book alignment

- **Event trades (`trade`):** carry `trade_id`, `yes_price_dollars`, `count_fp`, `taker_book_side` (`"bid"` / `"ask"`) or `taker_side` (`"yes"` / `"no"`), `is_block_trade`, and `ts_ms` / `ts`.
- **Perp trades (`trade`):** carry `trade_id`, `price`, `count`, `taker_side` (`"bid"` / `"ask"` / `"buy"` / `"sell"`), `is_block_trade`, and `ts_ms`.
- **Book vs. trades & simulation:** `trades_lead_the_book` is `false` and `QueueModel::for_instrument` returns `None` until live recordings are collected and measured.

### Clock and latency

- **Replay clock:** `receivedTimestampNs` (recorder socket-read time via `ReadStamped` in `recorder_websocket.rs`).
- **Venue clock:** `ts_ms` (falling back to `ts` or `sending_ts_ms`, or `receivedTimestampNs` when absent) is archived in `timestampNs` (`venue_timestamp_ns`); `sending_ts_ms` is preserved in `eventTimestampNs`.
- **Venue time:** `supports_venue_time` is `false` because the simulator has no fill model for Kalshi.

## Gaps and Validity

- **Per-subscription sequence tracking:** Kalshi assigns monotonic `seq` per subscription `sid`. On any gap (`seq > prev + 1`), `kalshi_recorder` clears and unseeds the affected local books, emits an empty `Snapshot` unseed marker (so downstream consumers mark the book unseeded), and sends `update_subscription` with `action: "get_snapshot"` to reseed.
- **Seeding:** `feed_waits_for_a_snapshot` is `true`; consumers seed on the first non-empty `Snapshot`.
- **Heartbeats & disconnects:** sends WebSocket pings every 15 s and exits on close, read error, or silence beyond `DEFAULT_SILENCE_LIMIT` so systemd restarts it.
- **Feed validity** (unseeded, stale, crossed, gapped) follows [Feed Validity](../../architecture/feed-validity.md).

## Simulation

The simulator cannot match orders on receive time or on [venue time](../../concepts/execution-and-simulator-semantics.md#venue-time). Kalshi has
live order entry, but the simulator has no queue model until recordings establish
how far the book can lead trades. The feed can still drive Signals in strategy
simulation.

## Recording and Development

Shared recorder runtime settings, supervision, and spool rules: [Live Recording Setup](../../operations/recorder-setup/README.md).

### Configuration

- **Binary & code:** `kalshi_recorder` (`crates/market_data_recorder/src/bin/kalshi_recorder.rs`), recorder in `crates/market_data/src/kalshi.rs`, market definitions in `crates/venues/src/kalshi/mod.rs`, replay in `crates/market_data/src/replay/kalshi.rs`.
- **One systemd unit per category** (`kalshi-event` with `KALSHI_CATEGORY=event` and `kalshi-perp` with `KALSHI_CATEGORY=perp`):

  ```json
  {
    "name": "kalshi-event",
    "binary": "kalshi_recorder",
    "extra_env": { "KALSHI_CATEGORY": "event" },
    "instruments": [
      { "category": "event", "ticker": "KXBTC-26DEC31-T100000" }
    ]
  }
  ```

  ```json
  {
    "name": "kalshi-perp",
    "binary": "kalshi_recorder",
    "extra_env": { "KALSHI_CATEGORY": "perp" },
    "instruments": [
      { "category": "perp", "ticker": "KXBTCPERP" }
    ]
  }
  ```

- **Environment variables:**

  | Variable | Default | Notes |
  | --- | --- | --- |
  | `KALSHI_CATEGORY` | `event` | Recorder category (`event` or `perp`) |
  | `KALSHI_ENV` | `prod` | `prod` or `demo` (alias: `KALSHI_ENVIRONMENT`) |
  | `KALSHI_API_KEY_ID` | *(required)* | Kalshi API key ID (`KALSHI-ACCESS-KEY`; alias: `KALSHI_API_KEY`) |
  | `KALSHI_PRIVATE_KEY_PEM` | *(required)* | PEM-encoded Ed25519 or RSA private key (aliases: `KALSHI_PRIVATE_KEY`, `KALSHI_PRIVATE_KEY_PATH`) |
  | `KALSHI_REST_URL` | *(per env)* | Optional REST base URL override |
  | `KALSHI_WS_URL` | *(per env/category)* | Optional WebSocket URL override |

::: details Local smoke-test command
```bash
printf '{"instruments":[{"category":"event","ticker":"KXBTC-26DEC31-T100000"}]}\n' > /tmp/kalshi-recorded.json
KALSHI_CATEGORY=event \
KALSHI_API_KEY_ID=... \
KALSHI_PRIVATE_KEY_PATH=/path/to/kalshi.pem \
MARKET_DATA_ROOT=/tmp/kalshi-md \
MARKET_DATA_SEGMENT_SPOOL=none \
MARKET_DATA_RECORDED_INSTRUMENTS=/tmp/kalshi-recorded.json \
RUN_SECONDS=15 \
cargo run -p monte-market-data-recorder --bin kalshi_recorder
```
:::

### Output

```text
MARKET_DATA_ROOT/kalshi/<category>/events/<market_dir>/YYYY/MM/DD/<segment_start_ns>_<segment_end_ns>.avro
```

- **Schema:** [kalshi_market_event.avsc](../../../crates/market_data/schemas/kalshi_market_event.avsc).

### Venue documentation

- [Kalshi API Reference](https://docs.kalshi.com)
- [Kalshi WebSocket Market Data](https://docs.kalshi.com/websockets/orderbook-updates)
- [Kalshi Margin / Perpetuals API](https://docs.kalshi.com/margin/overview)
