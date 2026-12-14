# Perpl Order Entry

Live trading on Perpl on-chain perpetuals on Monad (chain 143), sending transactions directly (`direct`, default) or via Perpl's gasless trading API (`forwarded`).

| | |
| --- | --- |
| **Products & IDs** | Monad perpetuals (`PERPL.MONAUSDP`, `PERPL.BTCAUSDP`) · mapped via `crates/market_data/config/perpl-market-ids.json` |
| **Transport** | `direct` (default): on-chain txs (`perpl-oe`, `evm/live.rs`) · `forwarded`: Perpl API WS/REST + chain logs |
| **Auth & gas** | `direct`: wallet key + `RPC_URL` (wallet pays gas) · `forwarded`: Ed25519 API key + `RPC_URL` (API pays gas) |
| **Order types** | Post-only resting (`post_only: true` required for Quoters) and `IOC` (no reduce-only, no expiry) |
| **Client order IDs** | No (cancels/changes name exchange or API order ID after ack; no pre-ack cancels) |
| **Native modify** | In-place `Change` (same exchange order ID; refused change keeps parent) |
| **Fills** | Chain log polling (maker fills carry fee; IOC reports 1 fill/maker with fee split by size) |
| **Fees** | Reported on chain logs · default sim fees: `0.45` / `3.45` bps |
| **Position & margin** | `leverage` required (every order placed at it); positions net; starting position read from account |
| **Startup** | Cancels own perp; other perp, locked collateral, or pending tx stops startup |
| **Shutdown** | One `Cancel` per resting order (`shutdown_grace_secs`: `30` s) |
| **Dead-man switch** | None |
| **Reconnect & recovery** | `forwarded` WS reconnects within 1 min; fatal error runs worker sweep (forwarded waits ≤ 30 s for in-flight TTLs) |
| **Market data** | [Perpl Market Data](../market-data/perpl.md) |

::: warning Watch out
- **New markets require a commit:** order entry looks up `perpId` in `crates/market_data/config/perpl-market-ids.json`; startup refuses unlisted instruments.
- **Reused exchange order numbers:** Perpl reuses order numbers once an order leaves the book. A late cancel hitting a newer order cancels it (reported as expiry); a late `Change` hitting a newer order stops the strategy fatally.
- **Every `Quoter` must set `post_only: true`, and `leverage` has no default:** `post_only: true` prevents resting quotes from accidentally crossing and taking liquidity inside a placement tx (and Perpl interprets `0` leverage as market maximum).
- **Dedicated wallet only (`direct`) & regional limits (`forwarded`):** any manual wallet tx moves the nonce and stops `direct`; Perpl refuses the `forwarded` trading API from some regions including the US. The `forwarded` adapter has not yet traded live.
:::

Venue-neutral steps: [Running Live Strategies](../../operations/live-strategies.md) · Comparison: [Order Entry](README.md#comparison).

## Orders

Sending, polling in chain order, 250 ms cadence, retries, and reorg handling follow [Crystal](crystal.md#fills-and-fees).

| Aspect | Behavior |
| --- | --- |
| **Submission (`direct`)** | One `execOrders` tx per request with `revertOnFail: false`. Venue refusals (e.g. `OrderPostFailed` on crossing post-only) log their reason without reverting; reverts (e.g. OOG) also map to rejections (both count toward [submit-reject policy](../../architecture/prod-strategy-architecture.md#submit-rejects)) |
| **Post-only** | Every `Quoter` must set `post_only: true` (validated at startup so resting quotes never cross and take liquidity inside a placement tx); no reduce-only (orders that can only shrink an existing position) and no expiry — an opposite-side fill larger than the current position nets down to zero and flips to the opposite side |
| **IOC** | Takes liquidity; matches at most **8** makers per IOC under the 1,500,000 gas limit (`direct`), so sweeping across more than 8 small resting orders either leaves the remainder unfilled (expired) or reverts out-of-gas (OOG) |
| **Modify (`Change`)** | Moves resting order to new price/size under same venue order ID. Reported once the block executes (cannot cancel/modify while in flight). Fills before belong to old order, after to new. Crossing/failed change leaves old order resting and rejects new |
| **Order IDs** | Cancels and changes name the venue's order ID (known only after ack); no client order IDs |
| **Cancel-all** | None (`execOrders` takes one `Cancel` per order) |
| **Price & size grid** | Price, size, and collateral decimals read from chain at startup; `tick_size` must land on price grid; excess decimals rejected, never rounded |
| **Leverage cap** | Leverage above the market's cap returns an order rejection |

### Forwarded Orders

With `"order_entry": "forwarded"`:

- **API submits, chain confirms:** requests carry our strictly increasing `orderDescId` (ms timestamp or > last forwarded ID; `OrderDescIdTooLow` retries once with a new ID) and settle from chain logs identically to `direct`. The forwarder may bundle multiple requests into one tx.
- **TTL window:** each request may execute until `order_ttl_blocks` (20 when written) past the API's head (usually ~2 blocks behind chain, observed up to 20 behind on 2026-11-30); once polling passes that block with nothing on chain or from API, it rejects as `NotSent`.
- **API order IDs:** cancels and changes name the API's order ID (reported ~1 block after landing; distinct from venue order number). Requests before then wait up to 10 s; changes assign a new API ID; cancels send size `0`.
- **Capabilities & timing:** same capabilities as `direct`. Mainnet measurements from Tokyo (2026-11-28, 23 orders): proposed block ~0.9 s p50, API report ~1.2 s, finalized ~1.4 s.

## Fills and Fees

Perpl events index no field, so polling scans all venue maker fills and removals and filters to this account (both modes).

- **Maker fills:** carry their fee.
- **IOC fills:** accepted on execution, reporting one fill per maker taken with taker fee split by size; unfilled remainder expires.
- **Unrequested removals:** clearing, failed maker settlement, or admin/liquidator cancels report as `Expired` (after any fill in the same tx).
- **Default simulation fees:** `0.45` bps maker / `3.45` bps taker (tier 1, < \$5M / 14 d; `default_fee_bps` in `crates/venues/src/fees.rs`).

## Position and Margin

- **Starting position:** read from the account; see [Position At Startup](../../operations/live-strategies.md#position-at-startup).
- **Leverage & netting:** every order locks collateral at `leverage`; because Perpl has no reduce-only flag (to cap a fill at closing the position), opposite-side fills net down an open position and flip sign if they exceed it.
- **Collateral:** deposit collateral into the Perpl account before running (adapter never creates an account or deposits).

## Startup and Shutdown

Startup, before any order:

1. Refuses paused market, missing/frozen account, pending transactions (`direct`), unlisted instrument in `perpl-market-ids.json`, or mismatched on-chain symbol (version suffix stripped, e.g. `MON` for `PERPL.MONAUSDP`).
2. **Direct:** reads order locks (`perp_id << 16 | order_id`), verifies ownership via `getOrder`, cancels resting orders on this perp, and refuses orders on another perp or remaining locked collateral.
3. **Forwarded:** signs in to trading socket (refuses accounts without forwarding enabled or mismatched wallet key), cancels open orders on this perp via API (refuses other perps), verifies zero locked collateral on chain, and reads `order_ttl_blocks`.
4. Reads starting [account position](../../operations/live-strategies.md#position-at-startup).

Shutdown:

| Event | Behavior |
| --- | --- |
| **Graceful shutdown** | One `Cancel` per resting order |
| **Shutdown grace** | `shutdown_grace_secs` (default `30` s) |
| **Dead-man switch** | None |
| **Fatal sweep** | Refuses all requests (including shutdown cancels), waits for in-flight txs (`direct`) or ≤ 30 s for in-flight TTLs (`forwarded`), then sweeps resting orders and verifies none remain (`Perpl swept its resting orders after its fatal error`; check by hand if sweep fails) |

## Failures and Recovery

| Condition | Severity | Behavior |
| --- | --- | --- |
| **Forwarded refusals (`st` 7)** | Reject | Mapped immediately: `CrossesBook` → `PostOnlyWouldCross`, price/size → local checks, `429` → `RateLimited`, gone replace → `replaced_order_gone`, `WrongAccountForOrder` → `order_not_live` / `replaced_order_gone`. Expected failed on-chain logs ignored; unexpected execution stops venue |
| **Forwarded duplicate or late copies** | Ignored | Refused duplicate (`OrderDescIdTooLow`) or late (`ExceedsLastExecutionBlock`) forwarder submissions that changed nothing are logged and ignored |
| **Lost `forwarded` socket** | Recoverable | Reconnects within 1 min (else fatal); chain confirms landed orders, TTL bounds misses, sign-in snapshot restores API IDs |
| **Direct retries & reorgs** | Same as Crystal | See [Crystal — Failures and Recovery](crystal.md#failures-and-recovery) |
| **External nonce move (`direct`)** | Fatal | Worker runs fatal sweep and stops |
| **Late `Change` on reused order number** | Fatal | Worker runs fatal sweep and stops (a late cancel hitting a newer order reports as that order's expiry) |
| **Unknown forwarded request that took effect** | Fatal | Worker runs fatal sweep and stops |
| **Forwarding disabled, frozen account, or wrong chain** | Fatal | Worker runs fatal sweep and stops |

## Configuration

Direct mode (`runtime.json`):

```json
{
  "strategy_id": "Strategy:perpl_mon",
  "venue": {
    "type": "Perpl",
    "instrument": "PERPL.MONAUSDP",
    "tick_size": 0.000001,
    "leverage": 5,
    "max_order_quantity": 10000,
    "max_order_quote_notional": 200
  }
}
```

### Config fields

| Field | Required | Default | Notes |
| --- | --- | --- | --- |
| `instrument` | Yes | — | Must exist in `crates/market_data/config/perpl-market-ids.json` (`perpId` not configured here) |
| `tick_size` | Yes | — | Must land on exchange price grid |
| `leverage` | Yes | — | Whole number of hundredths (e.g. `5`, `2.5`); no default |
| `order_entry` | No | `"direct"` | `"direct"` or `"forwarded"` |
| `account_address` | Forwarded | — | Owner wallet address (refused in `direct`; claimed by wallet lock) |
| `network` | No | `"mainnet"` | `"mainnet"` (Monad chain `143`) or `"testnet"` (chain `10143`); works in both `direct` and `forwarded` modes |
| `api_key_env` | No | `PERPL_API_KEY` | Forwarded only (`private_key_env` refused in `forwarded`) |
| `api_secret_env` | No | `PERPL_API_SECRET` | Forwarded only |
| `exchange_address` | No | Perpl mainnet | Optional contract override; required with `network` `"testnet"` |
| `pending_timeout_secs` | No | `30` | Must exceed `22` |
| `shutdown_grace_secs` | No | `30` | Seconds to wait for shutdown cancels |
| `max_order_quantity` | No | *(none)* | Optional per-order base size cap |
| `max_order_quote_notional` | No | *(none)* | Optional per-order quote notional cap; unknown fields rejected |

### Funding and Account

- Deposit collateral into the wallet's Perpl account first (adapter never creates or deposits) and use a dedicated wallet per strategy.
- `direct` secrets: wallet key + `RPC_URL`.

### Forwarded Order Entry

With `"order_entry": "forwarded"`, Perpl's trading API submits transactions and pays gas (no wallet key on the trading host):

1. Create a trade-scoped API key at <https://app.perpl.xyz/apikeys> with the owner wallet (returns `X-API-Key` + Ed25519 private key, shown once; cannot withdraw/transfer).
2. Enable forwarding once from the owner wallet: `allowOrderForwarding(true)` on the exchange (or One-Click Trading in the app).
3. Put `PERPL_API_KEY`, `PERPL_API_SECRET` (hex Ed25519), and `RPC_URL` in `--secrets-env` (no `STRATEGY_PRIVATE_KEY`).
4. Note regional restrictions (including US).

```json
{
  "venue": {
    "type": "Perpl",
    "instrument": "PERPL.BTCAUSDP",
    "tick_size": 0.1,
    "leverage": 10,
    "order_entry": "forwarded",
    "account_address": "0x…owner wallet…"
  }
}
```

## Implementation Notes

| Component | Path / Value |
| --- | --- |
| Code | `crates/venues/src/perpl/` (`forward/` for forwarded mode), shared EVM worker/sweep `crates/venues/src/evm/live.rs` (`perpl-oe` thread) |
| Gas limits (`direct`, `abi.rs`) | Place `450,000` · Change `400,000` · Cancel `300,000` · IOC `1,500,000` (≤ 8 makers) |
| Capabilities (`PERPL`) | `client_order_ids: false`, `modify: Supported` (`rejected_modify_keeps_parent: true`), `requires_post_only: true`, `cancel_all: false` |

::: details Mainnet tests & checked-live status
- **`crates/venues/src/perpl/simulate_tests.rs`** (`#[ignore]`): simulates calls via `eth_simulateV1` (no key needed).
- **`crates/venues/src/perpl/live_tests.rs`** (`#[ignore]`): trades on mainnet with `PERPL_TEST_KEY` (post-only place/change/cancel + 100 MON IOC round trip; reported within ~1 s with exact collateral/fee match).
- **Forwarded mode:** signing, socket, placements, changes, size-0 cancels, 2-order REST batch, 5-order same-block ordering, and `orderDescId` chain matching were verified on mainnet via scripts; the forwarded adapter itself has not yet traded live.
:::
