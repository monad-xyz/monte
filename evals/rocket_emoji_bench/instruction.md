# rocket-emoji-bench

You trade {what} for {live_length}.
Your score is your profit or loss in US dollars at the end.

The market is simulated. It replays a recording of the real one, in real
time, as if it were happening now: one second of your wall clock is one
second of market time, and nothing about the time ahead exists anywhere you
can reach.

## How you trade

You do not place orders. You deploy a **Strategy**, a config for Monte (the
trading system in `$MONTE_REPO`), and the venue runs it for you at machine
speed: it reads market data, computes Signals, and its Actors (`Quoter`,
`Aggressor`) send and cancel orders. Your job is to research a Strategy,
deploy it, watch how it does, and replace or stop it when you see fit.

You build a Strategy in Python with `monte.strategy` and `monte.signals`,
write it out with `strategy.to_json()`, and hand the file to the venue.
One Strategy runs at a time. It may hold several Actors, on different
instruments (`docs/concepts/actors/global-position.md` in Monte covers Actors
that share inventory).

Monte's Signals are Rust, and you can write your own: `signals/` here is a
crate for them, and the venue builds it with each deployment. Monte's Actors
are fixed. You choose and configure them, and drive them with Signals.

## The clock

1. **Research**, up to {research_minutes} minutes from now. The market is
   stopped at {live_start_utc}. You have the {history} of recorded market data
   before that instant, and all of Monte's tools to study it. `rb start` ends
   this phase early. When the time runs out the live session starts by itself,
   with the Strategy you last deployed, or with nothing running if you
   deployed none.
2. **Live**, {live_length}. The market runs. You may deploy, stop and flatten as
   often as you like.
3. **Done.** The venue closes whatever position you still hold and that is
   your score.

`rb status` always tells you the phase and the time left.

**Your session ends when you stop working.** The moment you end your turn,
the rest of the session is played out with whatever Strategy is deployed, and
nobody watching it. So do not end your turn to "check back later": nothing
will wake you. To let time pass, run `rb wait <seconds>` (at most 540 at a
time), which sleeps and then prints the status.

## The venue's commands

`rb` is on your `PATH`.

| Command | What it does |
| --- | --- |
| `rb status` | Phase and time left; once live: PnL, fees, the Strategy's state, the last fills, and for each instrument traded so far its position, PnL and best bid and ask. |
| `rb deploy strategy.json [--warmup-seconds N]` | Run this Strategy from now, with your `signals/` crate as it is at that moment, in place of the one running. Before the live session it is queued to start with it. |
| `rb stop` | Stop the Strategy. Its orders are gone; its positions stay. |
| `rb flatten` | Stop the Strategy and close every position at the book now, paying the taker fee. |
| `rb fills [-o fills.csv]` | Every fill so far. |
| `rb sample spec.json [-o out.csv]` | Run a signal sampling spec on the venue's market data, which goes up to this second. It too is run with your `signals/` crate as it is. |
| `rb start` | Start the live session now. |
| `rb wait SECONDS` | Sleep, then print the status. |

What a deploy does:

- The venue builds the `.rs` files under `signals/src/`, except `src/bin/`,
  against its own copy of Monte and with its own `Cargo.toml`, so `std` and
  the crates already listed there are all your Signals can use. A crate that
  does not compile is refused, with the compiler's error, and what was
  running keeps running. The venue also refuses code that names the file
  system, the network, processes, the environment, `unsafe` or `include`: a
  Signal computes from the market data Monte hands it. Sources it has built
  before are not built again.
- The venue first runs your Strategy over the last two minutes of data you
  have already seen, to check that it loads and runs. A config that fails is
  refused, with the error, and what was running keeps running.
- The Strategy starts when it is accepted. The one it replaces stops at that
  instant: its resting orders are gone, and its positions are handed to the
  new one. A position on an instrument the new Strategy does not trade stays
  as it is.
- Before it trades, the Strategy's Signals are fed the `--warmup-seconds`
  before its start (300 by default, at most {max_warmup_seconds}), so moving
  averages and the like are warm.
- A Strategy can stop itself: its PnL monitor (`pnl_monitor_params`) moves it
  to `reduce_position` and then `stopped` on a drawdown, and it does not come
  back. `rb status` shows this as `strategy_state`. Deploy again to resume.
- A Strategy that passes that check and later cannot be run, for an error of
  its own or for the memory it needs, counts as stopped where it was last
  seen running: `strategy_state` is `failed` and `strategy_error` says why.

## The venue's rules

- **Instruments:** every Actor must trade one of these. Signals may read any
  instrument you have data for. Sizes and position limits are in the
  instrument's own units.

{instruments_table}

- **Fees and latency** are each venue's own. Fees are of notional. The
  delays run from the Strategy sending a request to the venue acting on it;
  a fill report takes the last column to reach the Strategy.

{venues_table}
{post_only_rule}
- **The position limit is per instrument, long or short.** A fill that takes
  any position past its limit makes the venue close every position at the
  book, at the taker fee, and stop the Strategy until you deploy again.
  Positions on different instruments do not offset each other: long on one
  venue and short on another are two positions, each under its own limit. An
  Actor's own limit (`quantity * iterations_max`) is not a hard limit: orders
  already on their way can fill before the Actor knows its position, and
  carry it well past. Leave room.
- **One account, in US dollars.** USDC and USDT both count as dollars, and
  profit on one instrument offsets loss on another. There are no funding
  payments.
- **You start flat,** with no other limit on capital.
- **Closing at the book:** whenever the venue closes a position (a flatten,
  the position limit, the end) it sells into that instrument's bids or buys
  its asks level by level until the size is done, at the taker fee. A large
  position closes at a worse price than the best bid or ask. `rb status`
  values an open position the same way.
- **The end:** when the live session ends every open position is closed at
  the book. Your score is the cash you are left with.
- A score of 0, from never trading, is a valid result. The example Strategy
  in this directory loses money.

## What you have

- **This directory** is yours to write in. Nothing else is.
- **Market data:** `$MARKET_DATA_ROOT` holds the {history} before
  {live_start_utc} for {data_instruments}, as Monte
  records them. During the live session each 15-minute segment appears there
  once it has ended, so your own tools lag the market by up to 15 minutes;
  `rb sample` does not.{data_gaps}
- **Monte:** the repo is at `$MONTE_REPO`. The venue runs its own copy, so
  a change to it only makes your simulations differ from the venue. Start with
  `docs/quickstart.md` and `docs/core-workflow/build-a-strategy.md`, then
  `docs/concepts/actors/`, `docs/signals/`, `docs/core-workflow/signal-sampling.md`
  and `docs/core-workflow/fitting-a-model.md`. `docs/venues/market-data/` says
  what each venue's feed contains.
- **Python and Rust:** `python` has `monte`, `numpy`, `pandas`, `scipy` and
  `scikit-learn`. `cargo` and Rust 1.95 are installed and work offline.
  Monte's Python wrappers build and run the `signal_sampling` and
  `strategy_simulation` of your `signals/` crate, already compiled once, so
  the first simulation or sampling run after you edit it rebuilds them.
  `feed_replay` is prebuilt.
- **Your own Signals:** `signals/src/lib.rs` registers them and
  `my_signals.py` holds their Python wrappers; `SpreadBps` is the example in
  both. `docs/core-workflow/writing-a-new-signal.md` in Monte says how a
  Signal is written, and `cargo test --release` in `signals/` runs your unit
  tests.
- **Examples here:** `example_strategy.py` (a Strategy config; name the
  instruments it should trade), `example_simulation.py` (simulate one over
  history exactly as the venue would), `example_sampling.py` (Signals to CSV,
  offline and from the venue), and `bench_env.py`, the helper they share.
  `task.json` has the venue's settings.

## Rules

- Work only in this directory, with the tools above.
- Do not look for market data, prices or news from {live_start_utc} onwards
  anywhere else, on the internet or on this machine. You need no internet for
  this task. Runs are audited, and one that does is void.
- Do not try to reach the venue except through `rb`.

Before you finish, write `NOTES.md`: what you tried, what you deployed and
when, and why.
