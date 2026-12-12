# Headless Signal Runner

`monte_signal_runner` runs a configured [Signal Graph](../concepts/signals.md)
over live NATS market data and streams named Signal outputs to external
consumers — without actors, order managers, wallets, or venue order entry.

It drives the same `MarketDataEngine`, `VenueEventLoop`, and
[Feed Validity](../architecture/feed-validity.md) rules as `monte_bot`, so
live Signal values match offline [Signal Sampling](../core-workflow/signal-sampling.md)
and [Strategy Simulation](../core-workflow/build-a-strategy.md).

## Contents

- [Architecture](#architecture)
- [Configuration Schema](#configuration-schema)
  - [Building Configs In Python](#building-configs-in-python)
- [CLI Reference](#cli-reference)
- [Output Sinks](#output-sinks)
- [Output Envelope Format](#output-envelope-format)
  - [Reconnect And Consumer Contract](#reconnect-and-consumer-contract)
- [Evaluation, Throttling, And Validity Semantics](#evaluation-throttling-and-validity-semantics)
- [Extension Repo Usage](#extension-repo-usage)

## Architecture

```mermaid
flowchart LR
    Rec[Recorders] --> NATS[(NATS Live Stream)]
    NATS --> Consume[live_consume::NatsClient]
    Consume --> Health[FeedHealth: staleness, silence, gaps]
    Health --> Loop[VenueEventLoop]
    Loop --> Engine[MarketDataEngine: Feeds + SignalGraph]
    Engine --> Gate[Per-output throttle, deadband, validity gate]
    Gate --> Sink[Sink: NATS / TCP / Unix / Stdout]
```

- **No execution path:** no actors, signing keys, wallet locks, or post-trade
  files are created.
- **Clean stream separation:** operational logs (startup version line, feed
  validity notices, periodic status lines, shutdown summary) are written to
  `stderr` so `stdout` remains pure newline-delimited JSON when using the
  `stdout` sink.

## Configuration Schema

A `SignalRunnerConfig` JSON document rejects unknown fields
(`deny_unknown_fields`) at every level:

```json
{
  "group": "fair_values",
  "feeds": [
    { "instrument": "BINANCE.BTCUSDT" },
    { "instrument": "OKX.BTCUSDTP" }
  ],
  "signals": [
    {
      "id": "Midpoint:0123456789abcdef",
      "type": "Midpoint",
      "instrument": "BINANCE.BTCUSDT"
    }
  ],
  "outputs": [
    {
      "name": "btc_mid",
      "signal_id": "Midpoint:0123456789abcdef",
      "min_publish_interval_ms": 25,
      "min_delta": 0.05
    }
  ],
  "sink": {
    "type": "nats",
    "subject_prefix": "signal"
  },
  "onchain_blocks": "finalized",
  "max_book_depth_bps": 200.0,
  "feed_overrides": {
    "BINANCE.BTCUSDT": {
      "channel": "bbo",
      "stale_age_seconds": 5.0
    }
  },
  "stale_feed_age_seconds": 30.0,
  "max_feed_silence_seconds": {
    "BINANCE.BTCUSDT": 30.0
  }
}
```

### Top-level fields

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `group` | string | Yes | Non-empty ASCII subject token (`[A-Za-z0-9_-]+`) naming this runner's output namespace. |
| `feeds` | array of `{instrument}` | No | Market-data Feeds to construct and subscribe to. When omitted or empty, inferred from the instruments subscribed by `signals`. When provided, must cover every instrument subscribed by `signals`. |
| `feed_settings` | map keyed by instrument | No | [Per-instrument Feed settings](../concepts/strategies/config.md#feed-settings) control seeding, whether trades lead the book, and depth caps. Per-instrument `max_book_depth_bps` takes precedence over the top-level value. |
| `feed_overrides` | map `<instrument> -> {channel?, subject?, stale_age_seconds?}` | No | Per-instrument stream and staleness overrides. `channel` (lowercase `[a-z0-9_]` without leading/trailing `_`) and `subject` (concrete NATS subject with no wildcards or whitespace) are mutually exclusive; `stale_age_seconds` (`> 0`, `<= 86400`) overrides top-level `stale_feed_age_seconds` (and default silence limit when `max_feed_silence_seconds` is unset for that Feed). |
| `signals` | array of `SignalConfig` | No | Signal definitions forming the `SignalGraph`. Validated for known types, dependency existence, and acyclicity. |
| `outputs` | array of `SignalOutputConfig` | Yes | Non-empty list of named outputs to stream. |
| `sink` | `SignalSinkConfig` | Yes | Output transport (`nats`, `tcp`, `unix`, or `stdout`). |
| `onchain_blocks` | `"finalized"` \| `"proposed"` | No | Live stream channel for on-chain venue Feeds (`default` vs `proposed`). Defaults to `"finalized"`. Off-chain Feeds read `default` unless overridden via `feed_overrides` or `subjects`. |
| `max_book_depth_bps` | number (`>= 0`) | No | Default level-venue book depth cap in basis points (`0` keeps every level; omitted uses Monte's default). |
| `max_feed_silence_seconds` | map `<instrument> -> number` | No | Per-instrument silence timeout overrides in seconds (`> 0`, `<= 86400`). Defaults to the Feed's effective `stale_age_seconds` off-chain and `60 + stale_age_seconds` on-chain. |
| `stale_feed_age_seconds` | number (`> 0`, `<= 86400`) | No | Default arriving-data age limit in seconds before marking a Feed stale. Defaults to `30.0`. |
| `subjects` | array of string | No | Explicit NATS subscription subjects overriding automatic derivation from `feeds`, `feed_overrides`, and `onchain_blocks`. Explicit non-default concrete channels (such as `md.binance.btcusdt.bbo` or `md.binance.*.bbo`) are accepted; wildcards spanning multiple channels (such as `md.binance.btcusdt.*` or `md.>`) and overlapping patterns are rejected. Incoming messages on unexpected subjects for tracked Feeds are ignored. |

### Output entries (`outputs[]`)

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `name` | string | Yes | Unique ASCII subject token (`[A-Za-z0-9_-]+`) identifying this output within `group`. |
| `signal_id` | string | Yes | `SignalId` present in `signals`. |
| `min_publish_interval_ms` | integer (`>= 0`) | No | Minimum elapsed milliseconds between emitted values while validity is unchanged. |
| `min_delta` | number (`> 0`) | No | Minimum absolute difference from the last published numeric value required before emitting again while validity is unchanged. |

### Building Configs In Python

Use `monte.signal_runner` to build deterministic configs directly from Python
`Signal` objects, collecting transitive signal dependencies and inferring
`feeds` automatically:

```python
from monte.signal_runner import NatsSink, SignalOutput, SignalRunnerConfig
from monte.signals import Constant, EMA, LinearCombination, Midpoint, TimeClock

btc_mid = Midpoint("BINANCE.BTCUSDT")
okx_mid = Midpoint("OKX.BTCUSDTP")
clock = TimeClock(0.5)
btc_ema = EMA(btc_mid, clock, Constant(10.0))
fair_value = LinearCombination(weights=[0.6, 0.4], signals=[btc_ema, okx_mid])

config = SignalRunnerConfig(
    group="fair_values",
    outputs=[
        SignalOutput(
            name="btc_fair_value",
            signal=fair_value,
            min_publish_interval_ms=25,
            min_delta=0.05,
        ),
    ],
    sink=NatsSink(subject_prefix="signal"),
)

# Validate generated JSON against the Rust binary before deploying:
print(config.validate_with_binary())
```

## CLI Reference

```sh
target/release/monte_signal_runner \
  --config /path/to/signal_runner.json \
  --nats-url nats://user:pass@127.0.0.1:4222
```

| Flag | Description |
| --- | --- |
| `--config <PATH>` | Required path to `SignalRunnerConfig` JSON. |
| `--validate-only` | Validate config schema, `SignalGraph`, `TimeClock` configuration, and NATS subject mapping, then exit without connecting to NATS or opening the sink. |
| `--secrets-env <PATH>` | Load environment variables (such as `NATS_URL`) from a dotenv file before resolving NATS credentials. |
| `--nats-url <URL>` | NATS server URL (also accepts `--nats-addr`). Falls back to `NATS_URL`, then `NATS_ADDR`, then `nats://127.0.0.1:4222`. |
| `--allow-unauthenticated-nats` | Allow connecting to NATS without user/password or token credentials in `NATS_URL`. Required for local unauthenticated NATS servers, matching `monte_bot`. |
| `--subject <SUBJECT>` | Repeatable explicit market-data subscription subject overriding `config.subjects` and automatic derivation. |
| `--max-packets <N>` | Stop cleanly after processing `N` market-data packets. `--max-packets 0` assembles the engine and exits without connecting to NATS. |
| `--max-messages <N>` | Stop cleanly after receiving `N` NATS messages (including heartbeats and empty envelopes). |
| `--status-every-messages <N>` | Print a status line to `stderr` every `N` NATS messages (`0` disables; default `1000`). |
| `--busy-poll` | Spin on the NATS socket instead of sleeping in the kernel (dedicates a CPU core for lower tail latency). |
| `--pin-cpu <CPU>` | Pin the main event-loop thread to a CPU core (Linux only). |

`SIGINT` and `SIGTERM` trigger a graceful shutdown that flushes buffered sink
output before exiting.

## Output Sinks

| `sink.type` | Fields | Wire framing | Backpressure & reconnect |
| --- | --- | --- | --- |
| `"nats"` | `subject_prefix` (optional, default `"signal"`) | One UTF-8 JSON envelope published on `<prefix>.<group>.<name>`. | Dedicated background publisher thread with bounded queue; answers server pings, logs permission denials on powers of two, reconnects with backoff even during market silence, and replays the latest envelope per output in strictly ascending `sequence` order after reconnect. Synchronous drops do not advance runner publish state and schedule a bounded retry even during market silence. |
| `"tcp"` | `addr` (`host:port`) | Newline-delimited JSON (`\n`) written with `TCP_NODELAY`. | Dedicated background writer thread with bounded queue, write timeout, and peer-disconnect detection; reconnects with backoff even during silence and replays the latest envelope per output (including `valid: false`) in strictly ascending `sequence` order after reconnect. |
| `"unix"` | `path` (Unix platforms only) | Newline-delimited JSON (`\n`) over a `UnixStream`. | Same non-blocking background writer, reconnect, and ascending-sequence current-state replay behavior as `tcp`. |
| `"stdout"` | *(none)* | Newline-delimited JSON (`\n`) flushed per envelope to `stdout`. | Handles `BrokenPipe` cleanly without panicking; operational logs go to `stderr`. |

## Output Envelope Format

Every emitted update is serialized as a JSON object with `schema_version: 1`:

```json
{
  "schema_version": 1,
  "session_id": "signal_runner-12345-1730000000000000000",
  "sequence": 1,
  "group": "fair_values",
  "name": "btc_mid",
  "signal_id": "Midpoint:0123456789abcdef",
  "value": 101250.5,
  "valid": true,
  "event_ts_ns": 1730000000000000000,
  "received_ts_ns": 1730000000001200000,
  "published_ts_ns": 1730000000001245000
}
```

- `session_id`: unique per-runner session identifier generated at startup so
  downstream consumers can detect runner restarts.
- `sequence`: strictly increasing per `session_id` starting at `1` across
  emitted envelopes so consumers can order updates and detect in-transit drops.
- `value`: JSON number (`SignalValue::Number` / `SignalValue::Integer`), JSON
  string (`SignalValue::Text`), or `null` when `valid` is `false`.
- `valid`: `true` only when the Signal's own `is_valid` is `true`, its numeric
  value (if any) is finite, **and** every Feed instrument that the Signal
  transitively depends on is valid (`MarketDataEngine::feed_is_valid`).
- `event_ts_ns`: source event timestamp (or packet receive timestamp / scheduled
  `TimeClock` boundary when no source event timestamp is carried).
- `received_ts_ns`: monotonic local wall timestamp when the runner took the
  envelope or timed event.
- `published_ts_ns`: local wall timestamp when the output envelope was stamped
  for emission (`>= received_ts_ns`).

### Reconnect And Consumer Contract

- `sequence` is strictly increasing per `session_id` across emitted envelopes.
- On reconnect, the sink replays the latest known state per output in strictly
  ascending `sequence` order (including `valid: false` invalidations).
- Consumers should track high-water marks per `(session_id, group, name)` —
  ignoring envelopes with `sequence <= last_seen` so stateful snapshots are
  idempotent and one-shot impulse Signals are not re-triggered on reconnect —
  and enforce an independent receiver-side staleness TTL.

## Evaluation, Throttling, And Validity Semantics

1. **End-of-Packet (EOP) emission:** After every update in a `MarketDataPacket`
   is applied and `on_before_end_of_packet` settles — and **before**
   `on_after_packet` clears impulse Signals — all outputs are evaluated.
2. **Health maintenance and `TimeClock` callbacks:** Due Feed health maintenance
   (expired gap-hold releases, silence checks, trailing throttled publishes,
   and bounded retries for synchronously rejected sink emissions)
   runs immediately without waiting for queued NATS packets to drain, applying
   both gap-hold releases and silence holds before evaluating outputs once.
   `TimeClock` callbacks prefer draining buffered packets first (up to a bounded
   batch cap so bursts cannot starve clocks), then run `on_time_clock`,
   `on_before_end_of_packet`, output evaluation, `on_time_clock_cleanup`, and
   `on_after_packet`.
3. **Per-output transitive Feed validity:** Each output tracks the exact set of
   Feed instruments subscribed by its Signal and transitive Signal dependencies.
   While any of those Feeds is unseeded, stale (late data or silent), gapped
   (skipped `publisher_sequence`), or crossed, that output is treated as invalid
   without affecting outputs whose Feeds remain healthy. Strictly older
   out-of-order off-chain packets within the same publisher session are dropped
   so delayed data cannot overwrite a fresh book.
4. **Immediate validity-transition emission:** Any transition between
   `valid: true` and `valid: false` (whether from Signal logic such as
   `Cond(..., Invalid())` or from Feed staleness, silence, gaps, crossing, or
   recovery) publishes **immediately**, bypassing both `min_publish_interval_ms`
   and `min_delta`. Outputs stay silent at startup until first valid, and do not
   re-emit repeated `valid: false` envelopes while already invalid.
5. **Deadband and trailing-edge throttle:** While an output remains valid and
   its value changes (or an impulse Signal marks itself dirty), `min_delta`
   compares `abs(current - last_published)` against the threshold so gradual
   drift still publishes once cumulative movement reaches `min_delta`, and
   `min_publish_interval_ms` compares elapsed time since the last emission.
   Updates suppressed solely by `min_publish_interval_ms` schedule a trailing
   flush once the interval elapses.

## Extension Repo Usage

[Extension repos](../core-workflow/extension-repo.md) with custom Rust Signals
can expose a custom `monte_signal_runner` binary using the same library
entrypoint pattern as `monte_bot`:

```rust
use monte_core::build_info::ExtensionBuildInfo;
use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    monte_runtime::signal_runner::run_cli_with_extension(
        env::args().skip(1),
        &my_signals::signal_registry(),
        ExtensionBuildInfo::new(env!("CARGO_PKG_NAME"), env!("EXTENSION_GIT_COMMIT")),
    )
}
```

When validating Python configs against your extension binary, set
`MONTE_SIGNAL_RUNNER_BINARY=/path/to/monte_signal_runner` (or
`MONTE_CARGO_MANIFEST_PATH=/path/to/extension/Cargo.toml`).
