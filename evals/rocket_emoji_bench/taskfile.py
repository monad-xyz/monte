"""Reading a rocket-emoji-bench task file.

A task names its venues and its markets:

- `venues[VENUE]`: `fees_bps` (`maker`, `taker`) and `simulator`, the delays
  and clock `strategy_simulation` is given for every instrument of the venue.
- `markets[INSTRUMENT]`: `data` (the recording's directory under the data
  root), `max_position`, `tick_size`, `size_step`, `min_order_notional`.
- `reference_instruments[INSTRUMENT]`: the directory of a recording the agent
  may read but not trade.

And its clock: `history_start_ns`, `live_start_ns`, `live_hours` (how long the
live session lasts, from which `load` sets `live_end_ns`), `research_seconds`,
`max_warmup_seconds`, and `history_gaps_ns` (recorder outages the instructions
name).
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

NS = 1_000_000_000
QUOTES = ("USDCP", "USDTP")


def venue_of(instrument: str) -> str:
    """`HYPERLIQUID` from `HYPERLIQUID.BTCUSDCP`."""
    return instrument.split(".", 1)[0]


def unit(instrument: str) -> str:
    """`BTC` from `HYPERLIQUID.BTCUSDCP`: what the instrument's sizes are counted in."""
    symbol = instrument.split(".", 1)[1]
    return next((symbol[: -len(quote)] for quote in QUOTES if symbol.endswith(quote)), symbol)


def slow_taking(simulator: dict[str, Any]) -> bool:
    """Whether a cancel can overtake an order that can take liquidity, so that
    the venue only accepts a post-only Quoter (`Account.check` says why)."""
    return simulator["non_alo_submit_latency_ms"] > simulator["cancel_latency_ms"]


def load(path: Path, live_hours: float | None = None) -> dict[str, Any]:
    """The task in a file; with `live_hours`, the same task with a live session
    of that length, named for it."""
    task = json.loads(path.read_text(encoding="utf-8"))
    if live_hours is not None:
        if not live_hours > 0:
            raise ValueError("live_hours must be positive")
        task["name"] = f"{task['name']}-{live_hours:g}h"
        task["live_hours"] = live_hours
    task["live_end_ns"] = task["live_start_ns"] + round(task["live_hours"] * 3600 * NS)
    return task
