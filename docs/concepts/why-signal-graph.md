# Why a Signal Graph?

Most trading codebases drift into one of two failure modes: **research-to-production skew** (features prototyped in pandas and rewritten by hand in a compiled language) or **monolithic strategy callbacks** (every strategy maintaining its own ad-hoc books, EMAs, and guards inside `on_book` / `on_trade`).

`monte` avoids both by modeling all market-state computation as a **reactive DAG (`SignalGraph`)** configured in Python and executed in Rust.

Key takeaways:

- **One graph from research to live:** `signal_sampling`, `strategy_simulation`, and `monte_bot` run the exact same Rust `SignalGraph` over the exact same packet lifecycle.
- **Compute once, reuse everywhere:** deterministic content-hashed IDs deduplicate shared sub-Signals, and dirty propagation only re-evaluates nodes whose inputs actually changed.
- **Deterministic order by construction:** explicit dependencies are validated and topologically sorted at startup, eliminating hidden callback-ordering bugs.
- **First-class validity:** every node outputs `(value, is_valid)`, so stale feeds, thin books, and warmup periods propagate automatically and stop Actors from quoting on bad numbers.
- **Clean boundary between valuation and execution:** Signals estimate state and fair value; Actors are terminal consumers that never feed back into the graph.

## Contents

- [Comparing the Approaches](#comparing-the-approaches)
- [1. Zero Research-to-Production Skew](#1-zero-research-to-production-skew)
- [2. Composition Over Monoliths](#2-composition-over-monoliths)
- [3. Deduplication and Minimal Hot-Path Work](#3-deduplication-and-minimal-hot-path-work)
- [4. Deterministic Ordering and Startup Validation](#4-deterministic-ordering-and-startup-validation)
- [5. First-Class Validity Propagation](#5-first-class-validity-propagation)
- [6. Clean Separation Between Valuation and Execution](#6-clean-separation-between-valuation-and-execution)
- [When Not to Put Logic in the Signal Graph](#when-not-to-put-logic-in-the-signal-graph)
- [Next Steps](#next-steps)

## Comparing the Approaches

| Concern | Pandas research + manual prod rewrite | Monolithic strategy callbacks | Reactive `SignalGraph` |
| --- | --- | --- | --- |
| **Train / serve parity** | Poor — subtle differences in timestamps, fills, or rounding creep in during rewrites | Moderate — live and sim match only if every strategy is carefully kept in sync | Exact — one serialized graph runs in sampling, simulation, and live |
| **Regime filters** | Often live in a notebook filter and get forgotten in prod | Scattered `if` checks duplicated across strategies | Signals in the graph (`Cond`, spread/staleness guards) enforced everywhere |
| **Shared computation** | N/A offline; often duplicated in prod | Every strategy recomputes its own midpoints, EMAs, and trade flow | Content-hashed nodes are instantiated and computed once |
| **Callback ordering** | Vectorized columns hide event-order bugs | Fragile — depends on manual call order inside `on_book` / `on_trade` | Topological sort over explicit `dependencies()` |
| **Missing / stale data** | `NaN`s handled ad hoc in pandas | Easy to accidentally trade on a stale float or `0.0` | Explicit `(value, is_valid)` pair checked by every consumer |
| **Iteration speed** | Fast to prototype, slow and risky to ship | Slow — every experiment requires editing and rebuilding strategy code | Fast — compose existing Rust primitives from Python without recompiling |

## 1. Zero Research-to-Production Skew

In quantitative trading, the most expensive bugs are silent mismatches between what a model saw during fitting and what it sees live: slightly different EMA decay math, a book snapshot handled differently, a trade arriving before a book diff, or a wide-spread filter applied in a notebook `DataFrame` but omitted in the live bot.

With a `SignalGraph`, you never reimplement a Signal to ship it:

```mermaid
flowchart LR
    Py["Python Signal Spec"] --> JSON["Serialized Graph (JSON)"]
    JSON --> Samp["signal_sampling (Rust)"]
    JSON --> Sim["strategy_simulation (Rust)"]
    JSON --> Live["monte_bot (Rust)"]
```

- `signal_sampling` replays recorded segments through `MarketDataEngine` and `SignalGraph` to emit `samples.csv`.
- After fitting weights or trees in Python, you express the fitted valuation as Signals (`LinearCombination`, `Expression`, `Cond`, `TreeEnsemble`) and hand the exact same graph to `strategy_simulation` and `monte_bot`.
- Regime guards (wide spreads, stale reference venues, insufficient depth) live in the graph too, so simulation and live trading pause in the exact same conditions.

## 2. Composition Over Monoliths

A Signal compresses high-dimensional, streaming market data (every level of multiple order books plus every trade print) into a single `(value, is_valid)` stream.

When Signals are small, single-purpose nodes:

- **Most research ideas need zero Rust changes.** Cross-venue fair values, spread-adjusted signals, EMA-smoothed impulses, and regime switches are composed directly in Python from existing library Signals (`Midpoint`, `Microprice`, `PriceForSize`, `EMA`, `LinearCombination`, `Expression`, `Cond`, `Hold`).
- **Custom Rust is reserved for genuine new state.** When an idea needs custom streaming state or raw venue-specific metadata (such as reconstructing multi-print sweeps via `Signal::on_market_data_update`), you write one focused, reusable Rust `Signal` instead of burying that state inside a single strategy.
- **Every intermediate node is inspectable.** Because sub-Signals are named nodes in the graph, you can sample any intermediate feature in `signal_sampling` or inspect it in `Signal Viewer` without adding temporary logging code.

## 3. Deduplication and Minimal Hot-Path Work

A reactive DAG is not just cleaner to read — it is well suited to low-latency execution:

- **Content-hashed deduplication:** Python serializes nested Signals by deterministic ID derived from their type and parameters. If ten derived Signals and two Actors all depend on `Microprice("BINANCE.BTCUSDT")`, Rust instantiates and updates that node **once**.
- **Dirty-flag propagation:** A derived Signal only runs when at least one upstream dependency reports a value or validity change. Unchanged branches of the graph do zero work on a packet.
- **Scoped event subscriptions:** Source Signals declare the exact instruments and callback types they need (book updates, trade updates, or filtered raw `MarketDataUpdate` payloads via `MarketDataUpdateFilter`), so irrelevant traffic never wakes them.

## 4. Deterministic Ordering and Startup Validation

In hand-wired event loops, it is easy to introduce subtle bugs where component B reads component A's state before A has processed the current packet — or where two strategies disagree because they registered callbacks in a different order.

In `SignalGraph`:

- **Dependencies define execution order.** If `B` depends on `A`, `A` is guaranteed to run before `B` within every propagation pass; unrelated Signals run in deterministic Signal ID order.
- **Broken graphs fail fast at startup.** Missing references, duplicate IDs, cycles, or invalid parameters are rejected when `SignalGraph::from_configs` builds the graph — before simulation or live order entry ever starts.
- **Packet phases are explicit.** Every packet runs market updates, end-of-packet settlement, and after-packet cleanup (such as impulse resets) in a fixed order across all runtime modes.

## 5. First-Class Validity Propagation

Trading on a stale, uninitialized, or illiquid number is far worse than not quoting at all. In ad-hoc code, "missing" gets overloaded with `0.0`, `NaN`, or the last seen price, and every consumer has to remember to guard against it.

Every Signal in `SignalGraph` carries an explicit boolean `is_valid` alongside `value`:

- A `BookField` goes invalid if the requested level disappears.
- `PriceForSize` / `PriceForNotional` go invalid if displayed depth is too thin.
- A source Signal goes invalid if its underlying `Feed` goes stale or disconnects.
- Composed Signals propagate invalidity downstream automatically unless a node explicitly handles it (for example, `Cond` or `Hold`).
- Terminal consumers act on `is_valid`: `signal_sampling` writes a blank cell, and Actors pull or suppress orders rather than quoting on a stale valuation.

## 6. Clean Separation Between Valuation and Execution

`SignalGraph` enforces a one-way dataflow boundary:

```text
MarketDataEngine (Feeds) -> SignalGraph (Valuations & Regimes) -> Actors (Orders)
```

- **Signals answer "what is happening / what is fair value?"**
- **Actors (`Quoter`, `Aggressor`) answer "given those Signals, my position, and venue rules, what orders should be resting?"**
- **Terminal consumers never feed back into the graph.** Because Actors sit strictly after the graph settles, you can swap or sweep Actor parameters, test the same fair value across different Actor types, or sample the graph offline without any execution coupling.

## When Not to Put Logic in the Signal Graph

A Signal graph is the right abstraction for streaming market state and valuations, not for everything:

- **Execution and risk mechanics belong in Actors and the Order Manager.** Order state machines, cancel/modify pipelining, rate limits, inventory skew, and kill switches are execution concerns, not market-data Signals (with narrow, explicit exceptions like `exclude_own_orders` on `Microprice`).
- **Offline model fitting and diagnostics belong in Python.** Regressions, tree fitting, markout tables, and plotting run over the `samples.csv` that `signal_sampling` produces — the Signal graph's job is to generate leak-free features and then run the fitted model in production.
- **Deeply stateful logic should be a dedicated Rust `Signal`, not a giant `Expression`.** Composition shines for algebraic combinations, filters, and smoothing; if a formula becomes hard to read or needs custom data structures, implement a clean Rust `Signal` node and compose it back into the graph.

## Next Steps

- How the graph works in detail: [Signals](signals.md) and [Signal Callbacks](signal-callbacks.md).
- How configs serialize and validate: [Object Configuration](../architecture/object-configuration.md).
- Exact packet and callback ordering: [Packet Lifecycle](../architecture/packet-lifecycle.md).
- End-to-end research loop: [Quant Workflow](../quant-workflow.md).
