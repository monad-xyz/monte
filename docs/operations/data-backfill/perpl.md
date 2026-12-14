# Perpl

- **Bounded backfills seed from an on-chain book walk** at `START_BLOCK - 1`,
  so independent block ranges can run in parallel with no prior archive.
- **Align backfill ranges to 15-minute windows** (first block to last block of
  each window) so segments join without gaps.
- **RPC needs archive state and logs:** historical `eth_call` by block number
  and `eth_getLogs`.
- **Repairs must never publish to live NATS or the spool:** set
  `MARKET_DATA_SEGMENT_SPOOL=none` and unset `MARKET_DATA_NATS_URL`,
  `NATS_URL`, and `NATS_ADDR` before running a repair.

How Perpl backfills run in parallel from an on-chain book walk, and how to
repair recorded Perpl history. Read [Data Backfill](README.md) first for the
shared backfill flow.

## Contents

- [Parallel backfill from an on-chain book walk](#parallel-backfill-from-an-on-chain-book-walk)
  - [How the walk works](#how-the-walk-works)
  - [Why the block is named by number](#why-the-block-is-named-by-number)
  - [RPC requirements](#rpc-requirements)
  - [Log lines to expect](#log-lines-to-expect)
  - [Live recording](#live-recording)
  - [Validation](#validation)
- [Repairing recorded history](#repairing-recorded-history)
  - [Closing-order repair](#closing-order-repair)
  - [V1/V2, expiry, and queue repair](#v1v2-expiry-and-queue-repair)

## Parallel backfill from an on-chain book walk

A bounded Perpl backfill (`START_BLOCK` with `END_BLOCK`) seeds its book by
walking the contract at `START_BLOCK - 1`. It needs nothing recorded before
it, so independent block ranges can be recorded at the same time.

- **Align ranges to windows.** As with Crystal, start each run at the first
  block of a window and end it at the last block of a window, so the files
  join without gaps.

### How the walk works

- **Enumerate and check:** it enumerates occupied price levels with
  `getNextPriceAboveWithOrders`, pages each level's FIFO queue with
  `getOrdersAtPriceLevel`, and checks the order count against
  `getOrderIdIndex`. A walk that does not reproduce that count fails rather
  than seeding a short book.
- **Prune expired orders:** orders past their expiry block still rest on
  chain, so the seed prunes them the way the end of a block does.
- **Cost:** about two `eth_call`s per occupied price level, measured against
  mainnet. BTC, the deepest market, took 546 calls and 25s serially on the
  public RPC; smaller markets take 60-95 calls each. It is paid once per
  parallel chunk.

### Why the block is named by number

- **Finality makes a number safe.** The walk needs `eth_call` state at
  `START_BLOCK - 1` and names that block by number. The recorder only reads
  finalized blocks (follow mode records up to `finalized_after`; a bounded run
  asserts its `END_BLOCK` is finalized), and a finalized number names one
  block. The walk checks this itself and refuses a block past the finalized
  head.
- **A hash would add nothing.** Pinning by block hash (EIP-1898) takes the
  hash from the same node the call goes to, so it closes only a reorg between
  reading the header and making the call, which finality already rules out.
- **A hash would cost reach.** Nodes index hashes for far less time than they
  keep state: `rpc-mainnet.monadinfra.com` indexes about 56 days of hashes but
  serves state for all of Perpl's history.

### RPC requirements

- **An archive RPC is still required.** `rpc.monad.xyz` holds roughly 1.6M
  blocks of state, about six days, so it can only walk recent blocks.
- **Deploy block:** the Perpl instance was deployed at block **54,773,010**
  (2026-02-11). An archive RPC serves state from before that through the
  head, so any Perpl window can be walked.

### Log lines to expect

- **Before the deploy block:** a chunk whose seed block is earlier logs this
  and seeds empty, which is what the book actually was. Expect it for the
  first chunk of a full regeneration and nowhere else.

  ```
  PERPL: the exchange is not deployed at block <n>; seeding every market with
  the empty book it had there
  ```

- **Walk failed:** on `rpc.monad.xyz`, a walk older than about six days fails
  and falls back to the archive, which makes the run sequential again. Treat
  this line as a failure of the parallel plan, not a warning:

  ```
  PERPL: walking the book at block <n> failed, falling back to the archive: ...
  ```

### Live recording

Without `END_BLOCK`, the recorder also walks:

- **At the archive's resume point:** the block its newest archived book
  snapshot names. Only the archive knows which blocks are already recorded;
  walking at the head would skip everything between there and where
  recording stopped.
- **On a fresh start with an empty archive:** at the block before
  `START_BLOCK`, or before the finalized head when `START_BLOCK` is omitted,
  so the first live snapshot is complete. If that walk fails, the recorder
  refuses to start empty unless `ALLOW_EMPTY_BOOK_START=true`.
- **The book comes from the chain**, so a restart heals a wrong book instead
  of carrying it forward. Previously, re-seeding from archived snapshots meant
  that resting maker orders removed on-chain during a failed settlement — and
  missed by the recorder — kept getting copied forward across every restart
  from May 2026 until they were discovered.
- **Fallback to the archived book:** a recorder with no `RPC_URL` state to
  walk, or whose newest snapshot predates `snapshotBlockNumber` and so names
  no block, reads the archived book as before.

### Validation

Four ignored tests run against a live RPC:

```bash
PERPL_RPC_HTTP_URL=<archive rpc> \
  cargo test -p monte-market-data perpl::seed -- --ignored --nocapture
```

| Test | Checks |
| --- | --- |
| `walking_the_chain_reproduces_the_books_order_count` | A walk matches `getOrderIdIndex` and the pruned book is uncrossed (`best_bid < best_ask`). |
| `an_unfinalized_block_is_refused` | The invariant that lets a block be named by number. |
| `a_market_listed_later_seeds_empty_without_failing_the_walk` | A market not yet listed at the block seeds empty. |
| `a_walked_book_plus_its_logs_is_the_later_walk` | A walk at one block, plus every later block through the recorder's own reducer, equals an independent walk at the later block. That equality is the premise parallel backfill rests on. |

Set `PERPL_SEED_TEST_BLOCK` to run the last test over historical state, which
is what a backfill of old data walks:

```bash
PERPL_RPC_HTTP_URL=<archive rpc> PERPL_SEED_TEST_BLOCK=79515828 \
  cargo test -p monte-market-data perpl::seed::tests::a_walked_book \
  -- --ignored --nocapture
```

Because the walk reads the contract rather than the archive, it also audits
recorded data: its book at a block should match the book snapshot the
recorder wrote there. The walk at block 79,515,828 gives a BTC best bid of
60937.0 and best ask of 60942.4, which is what
`perpl_btcausdp_bbo_2026-06-06_140846_140855.csv` holds for that block.

## Repairing recorded history

Repair depends on what was lost:

- [Closing-order repair](#closing-order-repair): stale orders left behind when
  closing context logs were omitted.
- [V1/V2, expiry, and queue repair](#v1v2-expiry-and-queue-repair): missing
  event versions or expired-order metadata.

### Closing-order repair

A closing (reduce-only) maker order is a resting order meant only to close an
existing position, so once that position closes, the venue cancels any
remaining size on the order — if the recorder misses that `PositionClosed`
removal, the already-canceled order stays behind as a phantom level that later
prices cross, producing negative spreads.

How closing orders are handled:

- **Both context logs are required.** Perpl recording must request both
  `PositionClosed` and `OrderBatchCompleted` logs.
- **A closing maker order is removed in full.** A `PositionClosed` log one or
  two log positions before `MakerOrderFilled` (the gap allows a fee recycle
  log) means the full order is removed. Keep the actual trade quantity; set
  the remaining order quantity to zero. This matches the
  [Perpl SDK](https://github.com/PerplFoundation/dex-sdk/blob/5b5be46a3349d719fbb59a08cf3955194bc8dfd8/crates/sdk/src/state/exchange.rs#L2167).
- **Older recordings are contaminated.** Older recording filters omitted these
  context logs. Their event files, book snapshots, and checkpoints can retain
  stale closing orders and produce negative spreads. The recorder fix prevents
  new cases but does not repair stored state.

To repair that history:

> **Warning:** Before running any repair, set `MARKET_DATA_SEGMENT_SPOOL=none`
> and unset `MARKET_DATA_NATS_URL`, `NATS_URL`, and `NATS_ADDR` so the repair
> never publishes historical events to the live NATS stream or registers
> unverified files.

1. Run the corrected recorder in a separate root with a separate checkpoint.
   Replay from the first contract logs, or from a verified clean checkpoint.
   Use `WRITE_START_NS` to omit output before the required date, while keeping
   the earlier events for book initialization.
2. Compare the closing fills, trade quantities, book snapshots, and replay
   output. Use `tests.test_perpl_position_closed_signal_sampling` for the
   known regression cases.
3. Back up the old files. Replace affected event and snapshot segments
   together. Remove superseded segment references and update object storage
   and Postgres metadata to match the replacement files.
4. Bring the repaired checkpoint up to the live recording boundary, then
   switch the recorder to that state. Do not restart from the old,
   contaminated state.
5. Recompute hourly statistics from the repaired files. Check spread values
   and trade totals before treating the dashboard data as repaired.

Keep both stdout and stderr in the repair log. A failed run must keep its
checkpoint and the full error text so it can resume from the last completed
block range.

### V1/V2, expiry, and queue repair

- **Both log versions decode.** The acquisition filter and decoder accept V1
  and V2 request/maker/taker logs with no date switch, so historical ranges
  can cross the upgrade. Recorded mainnet logs of both formats and an offline
  RPC-to-Avro-to-replay recording cover this
  (`tests.test_perpl_book_signal_sampling`).
- **Existing segments stay readable.** Legacy placement expiry is recovered
  from request context where available.
- **Some losses need a rebuild from raw chain logs:** missing V2 events,
  previously discarded expired-order metadata, and exact expiry times in empty
  blocks. Use a separate `MARKET_DATA_ROOT` and a fresh checkpoint, starting
  early enough to reconstruct the orders present at the requested interval.
  Do not seed it with a checkpoint that already lost expired orders or missed
  V2 events.
- **New order-event files** include placement expiry and synthetic
  `OrderExpired` records. Resuming an old container with the new schema is
  rejected; use a separate data root instead of appending incompatible
  records to its header. The reader supports both old and new containers.
- **Checkpoints:** new ones retain expired metadata; old ones deserialize with
  an empty expired-order map.
