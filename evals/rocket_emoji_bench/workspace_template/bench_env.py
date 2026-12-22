"""The venue's settings, for simulations that match the live session."""

from __future__ import annotations

from collections.abc import Collection
import json
import os
from pathlib import Path

from monte.strategy import SimulationOutput, SimulatorConfig, Strategy, StrategySimulation

TASK = json.loads(Path(__file__).with_name("task.json").read_text(encoding="utf-8"))
# Each instrument you can trade: position limit, tick size, size step, minimum order.
MARKETS: dict[str, dict] = TASK["markets"]
# Each venue: its fees and the delays the simulator gives its orders.
VENUES: dict[str, dict] = TASK["venues"]
INSTRUMENTS = list(MARKETS)
# Everything there is market data for: the instruments, and any you can read but not trade.
DATA_INSTRUMENTS = INSTRUMENTS + list(TASK["reference_instruments"])
LIVE_START_NS: int = TASK["live_start_ns"]
MONTE_REPO = Path(os.environ["MONTE_REPO"])
MARKET_DATA_ROOT = Path(os.environ["MARKET_DATA_ROOT"])


def venue(instrument: str) -> dict:
    """The settings of the venue an instrument trades on."""
    return VENUES[instrument.split(".", 1)[0]]


def post_only_required(instrument: str) -> bool:
    """Whether the venue only accepts a Quoter with `post_only=True` on this instrument:
    it does where orders that can take liquidity are slower than cancels."""
    simulator = venue(instrument)["simulator"]
    return simulator["non_alo_submit_latency_ms"] > simulator["cancel_latency_ms"]


def venue_simulation(
    strategy: Strategy,
    start_ns: int,
    end_ns: int,
    output_dir: str | Path,
    *,
    warmup_seconds: int = 300,
    starting_positions: dict[str, float] | None = None,
    csvs: Collection[str] = ("fills", "states"),
) -> StrategySimulation:
    """A simulation of every instrument the Strategy's Actors trade, set up as the venue's.
    `.run(MONTE_REPO)` runs it."""
    traded = sorted({actor["instrument"] for actor in json.loads(strategy.to_json())["actors"]})
    return StrategySimulation(
        strategy=strategy,
        market_data_root=MARKET_DATA_ROOT,
        start_ns=start_ns,
        end_ns=end_ns,
        init_ns=start_ns - warmup_seconds * 1_000_000_000,
        output=SimulationOutput(Path(output_dir).resolve(), csvs),
        simulator=[SimulatorConfig(name, **venue(name)["simulator"]) for name in traded],
        tick_sizes={name: MARKETS[name]["tick_size"] for name in traded},
        size_steps={name: MARKETS[name]["size_step"] for name in traded},
        min_order_notionals={name: MARKETS[name]["min_order_notional"] for name in traded},
        fees_bps={name: venue(name)["fees_bps"] for name in traded},
        starting_positions=starting_positions or {},
    )
