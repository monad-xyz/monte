# Pendle Limit Order Book (PENDLELOB) Market Data

Pendle's off-chain limit order book for a V2 market, recorded from its public Socket.IO stream (`wss://api-v2.pendle.finance/socket.io/`), with the on-chain fills.

A market has **one** book, in which makers quote an implied yield rather than a price. Both its Principal Token (`PT`) and its Yield Token (`YT`) trade against it. Monte shows that book as it is: a level's price is a yearly yield, so `0.048` means 4.8%, and its size is in `PT` or `YT`. To get a token price, use [`PriceFromApy`](../../signals/price-from-apy.md):

```python
from monte.signals import Microprice, PriceFromApy

BOOK = "PENDLELOB.1.USDAT_14JAN2027_4CCF6D"
EXPIRY_S = 1_799_884_800  # 2027-01-14T00:00:00Z

rate = Microprice(BOOK, exclude_own_orders=True)
pt_price = PriceFromApy(rate, expiry_s=EXPIRY_S)
yt_price = PriceFromApy(rate, expiry_s=EXPIRY_S, is_yt_price=True)
```

A simulated Strategy sends its orders in `PT` or `YT`, at token prices, and they execute against this book. See [Simulation](#simulation).

| | |
| --- | --- |
| **Products & IDs** | One instrument per market: `PENDLELOB.<chain ID>.<ASSET>_<DDMMMYYYY>_<ADDR6>`, e.g. `PENDLELOB.143.SUSDE_28JAN2027_9BF15C`. Orders and positions name its token: `PENDLELOB.<chain ID>.<PT\|YT>_<ASSET>_<DDMMMYYYY>_<ADDR6>` |
| **Chains** | Ethereum (`1`), BNB Smart Chain (`56`), Monad (`143`), X Layer (`196`), HyperEVM (`999`), Robinhood Chain (`4663`), Base (`8453`), Plasma (`9745`), Arbitrum One (`42161`) |
| **Book** | The full book, pushed every few seconds, with implied APYs rounded to `precision_decimal` (`0` to `3`, default `3` = `0.001%` = `0.1 bp`). Limit orders only (`includeAmm = false`); uncapped (`caps_book_depth = false`) |
| **Trades vs. book** | **Optional on-chain `OrderFilledV2` fills.** Socket.IO sends books only. When a chain RPC is configured or `PENDLE_LOB_ENABLE_FILLS=true`, the recorder also watches the limit router's fills (`trades_lead_the_book = false`). [RPI trades](../../checklists/new-market-data-source.md#rpi-trades): none. The contract has no such order type |
| **Per-event updates** | **Fills only.** Each fill has its own row; books arrive as periodic full images |
| **Same-event correlation** | **Fills carry `transactionHash`, `logIndex` and `orderHash`.** Books carry no sequence number or order ID |
| **Venue time ⇒ distinct event** | **No** (Socket.IO frames have no server timestamp and multiple fills can share a block timestamp) |
| **Clock** | `receivedTimestampNs` (when the recorder received the event, never decreasing within a market); `supports_venue_time`: **no** |
| **Seeding & backfill** | Seeds on the first non-empty book snapshot (`feed_waits_for_a_snapshot = true`); **live-only** (no backfill) |
| **Simulation & trading** | **Simulates `PT` and `YT` orders on the market's book** (levels keyed by yield, on receive time; `fees_bps` must give the taker fee) · No order entry |
| **Units** | The archive keeps raw integer token amounts. The book uses natural token units, with an implied yield as the price (`0.05` is 5% a year). `PT` and `YT` orders, fills and PnL are in the `accountingAsset`, with prices in `(0, 1)`. Listed in `BASE_UNIT_VENUES`; no `instrument-metadata.json` entry is needed. |
| **Config hot-reload** | No (restart `monte-recorder-<name>` after editing `instruments`) |

::: warning Watch out
- **Pure limit orders only (`includeAmm = false`):** `PENDLELOB` carries only off-chain Pendle limit orders and excludes on-chain AMM liquidity. Combine `PENDLELOB.*` with [`PENDLE.*`](pendle.md) when you need both the limit order book and the on-chain AMM curve side by side without double-counting depth.
- **Run one service for all markets.** Each `order-book` event omits the market and chain, so the recorder opens one socket per market. A connection failure restarts all markets together. A venue-wide archive lock prevents a second writer.
- **Books and fills arrive separately:** Pendle's Socket.IO stream sends books with no server timestamp. Fills come from the chain, over RPC. Both are archived in one file per market, in the order the recorder received them.
- **The book can stay crossed.** Pendle never matches two makers, so their orders can overlap, for days on some markets. Monte keeps such a book as sent. The Feed reports it as crossed and holds strategies until it uncrosses, and `Midpoint` and `Microprice` are invalid meanwhile. A locked book (`best_bid == best_ask`) is valid.
- **Use sizes, not notionals, on the yield book.** A level's price is a yield, so price times size is not an amount of money. `PriceForNotional` and the `notional` trade attributes are meaningless there. Use `PriceForSize` and `signed_quantity`: 1 `PT` or `YT` is a claim on 1 unit of the `accountingAsset`.
- **`caps_book_depth` is `false`:** a yield of 4% is a price of `0.04`, where bps-based depth capping would drop most levels.
- **Book snapshots are not order-flow impulses:** every frame is a full `BookSnapshot`. `PassiveOFIImpulse` treats a book snapshot as a resync and does not score it as passive flow, so on `PENDLELOB` that signal stays at 0 when the resting book changes. Book-state signals (`BookField`, `Midpoint`, `Microprice`, `PriceForNotional`, `PriceForSize`, `PriceForRestingQuantity`) update on each image; `ImpliedApy` and `TimeToExpiry` recompute from the graph clock (`now_ns`).
- **Live-only:** a stopped recorder leaves a permanent gap that cannot be backfilled from Pendle's API.
:::

Related venue page for on-chain AMM liquidity on the same markets: [Pendle V2 AMM (PENDLE)](pendle.md).

## How the Feed Works

### Instruments

The recorder resolves each market at startup from Pendle's public REST API (`GET https://api-v2.pendle.finance/core/v1/{chain_id}/markets/{market_address}`) with no EVM RPC endpoint required.

For example, this recorder entry selects the `sUSDe` market on Monad maturing on 28 January 2027:

```json
{"chain_id": 143, "market_address": "0x9bf15c1824a4158d6f9c4ba8a19819e700f5e88b"}
```

It resolves to `PENDLELOB.143.SUSDE_28JAN2027_9BF15C`. An entry can also set `precision_decimal`, and `expected_instrument` to stop the recorder if the market resolves to another ID.

Each instrument ID follows the form `PENDLELOB.<chain_id>.<ASSET>_<DDMMMYYYY>_<ADDR6>`:

- `<ASSET>` is the sanitized `SY.symbol()` with leading `SY-` and trailing `-scaled18` stripped, the same rule as [`PENDLE`](pendle.md#instruments).
- `<DDMMMYYYY>` is `expiry` formatted in UTC.
- `<ADDR6>` is the first six hex digits after `0x` in `market_address`, uppercased. This reduces the chance of an ID collision when multiple pools share the same asset and expiry. Two addresses can still share the same prefix.

::: details Updating an entry written for the PT and YT books
The recorder refuses `kind`, `expected_pt_instrument` and `expected_yt_instrument`. Merge a market's entries into one, remove those keys, and drop `PT_` or `YT_` from `expected_instrument`:

```json
{"chain_id": 143, "market_address": "0x9bf15c1824a4158d6f9c4ba8a19819e700f5e88b", "expected_instrument": "PENDLELOB.143.SUSDE_28JAN2027_9BF15C"}
```
:::

Startup validation checks:

- **Chain allowlist:** `chain_id` must be one of `1` (Ethereum), `56` (BNB Smart Chain), `143` (Monad), `196` (X Layer), `999` (HyperEVM), `4663` (Robinhood Chain), `8453` (Base), `9745` (Plasma), or `42161` (Arbitrum One). One unit can record markets on multiple chains.
- **Limit-order whitelist:** `isWhitelistedLimitOrder` must be `true` in the REST market response.
- **Decimals check:** `pt.decimals`, `yt.decimals`, and `accountingAsset.decimals` must agree (and be at most `38`), matching Pendle's wire convention where `pySize` and `notionalSize` both use raw scale `10^pt_decimals`.
- **Precision check:** `precision_decimal` must be an integer in `0..=3` (default `3`, corresponding to `0.001%` = `0.1 bp` implied-APY bucket resolution). Pendle documents no other values. The instrument ID does not include it, so each market is listed once.
- **Market definitions:** embedded in every segment header under `market_definition` (`schema_version`, `instrument`, `chain_id`, `market_address`, `sy_address`, `pt_address`, `yt_address`, `accounting_asset_address`, `pt_symbol`, `sy_symbol`, `accounting_asset_symbol`, `pt_decimals`, `sy_decimals`, `accounting_asset_decimals`, `expiry`, `precision_decimal`). See [Market Definitions](../../architecture/market-definitions.md).

### Book

For each market, the recorder connects to `wss://api-v2.pendle.finance/socket.io/?EIO=4&transport=websocket`, joins namespace `/pendle-v2`, and sends `["subscribe","market:<chain_id>-<market_address>:order-book:precision-<precision_decimal>"]`.

Each `order-book` snapshot must include at least one of the following arrays. An explicit empty array counts as a snapshot. An event missing both fields is malformed and ends the recorder.

- `longYieldEntries`: makers offering to buy `YT` (equivalently sell `PT`).
- `shortYieldEntries`: makers offering to sell `YT` (equivalently buy `PT`).

Each entry is archived as sent, in Pendle's order, including repeated rates and zero sizes:

| Field | Meaning |
| --- | --- |
| `impliedApy` | The level's implied APY as a fraction (`0.05` is 5%), rounded to the room's precision: down on the long side, up on the short side |
| `pySize` | `PT` or `YT` quantity, in raw units of `10^-pt_decimals` |
| `notionalSize` | What that much `PT` costs at the orders' own rates, in raw units of the `accountingAsset` |
| `incentiveQualifiedPySize` | The part of `pySize` that Pendle counts toward [maker rewards](#maker-rewards) |

For example, this long side entry from Monad `sUSDe` offers 1,000 `PT` at an implied APY of 4.77%:

```json
{"impliedApy": 0.0477, "pySize": "1000000000000000000000", "notionalSize": "994577000000000000000"}
```

**The rate stays fixed while the price drifts.** `notionalSize / pySize` is the level's average `PT` price (0.994577 here) at the time Pendle computed it, and the `YT` price is 1 minus that. Pendle recomputes `notionalSize` about every 180 s as maturity approaches, so the price of an untouched order moves while its `impliedApy` does not. Working the rate back from the price needs the time Pendle used, which the message does not give. That is why the recorder keeps `impliedApy`.

A book arrives about every 5 seconds per market.

#### The book in the Feed

The live stream and replay turn each message into the same book:

| | Side | Best level |
| --- | --- | --- |
| `longYieldEntries`: makers buying `YT` or selling `PT` | **Bids**: they buy yield | Highest yield |
| `shortYieldEntries`: makers selling `YT` or buying `PT` | **Asks**: they sell yield | Lowest yield |

Entries at the same yield are summed. An entry with no size or no `impliedApy` is left out.

For example, USDat on Ethereum showed a 3.88% bid and a 4.80% ask on 2 January 2027. A taker buying `YT` lifts the 4.80% ask. So does a taker selling `PT`: a high yield is a low `PT` price. With 11.7 days left, the two sides were a `PT` bid at 0.99850 (from the yield ask) and a `PT` ask at 0.99878 (from the yield bid).

#### PT and YT books in older recordings

Recordings with a `_pt` or `_yt` directory hold prices computed when they were
recorded, without the rates. This version of Monte cannot replay them: to read
one, use the version that recorded it.

### What the book does not show

A Pendle limit order is a signed offer that Pendle serves off chain. It locks no funds, and the book can lag behind what a taker can really fill. We measured this on Monad USDat with small orders of our own between 24 and 26 December 2026, reading the book about every 12 s:

| Event | In the book |
| --- | --- |
| New order | Shown after 1 to 12 s |
| On-chain cancel | Level still shown 20, 160 and 172 s later (three cancels), in line with the 180 s refresh of the prices |
| Expiry | Level gone about 3 to 6 minutes before the order expired (two orders) |

- **Unfunded orders stay visible.** An order whose maker no longer has the balance or the allowance cannot fill, but the book still shows it. The displayed quantity ahead of an order can therefore be too large, in the archive as in the simulator.
- **The taker chooses the orders.** The contract fills the orders a taker passes and enforces no priority. Of 3,244 decoded fill transactions, 84% went through Pendle's router. The best rate usually goes first. On Monad, 97% of the better-priced orders that takers skipped had almost no balance or allowance left.
- **Age does not decide at one rate.** On Monad, filling the smaller orders whole before the largest one explains 28 of 34 cases, and filling the oldest first explains 15. The book does not show individual orders, so the simulator cannot apply that rule. It puts our order behind the quantity shown at its level, or in front of it with [`PendleFrontQueue`](../../concepts/simulator-fill-model/level-venues.md#pendle-lob-apy-keyed-levels). Run both to see how much a result depends on that place.

### Trades and book alignment

Pendle's Socket.IO server publishes book snapshots only. Limit-order fills settle on chain through Pendle's deterministic `PendleLimitRouter` proxy (`0x000000000000c9b3e2c3ec88b1b4c0cd853f4321` on all nine supported chains), emitting `OrderFilledV2`.

Each `OrderFilledV2` log becomes one `Fill` row holding the log's own fields, with amounts as raw integers. `timestampNs` is the block time.

- **Enabling fill ingestion:** by default (`PENDLE_LOB_ENABLE_FILLS` unset), the recorder watches `OrderFilledV2` on any recorded chain whose HTTP RPC environment variable is set (`ETHEREUM_RPC_URL`, `BSC_RPC_URL`, `RPC_URL` on Monad, `XLAYER_RPC_URL`, `HYPEREVM_RPC_URL`, `ROBINHOOD_RPC_URL`, `BASE_RPC_URL`, `PLASMA_RPC_URL`, or `ARBITRUM_RPC_URL`). Set `PENDLE_LOB_ENABLE_FILLS=true` to require fill watching across every recorded chain (falling back to each chain's default public RPC when its env var is unset), or `PENDLE_LOB_ENABLE_FILLS=false` to disable fill watching completely.
- **RPC requirements for fills:** the watcher treats an empty `eth_getLogs` answer as a block without fills. A load-balanced endpoint can silently lose fills if a lagging replica answers `[]` for a block hash it does not know, instead of an error. Public endpoints can also rate-limit the per-block requests (`429`). Point each chain's HTTP RPC variable at a single dedicated node when fills matter, above all `RPC_URL` on Monad and `BASE_RPC_URL` on Base.
- **Startup checks and liveness:** each active chain fill watcher verifies `eth_chainId` against the configured `chain_id`, checks that `PendleLimitRouter` has deployed bytecode (`eth_getCode`), seeds the canonical head header (`eth_getBlockByNumber("latest", false)`), and seeds `YT.pyIndexCurrent()`. Startup checks fail closed immediately. WebSocket `eth_subscribe("newHeads")` setup (when `<CHAIN>_RPC_WEBSOCKET_URL` is set) is bounded by a timeout (capped at `PENDLE_LOB_SILENCE_SECONDS`) and falls back to HTTP polling rather than stalling fills.
- **Canonical log reads:** The watcher verifies that each range starts at a child of the retained ancestor, checks header continuity and requests `eth_getLogs` by `blockHash` for each block, including `NewInterestIndex` lookups. Providers must support this filter and report unknown hashes as errors. A poll can issue up to eight concurrent requests. Missing headers, unknown blocks, and failed historical index reads retry without advancing the cursor. Historical index reads require RPC support for an EIP-1898 `eth_call` block selector with `blockHash` and `requireCanonical: true`. This ties the index to the same chain as the fill logs.
- **Progress and reorgs:** The watcher attempts HTTP polling even when WebSocket notifications go quiet. A scan that advances the cursor resets the silence timer. A stale HTTP response cannot erase a higher pending head seen over either transport. If the cursor stops advancing while a head is pending, the watcher exits after `PENDLE_LOB_SILENCE_SECONDS`. It rescans same-height replacements and shallow reorgs using recent block hashes. Fills already recorded from an orphaned block remain. Dispatched fills are stamped after RPC completion and lower-bounded by the last segment rotation cutoff so a delayed fill cannot reopen a finalized Avro segment. For reorg deduplication, the watcher remembers the last 4,096 fills by transaction hash, event topics, data, and occurrence within the transaction. Moving a transaction within a block changes its log indices but preserves those identities.
- **`pyIndex`:** pricing a fill needs what one `SY` is worth in the `accountingAsset`, which the log leaves out. The recorder adds it to the row, from the last `YT.NewInterestIndex` log before the fill, or from `YT.pyIndexCurrent()` if an earlier block moved the index.
- **Markets that share a `YT`** each receive the fill, since the contract names only the `YT`.

`orderType` is what the maker does, so the taker does the opposite:

| `orderType` | Maker | Book side filled | `PT`/`YT` quantity |
| --- | --- | --- | --- |
| `0` `SY_FOR_PT` | Buys `PT` | Short yield | `netOutputToMaker` |
| `1` `PT_FOR_SY` | Sells `PT` | Long yield | `netInputFromMaker` |
| `2` `SY_FOR_YT` | Buys `YT` | Long yield | `netOutputToMaker` |
| `3` `YT_FOR_SY` | Sells `YT` | Short yield | `netInputFromMaker` |

To price a fill, with `py_raw` the quantity above:

```text
pt_price = (notionalVolume * pyIndex / 1e18) / py_raw
yt_price = 1 - pt_price
```

In the Feed, a fill is a trade of yield. Its price is the maker's rate, worked back from the fill's price and its block time, and its side is the taker's: a fill of the short side buys yield, one of the long side sells it. With `T` the years from the block to maturity:

```text
implied_yield = pt_price ^ (-1 / T) - 1
```

Rounding in the contract's amounts can move this rate slightly from the level's. A real fill at the 4.80% level above came out at 4.80003%. A fill whose amounts give no positive yield is archived, but is not a trade.

For a `YT` order settled in `SY` (`token` is the market's `sy_address`), `yt_price = (sy_raw * pyIndex / 1e18) / py_raw` is more exact, where `sy_raw` is the maker's other amount. The contract derives `notionalVolume` from `sy_raw` with a division that magnifies rounding on small `YT` fills.

- **No local book cleaning:** `trades_lead_the_book` stays `false` because on-chain fills and off-chain Socket.IO snapshots arrive over independent paths and Socket.IO updates are full images. See [Level Venue Measurements](../../concepts/simulator-fill-model/level-venue-measurements.md#pendle-lob).

### Clock and latency

- **Replay clock:** `receivedTimestampNs` (recorder socket-read time).
- **Venue time:** absent on Socket.IO frames. Book rows write `timestampNs = receivedTimestampNs`. Each fill stores its block time in `timestampNs`. Both the live stream and replay expose that time as `venue_timestamp_ns`. A recorded fill without block time uses receive time to estimate its yield. See [Clock field per venue](../../reference/market-data-spec/README.md#clock-field-per-venue).

::: details Socket.IO and REST comparison

On 17 December 2026 we subscribed to the Monad USDat market expiring 14 January 2027 and polled `GET /core/v2/limit-orders/book/143` once a second for five minutes from the same host. Both feeds used precision 3 and excluded AMM orders. REST requested the maximum 200 entries. We compared ordered APY and size pairs on both sides using the same monotonic clock.

| Measurement | Socket.IO | REST |
|---|---|---|
| Responses | 60 snapshots | 300 successful requests |
| Time to first book | 5.18 s | 0.91 s |
| Median / p95 | 4.22 / 8.90 s between snapshots | 60 / 393 ms request time |
| First observation of the changed book | 144.660 s | 145.361 s |

Both feeds showed the same two states. Socket.IO exposed the only observed change 701 ms earlier. One change cannot establish a general latency advantage. Request time measures a round trip, not book freshness. The recorder uses Socket.IO because it supplies both `pySize` and `notionalSize`. REST supplied `limitOrderSize` and bucketed implied APY without the notional needed to reproduce the price.
:::

::: details Replay and wire parser measurements

We replayed both books for Monad USDat and sUSDe from 16:41:30 to 16:46:30 UTC on 17 December 2026, with 17 seconds of warmup. A one-second `ClockSampler` sampled midpoint, microprice excluding own orders, top-of-book imbalance, price for notional (25 bps), passive OFI, trade flow imbalance and cumulative trade volume. There were no trades. The release build processed 252 snapshots including warmup and wrote 299 rows.

| Measurement | Result |
| --- | ---: |
| Callgrind instructions, release with debug info and profiling disabled | 17,322,557 |
| Wall time with profiling enabled, median of 11 warm runs | 5.97 ms |
| Avro read / packet normalization, cumulative | 1.969 / 0.132 ms |
| Feed apply / mutate, cumulative | 0.107 / 0.059 ms |
| Parse one WebSocket frame and normalize PT and YT, excluding I/O | 5.7–7.2 µs |

Counters overlap. The largest costs included comparisons and Avro schema parsing. All three runs (plain, Callgrind and profiled) produced byte-identical CSVs. The separate optimized wire benchmark repeated 60 captured USDat frames 1,000 times per run over six runs.
:::

## Gaps and Validity

- **Seeding:** `feed_waits_for_a_snapshot` is `true`; consumers seed on the first non-empty `BookSnapshot` (typically within a few seconds of connecting).
- **Startup.** The recorder opens up to 16 WebSockets concurrently and services each as soon as it connects. Each connection has 15 s to complete the WebSocket upgrade and another 15 s to join the namespace and send the subscription. Control writes time out after at most 15 s.
- **Heartbeats and snapshots** have separate deadlines per room. The recorder answers Engine.IO pings (`"2"` → `"3"`). After the Engine.IO open frame, the read deadline is the server's `pingInterval + pingTimeout`, raised to at least 15 s and capped at `PENDLE_LOB_SILENCE_SECONDS` (default 60). Each room must also deliver its first and subsequent book snapshots within `PENDLE_LOB_SILENCE_SECONDS`. An empty snapshot counts. Heartbeats cannot extend this deadline. A disconnect, error or missed deadline ends the recorder so systemd restarts it.
- **Maturity.** Pendle sends no book after a market matures. The recorder skips a matured market at startup and closes its room at maturity while the other markets keep recording. Remove it from `instruments` at the next edit.
- **Quiet or empty books:** a valid one-sided book keeps the Feed valid; an empty book unseeds the Feed until an order rests again.
- **Feed validity** (unseeded, stale, crossed, gapped) follows [Feed Validity](../../architecture/feed-validity.md).

## Simulation

A Strategy trades a market's `PT` and `YT` at ordinary token prices, and both
execute against the market's one yield book. They are separate instruments with
separate positions:

| Instrument | Use |
| --- | --- |
| `PENDLELOB.1.USDAT_14JAN2027_4CCF6D` | The market's book. Signals read it, and its prices are yields. Nothing trades it directly. |
| `PENDLELOB.1.PT_USDAT_14JAN2027_4CCF6D` | Orders and positions in `PT`, priced in the `accountingAsset` |
| `PENDLELOB.1.YT_USDAT_14JAN2027_4CCF6D` | Orders and positions in `YT`, priced in the `accountingAsset` |

To quote `PT` around the book's midpoint, turn that yield into a price with
[`PriceFromApy`](../../signals/price-from-apy.md):

```python
BOOK = "PENDLELOB.1.USDAT_14JAN2027_4CCF6D"
PT = "PENDLELOB.1.PT_USDAT_14JAN2027_4CCF6D"

pt_price = PriceFromApy(Midpoint(BOOK), 1_799_884_800)  # maturity, in Unix seconds
strategy = Strategy(actors=[Quoter(valuation=pt_price, instrument=PT, ...)], ...)
simulation = StrategySimulation(
    strategy=strategy,
    simulator=SimulatorConfig(PT, receive_latency(10)),
    instruments=[BOOK],  # the recording to replay
    fees_bps={PT: {"taker_per_year": 20.16}},
    ...,
)
```

- **The Actors see token prices.** Monte shows each Actor the yield book
  converted into its own token's price at that moment. Selling `PT` buys yield,
  so the `PT` asks are the book's bids.
- **Default PnL mark.** Without `pnl_mark_signal`, a `PT` or `YT` is marked to
  the price of its book's `Microprice`, which is a yield.
- **A crossed book pauses the Strategy.** Pendle never matches two makers, so a
  book can stay crossed for days. As on any venue, a Strategy that requires that
  book then waits. See [Feed Validity](../../architecture/feed-validity.md).

### How orders fill

- **A resting order keeps its yield, not its price.** Posting on Pendle signs a
  fixed rate. The simulator takes the yield of your price when the order is
  sent, and a fill pays the price of that yield in the trade's block. For
  example, a `PT` bid at 0.99850 with 11.7 days left stands for 4.8% a year. Two
  days later it pays 0.99875 for the same 4.8%. As maturity nears, a `PT` bid
  and a `YT` ask therefore fill above the price they were sent at.
- **Only a taker fills a resting order.** A limit order that crosses the book,
  post-only or not, rests until a recorded trade reaches it.
- **An IOC keeps its price.** It takes the levels its price reaches on arrival,
  each at the price of the level's yield, since a taker on Pendle names token
  amounts.
- **`PT` and `YT` share the liquidity.** What a `PT` sale takes is gone for a
  `YT` purchase, and resting orders in both wait in the same queue.
- **Limits on prices.** A resting order needs a price strictly between 0 and 1,
  and is rejected as `price_out_of_range` otherwise. Near maturity, the Quoter
  stops asking for `PT` once its ask rounds to 1.
- **The price step gets coarse in yield near maturity.** With 12 days left, a
  `PT` tick of `0.000001` is about 0.003% of yield, or three of Pendle's 0.001%
  steps. Set a smaller `tick_sizes` if the exact level matters.

[Pendle LOB](../../concepts/simulator-fill-model/level-venues.md#pendle-lob-apy-keyed-levels)
explains the queue and how a trade is matched to its level.

### Fees, rounding and settlement

- **Taker fee:** makers pay nothing. Takers pay a fee on the `PT` value of the fill, even when they trade `YT`, and it falls with the time left. `YT` costs little, so the fee can be several percent of what a `YT` trade costs: on 24 December 2026, buying 518 YT-USDat on Monad for 1.93 USDat cost 0.058 more in fees (3%). Set `fees_bps` to the market's annual rate, for example `{"PENDLELOB.143.YT_USDAT_14JAN2027_88C5D8": {"taker_per_year": 20.16}}`. The current rate is `feeRate` in Pendle's [market list](https://api-v2.pendle.finance/core/v1/143/markets/active) times 10,000. Pendle sets it per market and changes it every few days: this market moved between 13.8 and 23.6 bps from August to December 2026. For a past period, call `getLnFeeRateRoot(<YT address>)` on the limit router at a block of that period, then `feeRate = exp(result / 1e18) - 1`. A flat `taker` also works, but `fees_bps` must stay below 100 bps, too little for most `YT`. With `f = (1 + feeRate)^(years left)`, the fee is `pt_price * size` times:
  - `1 - 1/f` when the taker sells `PT` or buys `YT`.
  - `f - 1` when the taker buys `PT` or sells `YT`.
- **Whole token units:** with 8 decimals or fewer, amounts and fees settle in whole units of `10^-pt_decimals`, as in the contract. A seller's proceeds are rounded down, and a buyer pays the next unit, so a fill price can differ from its yield's by up to `10^-pt_decimals / quantity`. The contract rounds in units of the market's `SY`, so where one `SY` is not worth exactly 1 `accountingAsset`, a simulated fill can be about one unit off the real one, and the fee of a `YT` purchase up to `10^-pt_decimals / yt_price` off. Tokens with more decimals (such as 18) are not rounded, because `f64` cannot hold their last units.
- **Maturity:** the book is cleared and orders are refused from the maturity in the instrument ID, even if no message arrives. `include_yield=True` counts `YT` interest and redemption at maturity. It needs the same market recorded on `PENDLE`; see [Yield and maturity](pendle.md#yield-and-maturity).
- **Rewards:** [`maker_rewards`](#maker-rewards) reports what Pendle would have paid the simulated orders, and [`holder_rewards`](pendle.md#rewards-for-holding-pt-or-yt) what a token's holder earns, such as MON.
- **Receive time only:** `supports_venue_time` is `false` because Socket.IO snapshots have no venue timestamp. Block time sets the price of a fill. Receive time sets when the simulator processes it.

## Maker rewards

Pendle pays makers in its own token, PENDLE, for keeping limit orders close to
the market's implied APY, filled or not. On some markets this is worth more
than the spread, so a backtest without it can undervalue a maker. By default a
simulation leaves it out. Set `maker_rewards` on a `StrategySimulation` or
`StrategySimulationBatch` to add `maker_rewards_quote` to the summary, in the
`accountingAsset`:

```python
simulation = replace(
    simulation,
    maker_rewards={
        "PENDLELOB.143.YT_USDAT_14JAN2027_88C5D8": {
            "long_per_day": 14.5,   # what Pendle pays all makers on this side
            "short_per_day": 6.8,
        }
    },
)
summary = simulation.run(".").summary
print(summary["pnl"], summary["maker_rewards_quote"])
```

`maker_rewards_quote` is **not part of `pnl`**. It never changes what the
Strategy does, its positions or its drawdown.

### How Pendle splits the rewards

Each side of a market pays a fixed amount per day. The long side is makers who
sell `PT` or buy `YT`, the short side makers who buy `PT` or sell `YT`. An order
qualifies while its implied APY is within the side's range around the market's
current one. Makers share the side's amount by the `PT` value of their
qualifying orders:

```text
share   = ours / (ours + others)          (PT value = size * pt_price)
rewards = min(side amount * share, 100% a year of our capital)
```

**Our own orders lower the rate.** Pendle's website shows the return for the
makers already there. For example, a side pays 7 a day and holds 3.4 million of
qualifying orders. Adding 3 million earns `7 * 3 / 6.4 = 3.3` a day, not the `6.2`
that the displayed rate suggests. The simulator counts our orders in the total,
on top of the recorded ones.

The capital is what the orders commit: `size * price`, for a buy or a sell. The
limit applies to all our orders on one side together, `PT` and `YT`. `YT` costs
little, so a `YT` order reaches it first.

### Where the numbers come from

Nothing new is recorded. You give the amounts, and the rest is already in the
archive:

| Input | Source |
| --- | --- |
| Amount per day of each side | `long_per_day` and `short_per_day`, in quote. Default 0. |
| Width of each range | `long_range` and `short_range`, as a fraction of the market's implied APY. Default `0.035` and `0.07`, and never under 0.2 percentage points either way, as on Pendle. A few markets use other widths. |
| The market's implied APY | The market's recorded [`PENDLE`](pendle.md) pool, which a backfill can also provide. The run fails without it. |
| The other makers' orders | The recorded `PENDLELOB` book. |

List each market once, by its `PT` or its `YT`. When a simulation trades both,
their orders share the rewards.

Today's amounts and ranges are at
[`/v1/limit-orders/incentive/configs`](https://api-v2.pendle.finance/core/v1/limit-orders/incentive/configs).
A side pays `amountPerSec * 86400` PENDLE a day, so multiply by the PENDLE price
in the `accountingAsset`. Pendle changes the amounts often. For a past week, add up
what every maker received on that side in the
[leaderboard](https://api-v2.pendle.finance/core/docs)
(`/v1/limit-orders/incentive/leaderboard`, with `epochStart` the Unix time in
seconds of that week's Friday 00:00 UTC) and divide by 7.

### What the simulator does

Once a minute it checks which of our orders are resting and in range, counting
only their unfilled size, and applies the formula until the next check.

- **Orders are assumed funded.** Pendle ignores the part of an order the
  wallet cannot cover, but the simulator does not know the wallet's balance.
- **Amounts are constant over a run.** Split a long replay if they changed.
- **Pendle's reaction is not simulated.** A large new maker could lead Pendle to
  change a market's amounts over the following weeks.
- **Selling PENDLE is not modeled.** Lower the amounts if you expect to sell it
  for less.

::: details How the formula was checked

On 27 December 2026 we compared the formula with Pendle's public API:

- **Real payouts.** Over one hour and five markets, makers earned 14.06 PENDLE
  and the formula gave 14.07. Of 66 maker and side pairs, 52 were within 2%. We
  read the orders every four minutes and only for the last 44 minutes, so an
  order changed in the hour explains a larger gap.
- **Effect of our own size.** `/v1/limit-orders/incentive/estimate` gave the same
  rewards for eight sizes, including one that nearly doubled its side.
- **The other makers.** On 252 book sides, the levels in range add up to the
  quantity Pendle marks as qualifying, to the last unit.

Pendle's documentation gives a limit of 200% a year on the short side. Its API
applied 100% on both sides, which is what the simulator uses.
:::

## Recording and Development

Shared recorder runtime settings, supervision, and spool rules: [Live Recording Setup](../../operations/recorder-setup/README.md).

### Configuration

- **Binary & code:** `pendle_lob_recorder` (`crates/market_data_recorder/src/bin/recorder.rs`), market definitions in `crates/venues/src/pendle_lob.rs`, Socket.IO recorder and parser in `crates/market_data/src/pendle_lob/`, replay in `crates/market_data/src/replay/pendle_lob.rs`.
- **`production-services.json` recorder entry:**

  ```json
  {
    "name": "pendle-lob",
    "binary": "pendle_lob_recorder",
    "instruments": [
      {
        "chain_id": 143,
        "market_address": "0x9bf15c1824a4158d6f9c4ba8a19819e700f5e88b",
        "precision_decimal": 3,
        "expected_instrument": "PENDLELOB.143.SUSDE_28JAN2027_9BF15C",
        "comment": "Monad sUSDe 28Jan2027 LOB"
      }
    ]
  }
  ```

  To add another market, append its object to the same `instruments` array. List each market once.

  `"precision_decimal"` defaults to `3` (`0..=3`); `"comment"` is optional and ignored by the recorder; `"expected_instrument"` asserts the resolved instrument ID at startup. For manual runs, set `MARKET_DATA_RECORDED_INSTRUMENTS` to the path of a JSON file containing that `{"instruments": [...]}` object. Restart `monte-recorder-<name>` after editing `instruments`.

- **Environment variables:**

  | Variable | Default | Notes |
  | --- | --- | --- |
  | `PENDLE_LOB_REST_URL` | `https://api-v2.pendle.finance/core` | REST base URL for `/v1/{chain_id}/markets/{address}` startup resolution |
  | `PENDLE_LOB_WS_URL` | `wss://api-v2.pendle.finance/socket.io/?EIO=4&transport=websocket` | Engine.IO v4 / Socket.IO v4 WebSocket URL |
  | `PENDLE_LOB_SILENCE_SECONDS` | `60` | Maximum seconds without an order-book snapshot per subscribed room. Also caps read silence and transient fill RPC retries. The deadline is `pingInterval + pingTimeout` (at least 15 s) capped by this value. Set below 15 to use that tighter bound as-is. Must be at least 1 |
  | `PENDLE_LOB_ENABLE_FILLS` | auto (unset) | `true` requires on-chain `OrderFilledV2` watching on every recorded chain (using default public RPCs if env vars are unset); `false` disables fills; unset enables fills on chains whose HTTP RPC env var (`ETHEREUM_RPC_URL`, `BSC_RPC_URL`, `RPC_URL`, `XLAYER_RPC_URL`, `HYPEREVM_RPC_URL`, `ROBINHOOD_RPC_URL`, `BASE_RPC_URL`, `PLASMA_RPC_URL`, `ARBITRUM_RPC_URL`) is set |
  | `PENDLE_LOB_FILLS_POLL_MS` | `1000` | HTTP `eth_getBlockByNumber` polling interval in milliseconds (minimum `50`) for active fill watchers; WebSocket `newHeads` is also subscribed (with bounded startup timeout and HTTP fallback) when `<CHAIN>_RPC_WEBSOCKET_URL` is set |
  | `PENDLE_LOB_LIMIT_ROUTER` | `0x000000000000c9b3e2c3ec88b1b4c0cd853f4321` | Optional override for the `PendleLimitRouter` contract address |

::: details Local smoke-test command
```bash
printf '{"instruments":[{"chain_id":143,"market_address":"0x9bf15c1824a4158d6f9c4ba8a19819e700f5e88b"}]}\n' > /tmp/pendle-lob-recorded.json
MARKET_DATA_ROOT=/tmp/pendle-lob-md \
MARKET_DATA_SEGMENT_SPOOL=none \
MARKET_DATA_RECORDED_INSTRUMENTS=/tmp/pendle-lob-recorded.json \
RUN_SECONDS=15 \
cargo run -p monte-market-data-recorder --bin recorder -- pendle_lob
```
:::

### Output

```text
MARKET_DATA_ROOT/pendlelob/events/<chain_id>_<market_address>/YYYY/MM/DD/<segment_start_ns>_<segment_end_ns>.avro
```

- **Rows:** one file per market holds `Book` and `Fill` rows, in receive order.
- **Live stream:** `md.pendlelob.<symbol>.default`, such as `md.pendlelob.143.susde_28jan2027_9bf15c.default`. It carries the yield book and its trades, in the packets that replay builds from the archive.
- **Schema:** [pendle_lob_event.avsc](../../../crates/market_data/schemas/pendle_lob_event.avsc).

### Venue documentation

- [Pendle Hosted SDK & Limit Order Book API](https://api-v2.pendle.finance/core/docs)
- [Pendle Limit Order Documentation](https://docs.pendle.finance/pendle-v2-dev/LimitOrder/Overview)
