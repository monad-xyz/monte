# Tardis.dev Historical Backfill (`trds`)

Historical tick-level L2 order book, `book_ticker` BBO, and trade backfills from [Tardis.dev](https://tardis.dev/) for all 13 crypto venues `monte` supports (**Binance**, **Bitget**, **Bybit**, **Coinbase**, **Crypto.com**, **Gate.io**, **Hyperliquid**, **Kraken**, **KuCoin**, **Lighter**, **OKX**, **Polymarket**, and **Upbit**), stored under dedicated colo `trds` with `monte`'s canonical instrument IDs.

| | |
| --- | --- |
| **Products & IDs** | Canonical `monte` symbols across all 13 venues: `BINANCE.*`, `BITGET.*`, `BYBIT.*`, `CDC.*`, `COINBASE.*`, `GATE.*`, `HYPERLIQUID.*`, `KRAKEN.*`, `KUCOIN.*`, `LIGHTER.*`, `OKX.*`, `POLYMARKET.*`, `UPBIT.*` |
| **Book** | Incremental L2 (`incremental_book_L2`) overlaid with native BBO (`book_ticker`), plus 1-minute periodic snapshots written during backfill |
| **Trades vs. book** | Inherits the underlying venue's `SourceExchange` rules |
| **Per-event updates** | L2 updates grouped per `(local_timestamp, is_snapshot)`; `book_ticker` overlaid by exchange `timestampNs` freshness |
| **Clock** | Replay on `receivedTimestampNs` (**Tardis's collector clock**, e.g. GCP `asia-northeast1` Tokyo for Asian venues, not our `fal`/`tok` hosts); exchange `timestampNs` preserved |
| **Seeding & backfill** | Backfill seeds from `00:00 UTC` of the start day and writes 1-minute snapshots into `events/`, so replay seeds close to any start time |
| **Simulation & trading** | Uses the underlying venue's queue model, fee schedule, and contract multipliers (backfill-only; no live Tardis recorder) |
| **Units** | Venue-native units archived (`GATE.*P`, `KUCOIN.*P`, and `OKX.*P` contract counts scaled automatically at replay via `instrument-metadata.json`; all other supported venues are base-unit sized) |
| **Colo** | Dedicated `trds` colo (`/data/market_data/trds`, `trds/market-data/v1/`) so Tardis collector clocks never mix with live `fal`/`tok` recordings |

::: warning Watch out
- **Collector clock is Tardis's, not `fal`/`tok`:** Tardis's `local_timestamp` reflects arrival at Tardis's collectors. Keep Tardis segments in colo `trds` so live colos never mix collector clocks.
- **Historical depth depends on Tardis billing interval:** Monthly Tardis plans include 4 months of history; yearly plans include 4+ years. First day of every UTC month is downloadable without an API key (used for tests and smoke runs).
- **Coinbase ToS restrictions:** Tardis's Coinbase data requires the **All Exchanges** plan and carries Coinbase market data license restrictions (including a ban on AI/ML training and redistribution).
- **Only linear perps, spot, and prediction markets are supported:** Dated delivery futures (`BTCUSDT_260626`), Bitget coin-M (`BTCUSD_CM`), Bybit inverse perps (`BTCUSD`), Gate USD inverse perps (`BTC_USD`), KuCoin inverse perps (`ETHUSDM`), and OKX USD-margined inverse swaps (`BTC-USD-SWAP`) are refused at resolution time to match `monte`'s native venue resolvers.
:::

## How the Feed Works

### Instruments

`tardis_backfill` resolves each `(exchange, symbol)` entry in `MARKET_DATA_RECORDED_INSTRUMENTS` against `GET https://api.tardis.dev/v1/exchanges/{exchange}` (so historically delisted markets still resolve) and maps it onto `monte`'s canonical `InstrumentId`:

| Tardis `exchange` | `monte` Venue | Kind | Example Tardis `symbol` | Canonical `InstrumentId` |
| --- | --- | --- | --- | --- |
| `binance` | `BINANCE` | Spot | `BTCUSDT` | `BINANCE.BTCUSDT` |
| `binance-futures` | `BINANCE` | Linear Perp | `BTCUSDT` | `BINANCE.BTCUSDTP` |
| `bitget` | `BITGET` | Spot | `BTCUSDT` | `BITGET.BTCUSDT` |
| `bitget-futures` | `BITGET` | Linear Perp | `BTCUSDT` | `BITGET.BTCUSDTP` |
| `bybit-spot` | `BYBIT` | Spot | `BTCUSDT` | `BYBIT.BTCUSDT` |
| `bybit` | `BYBIT` | Linear Perp | `BTCUSDT` | `BYBIT.BTCUSDTP` |
| `coinbase` | `COINBASE` | Spot | `BTC-USD` | `COINBASE.BTCUSD` |
| `crypto-com` | `CDC` | Spot / Perp | `BTC_USDT`, `BTCUSD-PERP` | `CDC.BTCUSDT`, `CDC.BTCUSDP` |
| `gate-io` | `GATE` | Spot | `BTC_USDT` | `GATE.BTCUSDT` |
| `gate-io-futures` | `GATE` | Linear Perp | `BTC_USDT` | `GATE.BTCUSDTP` |
| `hyperliquid` | `HYPERLIQUID` | Perp / Spot | `BTC`, `@107`, `PURR-USDC`, `XYZ-TSLA` | `HYPERLIQUID.BTCUSDCP`, `HYPERLIQUID.HYPEUSDC`, `HYPERLIQUID.PURRUSDC`, `HYPERLIQUID.XYZ.TSLAUSDCP` |
| `kraken` | `KRAKEN` | Spot | `BTC-USD` | `KRAKEN.BTCUSD` |
| `kucoin` | `KUCOIN` | Spot | `BTC-USDT` | `KUCOIN.BTCUSDT` |
| `kucoin-futures` | `KUCOIN` | Linear Perp | `XBTUSDTM` | `KUCOIN.BTCUSDTP` |
| `lighter` | `LIGHTER` | Perp / Spot | `0` (numeric `market_id`) | `LIGHTER.ETHUSDCP` |
| `okex` | `OKX` | Spot | `BTC-USDT` | `OKX.BTCUSDT` |
| `okex-swap` | `OKX` | Linear Perp | `BTC-USDT-SWAP` | `OKX.BTCUSDTP` |
| `polymarket` | `POLYMARKET` | Prediction | `<token_id>` | `POLYMARKET.<SLUG>_<OUTCOME>_<HASH8>` |
| `upbit` | `UPBIT` | Spot | `KRW-BTC` | `UPBIT.BTCKRW` |

Opaque-ID venues also query their public metadata APIs: Hyperliquid `@index` spot & builder-dex perps (`HYPERLIQUID_INFO_URL`), Lighter numeric `market_id`s (`LIGHTER_REST_URL`), and Polymarket outcome `token_id`s (`POLYMARKET_GAMMA_URL`, which resolves closed/historical markets too). Every segment header embeds its `market_definition` JSON so replay and the catalog need no external config.

### Book

- **Inputs:** Tardis's downloadable CSV datasets (`incremental_book_L2`, `trades`, and `book_ticker`).
- **Seeding:** Tardis emits full L2 snapshots at `00:00 UTC` (and on collector reconnects). `tardis_backfill` streams from `00:00 UTC` of the first day to seed a `LocalBook`, writes a seed `Snapshot` at `WRITE_START_NS`, and writes a periodic `Snapshot` every 60 seconds into `events/`.
- **BBO overlay:** Because `incremental_book_L2` is throttled on several venues (e.g. 100 ms on Binance and post-May-2026 OKX; 500 ms–5 s on pre-Dec-2026 Hyperliquid) while `book_ticker` comes from native fast BBO channels, `TardisBookState` overlays fresher `Bbo` updates onto the canonical L2 book using exchange `timestampNs`, keeps the book uncrossed, and reconciles overlaid prices back to the canonical book once L2 depth catches up.

### Trades and book alignment

- Trades come from Tardis's `trades` CSV dataset with aggressor `side` (`buy`/`sell`), `price`, `size`, and optional `tradeId`.
- All three CSV streams (`incremental_book_L2`, `book_ticker`, `trades`) are stream-merged in monotonic `(receivedTimestampNs, timestampNs, sort_rank)` order in O(book) memory.

### Clock and latency

- **Replay clock:** `receivedTimestampNs` (`local_timestamp` in µs × 1,000).
- **Venue clock:** `timestampNs` (`timestamp` in µs × 1,000), exposed as `venue_timestamp_ns`.
- **Measured receive-time offset vs. Tokyo live recordings:** Matched on BTC public trades (`2026-12-12 00:15–00:30 UTC`) against a live recorder in Tokyo. Sign convention is `tokyo_recv − tardis_recv` in ms (**negative** means the Tokyo recorder received the trade earlier; **positive** means Tardis received it earlier).

  | Venue / Sub-exchange | Tardis ID | `tokyo − tardis` p25 (ms) | **p50 (ms)** | p75 (ms) | `tokyo − venue` p50 (ms) | `tardis − venue` p50 (ms) |
  | --- | --- | ---: | ---: | ---: | ---: | ---: |
  | Binance Spot | `binance` | −1.15 | **−1.03** | −0.16 | +2.10 | +2.26 |
  | Binance USDS-M Perp | `binance-futures` | −2.00 | **−1.84** | −1.67 | +1.68 | +3.51 |
  | Bitget Spot | `bitget` | −2.04 | **−0.51** | +3.34 | +12.98 | +11.86 |
  | Bitget Perp | `bitget-futures` | −10.09 | **−3.67** | −1.50 | +11.46 | +16.84 |
  | Bybit Spot | `bybit-spot` | −2.34 | **−2.11** | −1.91 | +5.29 | +7.39 |
  | Bybit Linear Perp | `bybit` | −7.94 | **−7.73** | −7.51 | +5.49 | +13.21 |
  | Gate Spot | `gate-io` | −2.92 | **−2.51** | −1.81 | +1.64 | +4.76 |
  | Gate Perp | `gate-io-futures` | −2.21 | **−1.14** | +0.29 | +8.95 | +10.31 |
  | Hyperliquid Perp | `hyperliquid` | −10.12 | **−2.26** | −1.69 | +245.69 | +251.08 |
  | Lighter Perp | `lighter` | −1.41 | **−0.76** | +0.35 | +4.67 | +55.20\* |
  | OKX Spot | `okex` | −8.36 | **−7.60** | −6.91 | +4.35 | +11.91 |
  | OKX Swap | `okex-swap` | −50.13 | **−49.49** | −48.98 | +3.98 | +53.54 |
  | Upbit Spot | `upbit` | −0.45 | **+1.13** | +9.42 | +95.86 | +92.22 |

  \*Lighter's Tardis `timestamp` field carries a coarser millisecond timestamp rather than the microsecond trade match time; `tokyo_recv − tardis_recv` is unaffected.

  - **Non-Tokyo venues:** Tardis records Coinbase (`coinbase`) and Kraken (`kraken`) close to those exchanges rather than in Tokyo, so Tardis leads a Tokyo recorder by **+106 ms** median on Coinbase (p25 +81.2, p75 +131.5) and **+112 ms** median on Kraken (p25 +109.2, p75 +117.2).
  - **OKX Swap note:** Unlike OKX Spot (−7.6 ms), Tardis's `okex-swap` feed trails a Tokyo recorder by a steady **~49.5 ms** (IQR 1.2 ms), indicating its collector for `okex-swap` sits farther from OKX's matching engine or subscribes to a higher-latency stream.

## Gaps and Validity

- **Daily reconnect gap:** Tardis re-subscribes WebSockets at `00:00 UTC` each day to record fresh snapshots (typically a 300–3000 ms gap).
- **Optional `book_ticker` / `trades`:** On historical dates before a venue's `book_ticker` dataset existed (HTTP 404), `tardis_backfill` skips `book_ticker` cleanly and continues with `incremental_book_L2` + `trades`.
- **Feed validity** follows the shared rules in [Feed Validity](../../architecture/feed-validity.md).

## Recording and Development

### Configuration

- **Binary:** `tardis_backfill` (`crates/market_data_backfill/src/bin/tardis_backfill.rs`).
- **Recorded instruments file (`MARKET_DATA_RECORDED_INSTRUMENTS`):**

  ```json
  {
    "instruments": [
      { "exchange": "binance", "symbol": "BTCUSDT" },
      { "exchange": "binance-futures", "symbol": "BTCUSDT" },
      { "exchange": "bybit-spot", "symbol": "BTCUSDT" },
      { "exchange": "bybit", "symbol": "BTCUSDT" },
      { "exchange": "okex", "symbol": "BTC-USDT" },
      { "exchange": "okex-swap", "symbol": "BTC-USDT-SWAP" },
      { "exchange": "hyperliquid", "symbol": "BTC" }
    ]
  }
  ```

- **Environment variables:**

  | Variable | Required | Default | Notes |
  | --- | --- | --- | --- |
  | `TARDIS_API_KEY` | No* | *(none)* | Required for paid dates; omit for free 1st-of-month UTC sample days |
  | `TARDIS_API_URL` | No | `https://api.tardis.dev/v1` | Metadata API base URL |
  | `TARDIS_DATASETS_URL` | No | `https://datasets.tardis.dev/v1` | Datasets base URL (also accepts `file:///path` for local fixtures/tests) |
  | `HYPERLIQUID_INFO_URL` | No | `https://api.hyperliquid.xyz/info` | Used when resolving Hyperliquid `@index` spot or builder-dex symbols |
  | `LIGHTER_REST_URL` | No | `https://mainnet.zklighter.elliot.ai` | Used when resolving Lighter numeric `market_id` symbols via `orderBooks` |
  | `POLYMARKET_GAMMA_URL` | No | `https://gamma-api.polymarket.com` | Used when resolving Polymarket CLOB `token_id` symbols |
  | `MARKET_DATA_RECORDED_INSTRUMENTS` | Yes | *(none)* | Path to JSON file listing `{ "exchange", "symbol" }` entries |
  | `MARKET_DATA_SEGMENT_SPOOL` | Yes | *(none)* | Spool directory, or `none` for unregistered/local runs |

### Output

```text
MARKET_DATA_ROOT/   # e.g. /data/market_data/trds
  tardis/
    <tardis_exchange>/
      events/<tardis_symbol>/YYYY/MM/DD/<segment_start_ns>_<segment_end_ns>.avro
```

- **Schema:** [tardis_market_event.avsc](../../../crates/market_data/schemas/tardis_market_event.avsc) (`io.tardis.marketdata.v1`).
- **Colo setup:** Add `trds,"Tardis.dev historical backfill"` to your installation's `deploy/colos.csv` so catalog upload, manifests, and `HistoricalResearchConfig(colo="trds")` recognize it.

### Backfill

Use `scripts/market_data/backfill.py` for the standard stage → verify → promote workflow (see [Data Backfill — Tardis](../../operations/data-backfill/README.md#tardis)):

```bash
MARKET_DATA_RECORDED_INSTRUMENTS=/path/to/tardis-instruments.json \
PYTHONPATH=src python3 scripts/market_data/backfill.py run \
  --exchange tardis \
  --start 2026-12-01T00:00:00Z \
  --end 2026-12-01T01:00:00Z \
  --market-data-root /data/market_data/trds \
  --segment-seconds 900
```

### Gap-filling live recordings with `trds`

To fill missing 15-minute segments (or unrecorded instruments) in a primary colo's recordings (`tok`, `fal`, etc.) from the `trds` archive at replay time:

- **Colo-to-colo timestamp shifting:** Each Tardis exchange is mapped to the colo where Tardis records it via `get_tardis_colo_for_exchange(exchange)` (`tok` for Tokyo-native exchanges + Upbit, `nova` for Coinbase, `lon` for Kraken and Polymarket), and inter-colo one-way propagation latency comes from `get_latency_between(colo0, colo1)` (e.g. `tok ↔ nova = 106 ms`, `tok ↔ lon = 112 ms`, `tok ↔ fal = 118 ms`, `fal ↔ nova = 45 ms`, `fal ↔ lon = 12 ms`).
  - When replaying `trds` into `target_colo`, the reader queries Tardis at `[start_ns - shift_ns, end_ns - shift_ns)` and shifts emitted packet receive timestamps forward by `+shift_ns` (leaving `venue_timestamp_ns` untouched) to simulate local recording in `target_colo`.
- **Python research config:** Set `fallback_colos=["trds"]` on `HistoricalResearchConfig(colo="tok", fallback_colos=("trds",), ...)` (works for any known primary colo in `tok`, `fal`, `nova`, `lon`).
  - `prefetch` fetches `trds` segments only for uncovered gaps in the primary catalog (shifted to Tardis recording time). Fallback is **archive-only**: if `trds` is also missing a gap, prefetch and replay fail with the exact `scripts/market_data/backfill.py run --exchange tardis ...` command needed to populate it.
- **Rust replay binaries:** Pass `MARKET_DATA_FALLBACK_ROOT=/data/market_data/trds` and `MARKET_DATA_COLO=<primary_colo>` (set automatically by `HistoricalResearchClient.sample_signals` and `RemoteHistoricalResearchClient`). At each `primary ↔ tardis_fallback` boundary, `HistoricalMarketDataReader` folds pre-boundary seed state into a single `BookSnapshot` at the transition timestamp so timestamps stay monotonic and the book stays seeded.
- **Provenance manifest:** Set `MARKET_DATA_PROVENANCE_PATH=/path/to/source_manifest.json` (written automatically to `<output_path>.source_manifest.json` by `HistoricalResearchClient.sample_signals` and to `source_manifest.json` in the simulation output directory by `StrategySimulation.run` / `StrategySimulationBatch.run`) to record the exact coalesced `(source, colo, recording_colo, start_ns, end_ns, shift_ns)` spans replayed for every instrument.


