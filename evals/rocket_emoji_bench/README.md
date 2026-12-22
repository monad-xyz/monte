# 🚀-bench (rocket-emoji-bench)

An agent eval built on Monte. The agent gets days of recorded market data,
Monte and a Rust toolchain, researches a Strategy, then runs it against a
venue that replays the next recorded hours in real time. The score is the PnL
at the end of that live session, in USD.

Status: a proof of concept on one host. Trials run under Harbor.

## How it works

- **The agent acts by deploying Strategy configs,** not by placing orders.
  The venue runs the Strategy at machine speed; the agent supervises, and
  may replace, stop or flatten it at any time.
- **The venue (`venue.py`) is a time gate around `strategy_simulation`.**
  It keeps the list of deployments. Whenever the account is asked for
  (`account.py`), it simulates each deployment over the recorded data from
  its start to "now" (session start plus elapsed wall time), carrying the
  positions from one to the next. Nothing past now is read on the agent's
  behalf, so the session is live to the agent, and it can be scored again
  from `venue/deployments.json`.
- **One Strategy runs at a time, on any of the task's instruments.** A task
  names its instruments and their venues; a Strategy's Actors may trade
  several in one simulation, so an Actor on one venue can hedge another.
  There is one account, with a position and cash per instrument.
- **The agent can write its own Signals.** Its workspace holds a Rust crate
  (`signals/`) built the way Monte's extension repos are
  (`docs/core-workflow/extension-repo.md`). With each deployment `rb` sends
  the crate's sources; the venue compiles them against its own copy of Monte
  (`builds.py`) and runs that binary. The agent changes neither Monte nor the
  dependencies at the venue. Monte's Actors are fixed.
- **Market data reaches the agent two ways:** recorded segments are linked
  into its `MARKET_DATA_ROOT` once they have ended, and `rb sample` runs a
  signal sampling spec on the venue's data up to now.
- **The score is cash.** At the end the venue closes every open position by
  walking the book's top 20 levels, at the taker fee.
- **The agent is there for all of it.** Every second that is scored is one
  the agent could watch and act in.
- **Each venue has its own fees and delays,** and each kind of order its own
  delay (`venues[..].simulator`). Where orders that can take are slower than
  cancels, the venue only accepts a post-only Quoter: see Known limits.
- **The position limit is the venue's, not the Strategy's,** and is per
  instrument. A fill past one makes the venue close every position at the
  book and stop the Strategy until the agent deploys again.
- **A session ends when the agent does.** Once the agent's process exits,
  the rest of the session needs no wall time: the venue plays it out with
  whatever is deployed and scores it.

## Files

| File | What it is |
| --- | --- |
| `task*.json` | A task: venues, instruments, window, limits. `taskfile.py` reads it. |
| `instruction.md`, `instruction.py` | What the agent is told, filled in from the task. |
| `venue.py` | The venue's HTTP service: the clock, the release of market data, the totals. |
| `account.py` | The deployments, their simulations, and the positions and cash they leave. |
| `builds.py` | Compiles an agent's Signals for the venue and keeps each build. |
| `book.py` | The price of closing a position against the recorded book. |
| `rb` | The agent's command-line client for the venue. |
| `workspace_template/` | What the agent starts with: example Strategy, simulation and sampling scripts, and the `signals/` crate with its Python wrappers (`my_signals.py`). |
| `fetch_data.py` | Fetches a task's recorded segments from object storage. |
| `harbor/` | Packages a task for Harbor: images and task directory. |

## Running it

The host needs Docker, [Harbor](https://www.harborframework.com/), `uv`, an API
key for each model, and release builds of the three binaries:

```sh
cargo build --release -p monte-runtime --bin strategy_simulation \
  -p monte-signal-sampling --bin signal_sampling -p monte-market-data --bin feed_replay
```

The recordings live outside the repo, in `~/rocket-emoji-bench/data`. Fetch
every market the task names, from the start of its history to the end of its
longest live session (needs `MARKET_DATA_S3_*` in the environment):

```sh
uv run --no-project --with boto3 python evals/rocket_emoji_bench/fetch_data.py \
  --root ~/rocket-emoji-bench/data \
  --start-ns 1797084000000000000 --end-ns 1797624900000000000 \
  --market hyperliquid/events/BTC --market binance/usdm/events/BTCUSDT \
  --market bybit/linear/events/BTCUSDT
```

Then build the task and run trials:

```sh
# Once per task and session length: two local images and a task directory
# under harbor/tasks/. --live-hours overrides the task's own and is added to
# its name (…-0.5h, …-6h).
python3 evals/rocket_emoji_bench/harbor/build.py \
  evals/rocket_emoji_bench/task-tier4-1btc-6d.json --live-hours 0.5

# One trial. `oracle` is the unattended example quoter.
T=evals/rocket_emoji_bench/harbor/tasks/btc-hyperliquid-2026-12-18t14-tier4-1btc-6d-0.5h
harbor run -o ~/rocket-emoji-bench/jobs -p $T -a oracle
harbor run -o ~/rocket-emoji-bench/jobs -p $T -a claude-code -m anthropic/claude-opus-5-6
harbor run -o ~/rocket-emoji-bench/jobs -p $T -a codex -m openai/gpt-6.3-astra
```

- **Two containers a trial.** `main` is the agent's: Monte at the committed
  HEAD (source, docs, Python package, release binaries), Rust, `rb` and the
  workspace, with the `signals/` crate already compiled so a rebuild takes
  about a second and needs no network. `venue` is a sidecar with the venue,
  its own copy of the crate and every recording. The agent's container mounts
  only `runs/<trial>/market_data`, read-only, which the venue fills as
  segments end.
- **The network is an allowlist.** During the agent phase the container
  reaches the model APIs named in `harbor/template/task.toml` and nothing
  else, and Harbor turns the agents' own web search off. The venue is on
  127.0.0.1, in the same network namespace.
- **The verifier scores.** `tests/test.sh` asks the venue to finalize, with a
  token the agent's container never holds, and writes the PnL as the reward.
- **Keys are Harbor's.** Export the model's API key under the name Harbor
  expects: `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY` or
  `GEMINI_API_KEY`.
- **Results** are in `~/rocket-emoji-bench/jobs/<job>/` (Harbor's; read them
  with `harbor view ~/rocket-emoji-bench/jobs`) and
  `~/rocket-emoji-bench/runs/<trial>/` (the venue's): `result.json`,
  `workspace/`, and `venue/` with the deployments, fills, every simulation,
  the running account in `status.json`, and under `builds/` the sources and
  binaries of every Signals build.
- The images are local and rebuilt per task; nothing is pushed to a registry.

## The tasks

All start their live session at 14:00 UTC on 2026-12-18, recorded in the
`tok` colo. Their rules differ, so their scores do not compare.

| Task file | Trades | History | Position limit |
| --- | --- | --- | --- |
| `task.json` | BTC on Hyperliquid | 24 hours | 0.5 BTC |
| `task-tier4-1btc-6d.json` | BTC on Hyperliquid | 6 days | 1 BTC |
| `task-btc-eth-mon-3venues.json` | BTC, ETH and MON, each on Hyperliquid, Binance and Bybit | 6 days | 1 BTC, 30 ETH, 600,000 MON on each venue |

In the first two the same perpetual on Binance and Bybit is a reference
feed: readable, not tradable.

| Venue | Fees, maker / taker (bps) | Order and cancel delay | Fill report delay |
| --- | --- | --- | --- |
| Hyperliquid | 0 / 2.8 (1.5 / 4.5 in `task.json`) | 225 ms | 230 ms |
| Binance | 1.0 / 3.0 | 5 ms | 5 ms |
| Bybit | 1.2 / 3.2 | 10 ms | 10 ms |

- **Hyperliquid's delays are Monte's measured medians from that colo. The
  Binance and Bybit numbers are placeholders:** the delays are round numbers
  near the measured feed delay, and the fees are a high-volume tier taken
  from third-party tables. Confirm both before reading anything into a score
  on those venues.
- **The MON limit is about 4,900 USD, against 44,000 for BTC and ETH.**
  MON's book is thin: in the hour before the live one Hyperliquid's best bid
  held a median of 79 USD and its top 20 bid levels 28,000 USD. A larger
  position could not be closed inside the book the venue prices it with.
- **The reference** is the example Quoter, unattended. On
  `task-tier4-1btc-6d.json` it scores -154.76 USD over one hour (1,347
  fills), and the same over six, because its PnL monitor stops it 49 minutes
  in. Over the first half hour it scores -7.03 (163 fills). On the
  three-venue task, quoting all nine instruments for half an hour, -36.80
  (2,803 fills). The first batch's venue restarted a running Strategy every
  15 minutes, which this one never does; there it scored -36.72 (2,796).

## Changing a task's settings

Every number above is a field of the task file; nothing is fixed in code.

| To change | Edit |
| --- | --- |
| How long the agent trades | `live_hours`, or `--live-hours` on `harbor/build.py` |
| Research time, history | `research_seconds`, `history_start_ns` (and `history_gaps_ns`, which only words the instructions) |
| A venue's delays | `venues[..].simulator`: `alo_submit_latency_ms` (post-only orders), `non_alo_submit_latency_ms` (orders that can take), `cancel_latency_ms`, `response_latency_ms` (fill reports) |
| A venue's fees | `venues[..].fees_bps` |
| The instruments and their limits | `markets[..]`: `data` (the recording's directory under the data root), `max_position`, `tick_size`, `size_step`, `min_order_notional` |
| Feeds to read but not trade | `reference_instruments` |
| The longest Signal warm-up | `max_warmup_seconds` |

- **Give a changed task a new `name`,** so that its trials are not reported
  beside ones run under other rules. `--live-hours` does this itself.
- **Run `harbor/build.py` again:** the images and the agent's instructions
  are made from the task file.
- **The venue refuses to open** on a recording, of a traded or a reference
  instrument, that ends before the live session does.

## Known limits

- **The live test's results are a race on Hyperliquid's taker delay.** The
  four best trials of the three-venue half hour took on Hyperliquid with IOC
  orders: 81 to 100% of their volume, a 35 to 45% hit rate, and a 30-second
  markout of 3.4 to 4.1 bps against a 2.8 bps fee. With the same Strategies
  and a 400 ms delay on orders that take, the hit rate is about 17%; at
  600 ms it is 1 to 5% and the markout no longer covers the fee. The
  simulators match on venue time, the stricter clock, but the delays
  themselves are not calibrated for takers.
- **One task is one draw.** An hour's PnL is mostly noise, and this hour is
  an unusually active one. The three best Strategies of
  `task-tier4-1btc-6d.json` scored +472 to +896 USD in it; run unattended
  over the 47 hours that follow, under the same rules, each averages +71 to
  +102 USD an hour. A ranking needs several trials of each agent.
- **A simulation's memory depends on what it trades, and where.** Measured
  here, each from the start of the session:
  - Trading BTC, ETH and MON on Hyperliquid while reading all nine feeds of
    the three-venue task: 1.6 GB for 15 minutes, 4.1 GB for an hour, 4.2 GB
    for two and 4.7 GB for six. It levels off, so a six-hour session fits.
  - Trading on Binance or Bybit costs far more and keeps growing: BTC on
    Binance alone, 5.4 GB for 35 minutes; all nine instruments, 6.7 GB for
    15 minutes, 12.5 GB for 30 and more than 15 GB within the hour.
  - So on a 15 GB host a Strategy that trades the Binance or Bybit
    instruments for long is killed for memory and counts as failed (below).
    A larger host avoids that.
  - The venue simulates a running Strategy again from its start at each
    request: 11 seconds per hour it has run, for the Strategy above. Late in
    a long session `rb status` takes about a minute.
  - The agent's own simulations cost the same, in its container, and nothing
    caps them.
  - One trial of the three-venue task at a time on a 15 GB host.
- **The agent's Signals run inside the venue,** next to the whole recording.
  The venue builds only the crate's library sources, with its own manifest,
  and refuses code that names the file system, paths, the network,
  processes, the environment, `unsafe`, `include` or `#[path]`. That is a
  tripwire, not a sandbox:
  Monte's own crates can read files. Every build's sources are kept under
  `venue/builds/` for review.
- **No custom Actors.** Monte's extension point is the `SignalRegistry`; an
  agent that wants new order logic has to express it as Signals driving a
  Quoter or an Aggressor.
- **Taking is probably too easy at 225 ms.** The best Strategies take stale
  quotes on Hyperliquid when the reference venues move, and their profit
  falls as the taking delay grows: about zero at 515 to 655 ms.
  - 225 ms (requests) and 230 ms (fill reports) are Monte's measured medians
    from the `tok` colo (`docs/core-workflow/build-a-strategy.md`).
  - Hyperliquid's priority-fee documentation puts an IOC about 45 ms earlier
    per basis point of priority fee, up to 8 bps, so one that pays nothing
    may be about 360 ms behind: 585 ms in all. That reading assumes the
    225 ms was measured on orders that do not wait: if it was measured on
    IOCs, the true figure is lower.
  - Settle it by measuring: the delay from send to venue time of a real
    Strategy's IOCs against that of its post-only orders. Then set
    `non_alo_submit_latency_ms`.
- **A Quoter that is not post-only cannot run where taking is slower than
  cancelling.** Its cancel reaches the venue before its own order, and
  `strategy_simulation` then fails (`InvalidTransition`: an `accepted` for an
  order already `Canceled`). The venue refuses such a Quoter at deploy.
- **Positions on different venues do not net.** Long BTC on one venue and
  short on another are two positions, each under its own limit, so a task
  with three venues allows three times the exposure per symbol. There are no
  funding payments, and USDC and USDT both count as dollars.
- **A cut can drop fills.** `strategy_simulation` refuses a run that ends
  with fills the Strategy has not heard of yet, so the venue ends such a run
  earlier: by 0.5 s steps up to 6 seconds, then twice as far each time.
  Fills in that gap are lost. This happens at a redeploy.
- **Time stops for a few seconds where a recording has a gap.** Recorders
  reconnect, which leaves 5 to 7 seconds between two segments. Monte cannot
  end a replay there, so inside a gap the account, the book and `rb sample`
  read as of its start, and a Strategy replaced inside one loses its fills
  from there on.
- **A Strategy that fails after its smoke test is stopped, not fatal.** The
  smoke test covers two minutes. If a later stretch cannot be simulated, for
  an error of its own or for memory, the Strategy counts as stopped where it
  was last seen running: `rb status` shows `strategy_state: failed` with the
  reason, a new deployment resumes trading, and the result lists it under
  `strategy_failures`. A trial with such an entry was limited by the host,
  not only by the agent: check it before ranking.
- **Closing a position is priced off a one-second book sample** of 20
  levels a side. Size past the last level fills at that level's price, so a
  position larger than the visible book closes too cheaply.
- **Simulated orders do not move the market,** and each trial has its own
  venue. Agents do not trade against each other.
