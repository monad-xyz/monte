"""A minimal Strategy config: a Quoter around each instrument's own midpoint.

It runs, and it loses money. It is here to show the shape of a config, not
as a starting point worth keeping.

    python example_strategy.py [INSTRUMENT ...]     # writes strategy.json
    rb deploy strategy.json

Without an argument it trades the first instrument in `task.json`.
"""

from pathlib import Path
import sys

from monte.signals import Microprice, Midpoint
from monte.strategy import Quoter, Strategy

from bench_env import INSTRUMENTS, MARKETS, post_only_required

TRADED = [argument for argument in sys.argv[1:] if not argument.startswith("-")] or INSTRUMENTS[:1]
unknown = [name for name in TRADED if name not in MARKETS]
if unknown:
    sys.exit(f"not traded here: {', '.join(unknown)}; choose from {', '.join(INSTRUMENTS)}")


def quoter(instrument: str) -> Quoter:
    market = MARKETS[instrument]
    # One hundredth of the position limit per order, on the instrument's size step.
    quantity = round(round(market["max_position"] / 100 / market["size_step"]) * market["size_step"], 10)
    return Quoter(
        valuation=Midpoint(instrument),
        instrument=instrument,
        quantity=quantity,        # per order, in the instrument's own units
        iterations_widen=5,       # position, in orders, where skew is at full strength
        iterations_max=10,        # position, in orders, where the growing side stops
        baseline_edge_bps=2,
        prop_skew_entry=0.5,
        prop_skew_exit=0.25,
        prop_maintain=0.3,
        post_only=post_only_required(instrument),  # see the venues table in INSTRUCTIONS.md
    )


strategy = Strategy(
    actors=[quoter(instrument) for instrument in TRADED],
    # One mark per instrument: a single Signal here would price every position with it.
    pnl_mark_signal={instrument: Microprice(instrument, exclude_own_orders=True) for instrument in TRADED},
    pnl_monitor_params={"drawdown_reduce": 150, "drawdown_shutdown": 300},
)

Path("strategy.json").write_text(strategy.to_json(), encoding="utf-8")
print(f"wrote strategy.json for {', '.join(TRADED)}")
