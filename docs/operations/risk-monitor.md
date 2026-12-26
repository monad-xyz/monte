# Risk Monitor

The **Risk Monitor** (`risk_monitor`, package `monte-risk-monitor`) is an
independent process that runs on a production host or on a separate host for
redundancy, watches live strategy telemetry over NATS, tracks its own
cumulative per-strategy drawdown across strategy restarts, enforces `Stopped`
mode through the strategy control bus when a strategy breaches its configured
drawdown limit, and can optionally cancel an offline strategy's resting venue
orders via its live startup pre-check.

- **Last line of defense:** strategies still enforce their own in-process
  `pnl_monitor_params` (`drawdown_reduce` and `drawdown_shutdown`). The Risk
  Monitor sits outside `monte_bot` so a strategy restart, a misconfigured or
  raised in-process limit, or a LiveViewer high-water-mark reset cannot silently
  clear accumulated losses.
- **Persistent latch:** once drawdown reaches `drawdown_shutdown`, the monitor
  latches that strategy, writes state atomically to `state.json`, and keeps
  re-enforcing `Stopped` mode until an operator explicitly clears the latch.
- **Offline venue cancel (opt-in):** `monte_bot` publishes
  `strategy.<id>.status` every 250 ms as a heartbeat. If a strategy with
  `venue_cancel` configured goes silent for `stale_offline_seconds` while the
  monitor is connected to NATS, the monitor runs the strategy's live startup
  pre-check (`monte_bot --live --max-messages 0`) to cancel its resting orders
  on every configured venue.
- **Cancel-only stop:** putting a strategy in `Stopped` mode — or running an
  offline venue cancel — cancels resting orders and blocks new ones, but does
  **not** flatten open inventory; see
  [Risk And Shutdown Behavior](../architecture/prod-strategy-architecture.md#risk-and-shutdown-behavior).

Related docs:
- [Running Live Strategies](live-strategies.md) — launching and operating
  `monte_bot`.
- [Prod Strategy Architecture](../architecture/prod-strategy-architecture.md) —
  strategy telemetry, control commands, and `Stopped` mode semantics.
- [Live Deployment Design](../architecture/live-deployment-design.md) — prod
  host services and NATS topology.
- [NATS Server](nats-server.md#authentication) — per-user NATS authentication
  and subject permissions.
- [Config Schema](../reference/config-schema.md#risk-monitor-config) — JSON
  policy schema reference.

## Contents

- [Overview](#overview)
  - [Why A Separate Process](#why-a-separate-process)
  - [What It Does Not Do](#what-it-does-not-do)
- [Telemetry And Control Fit](#telemetry-and-control-fit)
- [Running The Risk Monitor](#running-the-risk-monitor)
  - [CLI Flags](#cli-flags)
  - [Separate Host](#separate-host)
  - [Example Systemd Unit](#example-systemd-unit)
  - [NATS Permissions](#nats-permissions)
- [Configuration](#configuration)
  - [Policy Fields](#policy-fields)
  - [Validation](#validation)
- [Behavior And Safety Semantics](#behavior-and-safety-semantics)
  - [Cumulative Ledger And Session Carry](#cumulative-ledger-and-session-carry)
  - [Latching And State Persistence](#latching-and-state-persistence)
  - [Control Retries And Confirmation](#control-retries-and-confirmation)
  - [Observe-Only Mode](#observe-only-mode)
  - [Staleness Monitoring](#staleness-monitoring)
  - [Offline Venue Cancel](#offline-venue-cancel)
  - [Invalid PnL Marks](#invalid-pnl-marks)
  - [Status Sequence Handling](#status-sequence-handling)
- [Audit Output](#audit-output)
- [Clearing A Latch](#clearing-a-latch)
- [Limitations](#limitations)

## Overview

### Why A Separate Process

Each live `monte_bot` process runs an in-strategy **PnL monitor** configured by
`pnl_monitor_params` in `strategy.json` (see
[PnL Monitor](../concepts/strategies/README.md#pnl-monitor)). That in-process
monitor resets its PnL and high-water mark to zero whenever `monte_bot`
restarts, and operators can raise its thresholds or reset its high-water mark in
memory from LiveViewer.

The **Risk Monitor** runs out of process in `crates/risk_monitor`:

- It subscribes to strategy status telemetry over NATS and maintains its own
  cumulative per-strategy PnL, high-water mark, drawdown, and latch state on
  disk.
- Neither a `monte_bot` restart nor a LiveViewer high-water-mark reset resets
  the Risk Monitor's ledger or clears an active latch.
- If a latched strategy is switched back to `Normal` (or any non-`Stopped`
  mode) before the latch is cleared, the Risk Monitor immediately sends
  `set_mode: Stopped` again.

### What It Does Not Do

- **It does not flatten inventory.** Sending `set_mode: Stopped` — or running
  an offline venue cancel — cancels resting orders and prevents new orders,
  matching `monte_bot`'s `Stopped` mode
  ([Risk And Shutdown Behavior](../architecture/prod-strategy-architecture.md#risk-and-shutdown-behavior)).
  Open positions remain exposed to market moves, so drawdown can continue
  growing after a stop.
- **It does not recompute PnL independently yet.** It evaluates the `pnl` and
  `pnl_mark_valid` fields published by each strategy on `strategy.<id>.status`.
- **It does not send control commands on staleness.** Stale warnings
  (`status_stale`) are alert-only, and offline detection never sends NATS
  controls. When a strategy goes offline (no status for `stale_offline_seconds`
  while the monitor is connected to NATS), the monitor runs the strategy's
  venue-cancel pre-check only if `venue_cancel` is configured for that
  strategy; otherwise `status_offline` is alert-only too.
- **It does not replace in-process risk limits.** Keep `drawdown_reduce` and
  `drawdown_shutdown` configured inside each strategy's `pnl_monitor_params` as
  the primary, lowest-latency guard.

## Telemetry And Control Fit

The Risk Monitor uses the same NATS telemetry and operator control subjects as
LiveViewer (see
[Telemetry And Control](../architecture/prod-strategy-architecture.md#telemetry-and-control)):

```mermaid
flowchart LR
    Strat["Strategies (monte_bot)"] -->|"strategy.<id>.status (250 ms)"| NATS["nats-server"]
    NATS -->|"strategy.*.status"| RM["Risk Monitor (risk_monitor)"]
    RM -->|"strategy.<id>.control (set_mode: Stopped)"| NATS
    NATS -->|"strategy.<id>.control"| Strat
    Op["Operator (--clear-latch)"] <-->|"risk_monitor.control"| NATS
    NATS <-->|"risk_monitor.control"| RM
    RM -.->|"offline (venue_cancel): monte_bot pre-check"| Venues["Venues (resting orders)"]
```

- **Status input (heartbeat):** subscribes to `strategy.*.status` by default
  (configurable with `--strategy-subject`). `monte_bot` publishes a status
  every `250 ms`, carrying `strategy_id`, `session_id`, `sequence`, `mode`,
  `pnl`, `pnl_mark_valid`, and the strategy's `control_subject`. The monitor
  uses this stream as each strategy's heartbeat: silence past
  `stale_offline_seconds` while connected to NATS marks the strategy
  **offline** (the monitor's own NATS disconnect never counts).
- **Strategy control output:** when enforcing a drawdown latch on an online
  strategy, sends the existing operator control request to the strategy's
  reported `control_subject`:

  ```json
  {
    "strategy_id": "Strategy:example",
    "command": "set_mode",
    "mode": "Stopped",
    "reason": "risk_monitor: ..."
  }
  ```

- **Offline venue cancel (opt-in):** when a strategy with `venue_cancel`
  configured goes offline, the monitor does not send a NATS control (the
  strategy may be dead or unreachable). Instead, it runs `monte_bot`'s local
  live startup pre-check (`--live --max-messages 0`) to cancel resting orders
  directly on the strategy's configured venue(s); see
  [Offline Venue Cancel](#offline-venue-cancel).
- **Monitor control input:** subscribes to `risk_monitor.control` (configurable
  with `--control-subject`) to serve `clear_latch` requests from operators.

## Running The Risk Monitor

Build the release binary from the repo root:

```sh
cargo build --release -p monte-risk-monitor --bin risk_monitor
```

Validate the policy config offline first:

```sh
target/release/risk_monitor \
  --config /etc/monte/risk-monitor.json \
  --validate-only
```

Start an enforcing run against an authenticated local NATS server:

```sh
target/release/risk_monitor \
  --config /etc/monte/risk-monitor.json \
  --nats-url nats://risk_monitor:secret@127.0.0.1:4222 \
  --output-dir /data/risk_monitor
```

To verify thresholds against live telemetry without latching, writing state, or
sending any control requests, start in observe-only mode:

```sh
target/release/risk_monitor \
  --config /etc/monte/risk-monitor.json \
  --nats-url nats://127.0.0.1:4222 \
  --output-dir /data/risk_monitor \
  --observe-only
```

> **Deployment status:** `scripts/deployment/services.py` does not yet generate
> a managed systemd unit or `nats-auth` credentials for `risk_monitor` (planned
> in a follow-up change). Run it manually or via a host-local unit such as the
> example below.

### CLI Flags

| Flag | Default | Description |
| --- | --- | --- |
| `--config <PATH>` | *(none)* | Path to the JSON policy config. Required for a monitor run and `--validate-only`. |
| `--nats-url <URL>` | `NATS_URL`, then `NATS_ADDR`, then `nats://127.0.0.1:4222` | NATS server URL. |
| `--allow-unauthenticated-nats` | off | Permit connecting without credentials in the NATS URL. Enforcing runs reject unauthenticated URLs unless this flag is set; `--observe-only` does not require credentials. |
| `--strategy-subject <SUBJECT>` | `strategy.*.status` | NATS subject to subscribe to for strategy status telemetry. Repeatable. |
| `--output-dir <DIR>` | `/data/risk_monitor` | Directory for the JSONL audit event log, default `state.json` location, and temporary per-attempt `venue_cancel/` directories. |
| `--state-path <PATH>` | `<output-dir>/state.json` | Explicit path for the persisted ledger and latch state file. |
| `--observe-only` | off | Subscribe, evaluate drawdown, and write audit events only. Never latches, never reads or writes `state.json`, never sends control requests, and never runs offline venue cancels (audits `observe_only_would_cancel` instead). |
| `--control-subject <SUBJECT>` | `risk_monitor.control` | NATS request subject the monitor listens on for `clear_latch` commands (and that `--clear-latch` sends to). |
| `--monte-bot-bin <PATH>` | sibling `monte_bot` beside `risk_monitor`, else `monte_bot` on `PATH` | Path to the `monte_bot` binary spawned for offline venue cancel (`venue_cancel`). Defaults to `monte_bot` in the same directory as the running `risk_monitor` executable, falling back to `monte_bot` on `PATH` when the executable path is unavailable. |
| `--clear-latch <STRATEGY_ID>` | *(none)* | One-shot operator command. Sends `{"command":"clear_latch","strategy_id":"<STRATEGY_ID>"}` to `--control-subject`, prints the reply, and exits `0` if accepted or `1` otherwise. |
| `--validate-only` | off | Load and validate `--config`, then exit without connecting to NATS or touching state/output files. |
| `--help`, `-h` | — | Print usage and exit. |

### Separate Host

The monitor can run on a different host from the strategies for redundancy. It
has no localhost assumption: point `--nats-url` at a NATS endpoint the monitor
host can reach (with credentials), and keep `--state-path` and `--output-dir`
on the monitor host's own disk. A prod host's NATS listens on `127.0.0.1` by
default, so this needs a NATS listener and user permissions reachable from the
second host; the permissions under [NATS Permissions](#nats-permissions) still
apply. The monitor evaluates only the statuses that reach it, so its ledger is
as fresh as that NATS link.

**Venue-cancel caveat on a separate host:** wallet and API-key locks are per
host, so enabling `venue_cancel` on a host other than the strategy's loses the
same-host lock fence — a monitor-side NATS outage or partition could make a
live strategy look offline and run its pre-check against it (and race on-chain
transaction nonces). It also requires `monte_bot` and each configured
strategy's `runtime.json`, `strategy.json`, and `secrets.env` on the monitor
host. See [Offline Venue Cancel](#offline-venue-cancel) before configuring
`venue_cancel` off-host.

### Example Systemd Unit

This is an **example** unit for running `risk_monitor` manually on a production
host until managed deployment support is added:

```ini
# Example only — not generated by services.py yet.
[Unit]
Description=Monte Risk Monitor
After=network-online.target nats-server.service
Wants=nats-server.service

[Service]
Type=simple
User=monte
Group=monte
EnvironmentFile=/etc/monte/risk-monitor-nats.env
ExecStart=/srv/monte/target/release/risk_monitor \
  --config /etc/monte/risk-monitor.json \
  --output-dir /data/risk_monitor
Restart=always
RestartSec=2
UMask=0027

[Install]
WantedBy=multi-user.target
```

Put `NATS_URL=nats://<user>:<pass>@127.0.0.1:4222` in
`/etc/monte/risk-monitor-nats.env` (`0600`, owned by `monte`) rather than
passing credentials on the command line.

### NATS Permissions

When NATS authentication is enabled (see
[NATS Authentication](nats-server.md#authentication)), grant the Risk Monitor's
NATS user the following subject permissions:

| Direction | Subjects |
| --- | --- |
| Subscribe | `strategy.*.status` (plus any custom `--strategy-subject` values) and `risk_monitor.control` (or custom `--control-subject`) |
| Publish | `strategy.*.control` and `_INBOX.risk_monitor.>` (reply inbox for request-reply controls) |

An operator client invoking `--clear-latch` needs permission to publish to
`risk_monitor.control` and subscribe to its own reply inbox.

> Automated `nats-auth` provisioning for the Risk Monitor user is planned as
> part of the follow-up deployment wiring PR.

## Configuration

Policy configuration is a single JSON file passed with `--config`:

```json
{
  "drawdown_shutdown": 500.0,
  "monitor_unlisted": true,
  "stale_warn_seconds": 3.0,
  "stale_offline_seconds": 10.0,
  "strategies": {
    "Strategy:example": {
      "drawdown_shutdown": 250.0,
      "venue_cancel": {
        "runtime_config": "/etc/monte/strategies/example/runtime.json",
        "strategy_config": "/etc/monte/strategies/example/strategy.json",
        "secrets_env": "/etc/monte/strategies/example/secrets.env"
      }
    }
  }
}
```

The `drawdown_shutdown` here is the monitor's own limit, independent of the
strategy's `pnl_monitor_params`. It can be stricter than the strategy's; a good
starting point is to set it to the same `drawdown_shutdown` the strategy uses.

### Policy Fields

| Field | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `drawdown_shutdown` | number | Yes | — | Quote-currency loss from the monitor's cumulative high-water mark at which a strategy is latched and forced to `Stopped` mode. Must be finite and positive. Applies to all unlisted strategies when `monitor_unlisted` is `true`. |
| `monitor_unlisted` | boolean | No | `true` | When `true`, every strategy discovered on the status subject is evaluated using top-level `drawdown_shutdown` unless overridden in `strategies`. When `false`, only strategy IDs listed under `strategies` are evaluated. |
| `stale_warn_seconds` | number | No | `3.0` | Elapsed seconds without a status message while connected to NATS before emitting `status_stale` (alert-only). Must be finite and positive. |
| `stale_offline_seconds` | number | No | `10.0` | Elapsed seconds without a status message while connected to NATS before marking the strategy offline (`status_offline`) and triggering offline venue cancel if `venue_cancel` is configured. Must be finite and strictly greater than `stale_warn_seconds`. |
| `strategies` | map `<strategy_id> -> object` | No | `{}` | Per-strategy policy entries keyed by exact `strategy_id`. Each entry requires `drawdown_shutdown` (finite, positive) and optionally takes `venue_cancel`. |
| `strategies.<id>.venue_cancel` | object | No | *(none)* | Per-strategy only (rejected at top level). Configures the strategy's `monte_bot` inputs for [Offline Venue Cancel](#offline-venue-cancel). When omitted, offline is alert-only. |
| `venue_cancel.runtime_config` | string | Yes (in `venue_cancel`) | — | Non-empty absolute path to the strategy's `runtime.json`. Existence is not checked at config load. |
| `venue_cancel.strategy_config` | string | Yes (in `venue_cancel`) | — | Non-empty absolute path to the strategy's `strategy.json`. Existence is not checked at config load. |
| `venue_cancel.secrets_env` | string | Yes (in `venue_cancel`) | — | Non-empty absolute path to the strategy's `secrets.env`. Existence is not checked at config load. |

### Validation

Parsing is strict (`deny_unknown_fields`): unknown keys anywhere in the file
(including top-level `venue_cancel` or extra keys inside `venue_cancel`),
non-finite or non-positive thresholds, `stale_offline_seconds <=
stale_warn_seconds`, or missing, empty, or relative `venue_cancel` paths are
rejected at load time. File existence for `venue_cancel` paths is **not**
checked at config load (a missing file fails the cancel attempt at runtime).
Always run `--validate-only` before starting or restarting the monitor after a
config edit.

## Behavior And Safety Semantics

### Cumulative Ledger And Session Carry

For each monitored strategy, the Risk Monitor maintains its own quote-currency
ledger independent of the strategy's internal PnL monitor:

```text
cum_pnl         = carried_pnl + session_pnl
high_water_mark = max(high_water_mark, cum_pnl)   # initialized at 0.0
drawdown        = high_water_mark - cum_pnl
```

- When a strategy's `session_id` changes (indicating a `monte_bot` restart),
  the finished session's last valid `pnl` is folded into `carried_pnl` and a
  `session_changed` event is logged.
- Because prior session PnL is carried forward, restarting a losing strategy
  does **not** reset its drawdown back to zero.
- **Downtime blind spot:** because `monte_bot` resets its session PnL to `0` on
  relaunch and re-marks its starting inventory at launch marks, price moves
  that happen while `monte_bot` is offline between sessions are not captured in
  `carried_pnl`.

### Latching And State Persistence

- Whenever a status message has `pnl_mark_valid == true`, a finite `pnl`, and
  `drawdown >= drawdown_shutdown`, the monitor sets a **risk latch** for that
  strategy and logs `latch_set`.
- The ledger (`carried_pnl`, `high_water_mark`, session tracking) and active
  latches are persisted to `state.json` using atomic file replacement so a
  monitor restart cannot lose latch state or accumulated drawdown.
- **Fail-closed startup:** if `state.json` exists and is corrupt or unreadable,
  startup fails loudly rather than silently re-arming with a blank state.
- **No automatic clear:** a new strategy session, a PnL mark recovery, a PnL
  rebound, or a LiveViewer high-water-mark reset never clears a latch and never
  lowers the monitor's high-water mark. Only an explicit `clear_latch` command
  clears it.

### Control Retries And Confirmation

While a strategy is latched:

- Any incoming status showing a mode other than `Stopped` — including `Normal`,
  `ReducePosition`, and the auto-resuming `*Paused` or `*OutsideTradingHours`
  modes — triggers a `set_mode: Stopped` control request to the strategy's
  `control_subject` (`control_sent` / `latch_enforced`). If an operator switches
  a latched strategy to `Normal` in LiveViewer without clearing the latch first,
  the monitor reverts it back to `Stopped`.
- The monitor keeps at most one control request in flight per strategy at a
  time. On reject, timeout, or transport error (`control_rejected`,
  `control_timeout`, `control_error`), it retries with exponential backoff
  starting at `1 s` and doubling up to a `5 s` cap.
- Accepting the control request (`control_accepted`) is not treated as final
  confirmation by itself: the monitor confirms the stop only when a subsequent
  status payload reports `mode == "Stopped"`, logging `stop_confirmed` (or
  `stop_unconfirmed` if confirmation does not arrive). If orders are still
  resting when `mode == "Stopped"` is observed, it also records
  `orders_still_resting`.

### Observe-Only Mode

Running with `--observe-only` subscribes to status telemetry and runs the full
ledger and threshold evaluation, with strict safety boundaries:

- It **never** sets a latch and **never** sends any control request to any
  strategy; instead, breaching `drawdown_shutdown` logs
  `observe_only_would_stop`.
- It **never** spawns an offline venue-cancel pre-check; instead, when a
  strategy with `venue_cancel` configured goes offline, it logs
  `observe_only_would_cancel` once per offline episode.
- It **never** reads or writes `state.json`, so an observe-only run cannot
  mutate production state or be blocked by an enforcing monitor's state file.
- It does not require NATS credentials in `--nats-url`.

### Staleness Monitoring

The status stream (`strategy.<id>.status`, published by `monte_bot` every
`250 ms`) is each strategy's heartbeat:

- While the monitor is connected to NATS, if no status arrives for a discovered
  strategy for `stale_warn_seconds` (default `3.0` s), the monitor writes
  `status_stale` (alert-only).
- If connected silence reaches `stale_offline_seconds` (default `10.0` s), the
  strategy transitions to **offline** and the monitor writes `status_offline`.
- **Monitor disconnect never counts:** while the monitor's own NATS connection
  is down, staleness/offline transitions and offline venue cancels are
  suspended. On reconnect, every tracked strategy gets a fresh full
  `stale_offline_seconds` silence window before it can count as offline.
- Staleness never sends NATS control commands. Offline triggers a venue-cancel
  pre-check only for strategies with `venue_cancel` configured; all other
  strategies remain alert-only.

### Offline Venue Cancel

When a strategy with `venue_cancel` configured transitions to **offline** and
the monitor is not running with `--observe-only`, the monitor runs the
strategy's own live startup pre-check in a short-lived subprocess on a worker
thread:

```sh
<monte-bot-bin> \
  --config <runtime_config> \
  --strategy <strategy_config> \
  --secrets-env <secrets_env> \
  --live \
  --max-messages 0 \
  --allow-unauthenticated-nats \
  --output-dir <output_dir>/venue_cancel/<strategy_token>-<nanos>-<counter>
```

- **What the pre-check does:** this is the documented
  [venue pre-check](live-strategies.md#check-before-trading). It builds every
  venue from `runtime.json` (claiming the same wallet and API-key locks a live
  strategy holds; see
  [One Wallet Per Strategy](live-strategies.md#one-wallet-per-strategy)),
  cancels the resting orders each account has in the strategy's market(s)
  ([Orders Resting At Startup](live-strategies.md#orders-resting-at-startup)),
  reads account position, and exits `0` without connecting to NATS or sending
  new orders. `--allow-unauthenticated-nats` is passed because `--live` CLI
  parsing requires it without NATS credentials even though `--max-messages 0`
  exits before any NATS connection.
- **Environment, secrets, and temp directory:**
  - The subprocess inherits the monitor's environment, so lock settings such as
    `MONTE_WALLET_LOCK_DIR` must match the strategy's.
  - Secrets are passed only via the `--secrets-env` file path, never on the
    command line; `risk_monitor` itself never reads `secrets.env` and omits its
    path from `venue_cancel_started` audit records.
  - Each attempt uses a fresh directory under
    `<output_dir>/venue_cancel/<strategy_token>-<nanos>-<counter>` and removes
    it after the subprocess exits.
- **Timeout, retry, backoff, and episodes:**
  - One pre-check may run for up to `60 s`; on timeout the child is killed and
    the attempt counts as failed.
  - While the strategy remains offline, any failed attempt (spawn failure,
    missing file, non-zero exit, timeout, or full worker queue) is retried with
    exponential backoff starting at `5 s`, doubling on each failure, and capped
    at `60 s`.
  - After one `venue_cancel_succeeded` in an offline episode, no further
    attempts run for that episode.
  - Once status messages resume, the episode resets; if the strategy later goes
    silent again, the new offline episode cancels again. Reconnecting the
    monitor's own NATS connection also resets episodes and starts a fresh full
    `stale_offline_seconds` silence window.
- **Observe-only mode:** `--observe-only` never starts the cancel worker and
  never spawns `monte_bot`; on the offline transition for a strategy with
  `venue_cancel` configured it writes `observe_only_would_cancel` once per
  offline episode.
- **No cancel on a drawdown latch:** a `drawdown_shutdown` latch does **not**
  run `venue_cancel`. The strategy is online there, and `set_mode: Stopped`
  makes it cancel its own resting orders.
- **Same-host lock safety vs. separate host:** on the same host, `monte_bot`'s
  venue builders claim the same wallet and API-key locks as the live strategy
  (sharing `MONTE_WALLET_LOCK_DIR`, default `/run/monte-wallets`), so the
  pre-check refuses while the strategy process is still alive and cannot touch
  its orders. On a separate host, those locks are per host: a monitor-side NATS
  outage or network partition could make an online strategy look offline and
  run its pre-check against it — canceling its live orders and, on on-chain
  venues, racing the live strategy's transaction nonce with the shared wallet
  key. Run `venue_cancel` only when the monitor shares the host with the
  strategy (or only if you explicitly accept that risk). The monitor host also
  needs `monte_bot` and each configured strategy's `runtime.json`,
  `strategy.json`, and `secrets.env`.
- **Coverage caveat:** what gets canceled is whatever the strategy's own
  startup pre-check cancels — resting orders in the strategy's market(s) on
  every configured venue. If a venue's startup refuses (for example, orders
  resting on another market of the same account or a pending transaction),
  `monte_bot` exits non-zero and the monitor logs `venue_cancel_failed`. It
  does **not** flatten open positions.

### Invalid PnL Marks

When a status payload reports `pnl: null` or `pnl_mark_valid: false`, the
monitor leaves `high_water_mark` and `drawdown` unchanged — it never treats a
missing or invalid mark as `0`. It emits a single `pnl_mark_invalid` audit event
per invalid episode so logs do not flood while a feed is paused.

### Status Sequence Handling

Status messages carry a monotonically increasing `sequence` within each
`session_id`:

- Duplicate or older sequence numbers in the same session are ignored.
- A skipped sequence number emits `status_sequence_gap`, and the newer status
  is still applied because each status payload carries full strategy state.

## Audit Output

Each run writes newline-delimited JSON events to:

```text
<output_dir>/<monitor_session_id>-risk_events.jsonl
```

where `<monitor_session_id>` is `risk_monitor-<UTC timestamp>-<pid>`. Every
JSON line is also printed to `stdout` so systemd/journald captures the same
audit trail.

Each JSON object includes `timestamp_ns` and `event`, plus optional fields when
applicable: `strategy_id`, `session_id`, `sequence`, `mode`, `pnl`, `cum_pnl`,
`drawdown`, `threshold`, and `detail`.

| Event | Meaning |
| --- | --- |
| `monitor_started` | Risk Monitor started with its session ID and configuration. |
| `strategy_discovered` | First status received for a strategy ID. |
| `session_changed` | Strategy `session_id` changed; previous session's last valid `pnl` carried into `carried_pnl`. |
| `latch_set` | Cumulative drawdown reached `drawdown_shutdown`; strategy latched and state persisted. |
| `latch_cleared` | Operator cleared the latch via `clear_latch`; monitor high-water mark reset to current `cum_pnl`. |
| `observe_only_would_stop` | Drawdown breached `drawdown_shutdown` while running with `--observe-only` (no latch or control sent). |
| `observe_only_would_cancel` | Strategy with `venue_cancel` configured went offline while running with `--observe-only` (emitted once per offline episode; no pre-check spawned). |
| `control_sent` | `set_mode: Stopped` request sent to the strategy's `control_subject`. |
| `control_accepted` | Strategy accepted the `set_mode: Stopped` request. |
| `control_rejected` | Strategy rejected the control request (will retry with backoff). |
| `control_timeout` | Control request timed out waiting for a reply (will retry with backoff). |
| `control_error` | Transport or NATS error sending the control request (will retry with backoff). |
| `stop_confirmed` | A subsequent status confirmed `mode == "Stopped"` (if resting orders remain, `orders_still_resting` is also logged). |
| `orders_still_resting` | Orders were still `active_orders` five seconds after a confirmed stop. |
| `stop_unconfirmed` | Strategy did not confirm `Stopped` mode after enforcement. |
| `latch_enforced` | Latched strategy reported a non-`Stopped` mode and stop enforcement was triggered again. |
| `strategy_unmonitored` | A status arrived for a strategy the config does not monitor (`monitor_unlisted: false` and no entry). |
| `clear_latch_rejected` | A `clear_latch` request was refused (unknown strategy, bad request, or observe-only monitor). |
| `status_invalid` | A status-subject message could not be parsed. |
| `status_stale` | No status received from the strategy for `stale_warn_seconds` while connected to NATS. |
| `status_offline` | No status received from the strategy for `stale_offline_seconds` while connected to NATS (triggers offline venue cancel when `venue_cancel` is configured). |
| `venue_cancel_started` | Offline venue-cancel pre-check started for a strategy (`detail` records `runtime_config` and `strategy_config` paths). |
| `venue_cancel_succeeded` | Offline venue-cancel pre-check exited `0` (no further attempts run during this offline episode). |
| `venue_cancel_failed` | Offline venue-cancel pre-check failed to spawn, exited non-zero, timed out after `60 s`, or could not be queued (`detail` includes exit status/timeout and capped last stderr/stdout lines; retried with `5 s`–`60 s` backoff while offline). |
| `status_sequence_gap` | Skipped `sequence` observed within the same `session_id`; newer status still applied. |
| `status_sequence_regressed` | An older `sequence` arrived within the same `session_id`; ignored (once per episode). |
| `pnl_mark_invalid` | Strategy reported `pnl_mark_valid: false` or `pnl: null` (emitted once per invalid episode). |
| `nats_disconnected` | The NATS connection dropped; the monitor reconnects and keeps its ledgers. |
| `state_save_failed` | Writing `state.json` failed; the save is retried on the next save. |

## Clearing A Latch

After investigating the loss and confirming it is safe to trade again, clear
the latch with the one-shot `--clear-latch` command:

```sh
target/release/risk_monitor \
  --clear-latch Strategy:example \
  --nats-url nats://operator:secret@127.0.0.1:4222
```

(Pass `--control-subject <SUBJECT>` if the monitor runs on a non-default
control subject.)

What happens:

1. The CLI sends `{"command":"clear_latch","strategy_id":"Strategy:example"}`
   to `risk_monitor.control`, prints the monitor's JSON reply, and exits `0` if
   accepted or `1` otherwise.
2. The running Risk Monitor clears the latch in `state.json`, resets its
   high-water mark for that strategy to the strategy's current `cum_pnl` (so
   the strategy does not re-latch on the next status), and logs `latch_cleared`.
3. The strategy itself stays in `Stopped` mode until an operator explicitly
   changes its mode in LiveViewer. If the strategy's own in-process PnL monitor
   also stopped it, reset its in-process high-water mark in LiveViewer (or
   restart the strategy) before switching back to `Normal`.

## Limitations

- **Strategy-reported PnL only:** the Risk Monitor evaluates `pnl` published by
  `monte_bot` on `strategy.<id>.status`. Independent PnL recomputation from
  fills and live market data — alongside external order-size, resting-notional,
  and order-rate limits — is planned as a later phase.
- **No automatic inventory flattening:** `Stopped` mode and offline venue
  cancel only cancel resting orders and block new quotes, leaving any open
  inventory exposed until an operator reduces or hedges it.
- **Offline venue cancel caveats:** offline cancellation runs `monte_bot`'s
  live startup pre-check (`--live --max-messages 0`), so the monitor host needs
  `monte_bot` plus each configured strategy's `runtime.json`, `strategy.json`,
  and `secrets.env`. Its live-strategy safety fence relies on same-host wallet
  and API-key locks (`MONTE_WALLET_LOCK_DIR`), it fails when venue startup
  refuses (such as orders resting on another market of the same account), and
  it does not flatten open positions.
- **Inter-session price moves:** price changes on open inventory while a
  strategy process is down between sessions are not captured in `carried_pnl`.
- **Manual deployment for now:** managed systemd unit generation and automated
  `nats-auth` user provisioning in `scripts/deployment/services.py` are not
  wired yet.
