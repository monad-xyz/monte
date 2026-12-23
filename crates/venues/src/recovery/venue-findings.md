# Order recovery findings across six venues

The most useful shared unit is an order observed at the exchange. We may know
it traded before we know which local request owns it. We may know it closed
before we know its final quantity. Treating either gap as a verdict creates
both unsafe resumes and unnecessary stops.

This comparison covers [Extended](https://github.com/monad-xyz/monte/pull/1080),
[Travix](https://github.com/monad-xyz/monte/pull/1083),
[Hyperliquid at 55fc6a22](https://github.com/monad-xyz/monte/pull/1100),
the Lighter and [QFEX](../qfex/recovery.rs) experiments and [offline Aster recovery](aster.rs).
It distinguishes regression coverage from open
review findings. The workers still own shutdown and fatal cleanup.

| Venue | Recovery decision | What the integration established | Remaining limit |
| --- | --- | --- | --- |
| Extended | Keep confirmed resting orders, re-arm protection | Closure, publication and fill completeness are independent. A stale open row requires another read. Interrupted requests must preserve evidence. | Spot checks two local accounts of fills. It has no independent position endpoint. Protection still depends on worker scheduling. |
| Travix | Keep confirmed resting orders without re-arm | A later identity can unlock a trade or cancellation missing from the next page. Disappearance cannot settle a cancel. Cumulative quantities constrain fills across reads. | Identity, relevance and ordering are split across the adapter and ledger. Recent history and trades are bounded to 100 rows each. |
| Hyperliquid | Sweep, then confirm an empty book and position together | Offset fills can hide behind a flat position. A REST-only sighting must survive cancellation and trigger a history check. Identical modifies may only be attributable as a group. | The native tracker decides when the group is complete. The manager sees only its projected position. Partial executions and sweep timing remain open below. |
| Lighter | Sweep one key or target original client indexes per key | Stable client indexes allow individual accounting before exchange IDs arrive. IOC orders need accounting even when excluded from sweeps. A missing reply proves nothing about placement. | A dropped transaction with no order history now causes a stop. Recent inactive orders are bounded. A retry needs the right nonce even if only part of a batch landed. |
| Aster (offline) | Keep confirmed resting orders in one-way mode | A trade can supply side and exchange order ID before any client ID. Replaying the execution over REST and the stream must count once. | Synthetic V3 responses only. Market data is available, but there is no order-entry worker. Paging, session scope and shutdown remain unverified. |
| QFEX | Keep confirmed resting orders with the configured cancel-on-disconnect setting | A trade can identify an exchange order before an active row links it to a client. A native modify changes the exchange ID while retaining the client ID. | A disconnected account can lose the terminal report. Active orders and trades alone may never prove why a partially executed order disappeared. |

## What QFEX adds

QFEX exercises the same delayed side check as Aster in a worker with a
fake authenticated socket and REST server. It also separates two cases
that look similar on Hyperliquid. QFEX allows only one outstanding modify
per parent. A confirmed new exchange ID under the same client ID can
identify that child uniquely. Seeing only the parent or an empty snapshot
does not establish the fate of a delayed modify. The ledger keeps both
requests until the adapter can establish their relationship.

The previous worker settled absent orders before replaying buffered
reports. Tests now cover stale opens overtaken by cancellations, a lost
placement reply with flat inventory, missing executions after a published
closure, and a trade that survives socket loss before attribution.
A live rollout still needs evidence of how to obtain final quantities
after cancel-on-disconnect. Without it, an ordinary disconnect can stop
the worker. Per-order cleanup also depends on having a usable socket.

## What Aster adds

Travix and Aster both need late binding. Aster's [V3 account trade list](https://github.com/asterdex/api-docs/blob/master/V3%28Recommended%29/EN/aster-finance-futures-api-v3.md#account-trade-list-user_data)
also exposes a concrete validation gap. A sell trade attributed later to a
buy order would move inventory in the wrong direction if the adapter kept
only its ID and size. Pending trades now carry an optional side. The ledger
checks it when the owner becomes known, before publishing the batch.
The offline tests cover both arrival orders, missing history on reconnect,
REST and socket duplicates, and a contradictory side. A live adapter would
also need to establish which trades belong to the session and whether the
history window is complete. A matching position cannot establish either.

## Open cases worth preserving

### Identity, relevance and publication

- In [Travix recovery](../travix/orders/recovery.rs), trade A may arrive
  without a client ID. A later trade B supplies the identity. Sorting the
  current page alone lets B publish before retained A. This can also change
  acceptance time and which fill carries the final book transition.
- An unrecognized Travix status can bind IDs in the tracker without forwarding
  that binding to the ledger. Conversely, a client-less historical partial
  report missing its cumulative size can fail validation before we know if
  it belongs to the session. Test matching and unrelated histories separately.
- In [Hyperliquid recovery](../hyperliquid/orders/recovery_book.rs), a REST
  sighting followed by a partial cancellation without a client ID can be
  classified as an untracked fill before history establishes a valid modify
  group. In the reverse case, after [group settlement](../hyperliquid/orders/settle.rs),
  replaying the stale open, partial cancellation and duplicate trade on a
  second reconnect can produce the same false stop. Both traces reproduced
  locally. Preserve every accounted exchange ID, including partial executions.
  Full execution remains a separate fact for expiry.
- The [Lighter experiment](../lighter/orders/recovery.rs) relies on client
  indexes and the session's prior trade IDs. The manager checks contradictory
  replays within an episode. Across episodes it only sees trades the session
  has not already counted. It cannot validate a changed historical trade
  from an ID alone. The worker also discards ordinary socket updates during
  poll waits and relies on REST history. Test a terminal row rolling off the
  page while a socket update is the only surviving evidence.

### Protection and progress

- In the [Hyperliquid worker](../hyperliquid/live/recovery.rs), after an
  initial failed sweep, one slow status request exhausted a 250 ms budget.
  The local probe observed nine more requests before cleanup retried the
  cancellation. A manager deadline cannot interrupt an adapter's inner loop.
- The [Lighter worker](../lighter/live/recovery.rs) bounds a read pass with
  a timeout. A hung read can still use the remaining budget and delay another
  sweep until fatal cleanup. Split-key sends are serial. Test one stalled key
  while the other has live exposure. These are scheduling risks inferred from
  the implementation, separate from the reproduced Hyperliquid trace.
- Extended already tests disconnect during re-arm and a stalled switch refresh.
  Preserve its rule that uncertain exposure keeps protection armed on shutdown.
  A successful cancel request alone cannot justify disarming or resuming.

## Generated replay results

The [shared schedules](generated.rs) pass for the six individual-order
examples. Three more specific traces fail when run explicitly with
`cargo test -p monte-venues --lib generated_counterexample -- --ignored`.

| Trace | Observed discrepancy | Required outcome |
| --- | --- | --- |
| Travix late binding | Moving the first execution onto its own page changes the order from 1, 2 to 2, 1. Execution 1 now carries `left_book`. | When both executions become attributable together, apply them in venue order so execution 2 removes the order. |
| Hyperliquid before group binding | A partial cancellation without a client ID is classified as an untracked fill despite a matching group projection and confirmed history. | Reconcile the partial quantity against the proven group before deciding ownership. |
| Hyperliquid after group commit | A stale open row, partial cancellation and duplicate trade trigger an unknown-order stop on the next reconnect. | Retain the exchange ID of the accounted partial fill and keep the original inventory. |

These cases isolate accounting and publication. A slow network request
starving a protective sweep still needs a worker-level timing test.

## Next shared change

1. Extend [Ledger](ledger.rs) to retain exchange facts independently of their
   owner. Record bindings separately from status. Resolve to one local order,
   a proven group, or an unresolved candidate. Validate retained and current
   trades together before publication. Keep venue-specific matching rules,
   wire timestamps, fees, nonces and signing in adapters. Never invent an
   individual assignment to make an ambiguous group fit.
2. Make outstanding protection work visible between requests. Bound each
   request by the next protection or shutdown obligation and the episode
   deadline. Retain the original budget across socket loss. Keep sweep scope
   explicit so a delayed split-key cancel cannot touch new quotes.

For every prefix, require no duplicate fills or closures, no publication from
a contradictory batch, no resume with unresolved session exposure, and no
loss of protection while waiting. Once complete consistent evidence arrives
within budget, require progress. Compare signed inventory, trade IDs, final
quantities, live exposure and cancel outcomes across equivalent histories.
Only require event ordering where it has a causal consequence, such as
acceptance before a fill or a deferred expiry after the last missing fill.
