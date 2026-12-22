# RecoveryManager prototype

This module is compiled only in tests. No live worker calls it. It models
one recovery episode on one instrument. The worker still owns the network,
timers, credentials, order identity mapping and the normal trading loop.

## Policies to compare in shadow mode

| Worker | Policy | What to compare |
| --- | --- | --- |
| Extended | `Keep` with re-arm | Preserve an uncertain placement through empty reads, process other fills and re-arm protection before trading. |
| Travix | `Keep` | Recover the venue order ID by client order ID and release an unsuccessful cancel when the order is confirmed resting. |
| Hyperliquid | `SweepMarket` | Cover cancels during recovery, sweep late opens, verify complete fill history and give the final position check a fresh budget. Re-arm when enabled. |
| Lighter, one key | `SweepSingleKey` | Sweep the market and verify the position within the original settlement budget. |
| Lighter, split keys | `SweepByKey` | Cancel only pre-disconnect orders eligible to rest, using the originating key. Still settle IOC fills. |
| KURU2 Relay | `Kuru2` | Compare finalized account slots with the local slot book and require a verified signing-gate sweep on shutdown. |

## Worker contract

1. Start from one consistent snapshot of outstanding requests, already
   accounted fills and signed position. Use integer size units. Mark only
   requests known never to have gone on the wire as queued.
2. Associate every reply with the episode and request number that produced
   it. Keep driving ticks and processing commands and fills during waits.
   Back off retries in the worker. A failed request for a read cannot stand
   in for a successful read returning no orders.
3. Supply complete, scoped evidence. Retain trade IDs across reconnects.
   Keep ambiguous trades out of the attributed fill list and mark history
   incomplete until attribution is resolved. Supply a terminal cumulative
   size only when authoritative. Missing evidence keeps the order pending.
4. A sweep action asks the worker to attempt cancellation. Confirm the
   result from subsequent reads. For split keys, refresh nonces, map the
   internal order IDs to client indexes and batch separately on each key.
5. Keep any required periodic protection running independently. Report loss
   immediately. Drain queued commands through the reducer before replying
   `Drained`. Only `Resume` authorizes trading. `Stop` requires escalation even
   if the final cancellation attempt succeeds.

## KURU2 Relay evidence

The KURU2 tests pass decoded receipt events and real local slot snapshots
to the shadow adapter. The tests supply the finalized anchor, account read,
passive fills and sweep confirmation. A live integration would have to
obtain those inputs from the worker and runtime. In particular, a periodic
`ReconcileObservation` alone cannot establish finality.

- Pin the slot and balance read to a finalized block at least as recent as
  the evidence it checks. Wait strictly past the signed deadline for lost
  intents. Only a matching non-execution result from the lost-intent resolver
  can turn `NotSent` into a definitive rejection.
- Check every slot by index and order ID. A slot with an unsettled leg blocks
  readiness even when it looks empty. Use AccountCore free plus reserved base
  minus the target base quantity, in the same size units used for orders.
- `StartKuru2Sweep` requests the existing one-shot Relay shutdown procedure.
  It closes signing across keys, waits for finality past the latest deadline,
  cancels remaining slots and verifies the result. An empty read cannot
  substitute for completion of that procedure. The reducer still needs
  terminal order evidence to finish accounting.

## Limits before live integration

The reducer uses conservative rules where the workers differ. Lighter can
reject an unacknowledged placement at the settlement deadline. This prototype
stops on unresolved exposure unless the adapter supplies definitive rejection
evidence. It also requires a final open-orders check for every policy and
keeps the original settlement deadline across repeated disconnects.

Native modify groups, Hyperliquid group fill attribution, transaction nonces,
venue-specific history pagination and the conversion of decisions into timed
order events remain outside this prototype. Compare decisions with the live
worker before allowing the reducer to dispatch any actions. During shadow
comparison the existing worker alone sends requests and emits events.

Run `cargo test -p monte-venues --lib recovery::tests` for the pure model or
`cargo test -p monte-venues --lib recovery` for the wider regression suite.
