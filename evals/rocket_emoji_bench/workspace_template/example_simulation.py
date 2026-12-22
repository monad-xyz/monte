"""Simulate a Strategy over history with the venue's own simulator settings.

    python example_simulation.py [INSTRUMENT ...]

`venue_simulation` builds a `StrategySimulation` set up exactly as the venue
runs yours, so a simulation here and the live session differ only in the data.
It simulates every instrument the Strategy's Actors trade.
"""

from bench_env import LIVE_START_NS, MONTE_REPO, venue_simulation
from example_strategy import TRADED, strategy

# The last hour of history.
start_ns = LIVE_START_NS - 3600 * 1_000_000_000

result = venue_simulation(strategy, start_ns, LIVE_START_NS, "simulations/example").run(MONTE_REPO)
print(f"pnl={result.summary['pnl']:.2f}")
for instrument in TRADED:
    stats = result.summary["instr_stats"][instrument]
    print(f"  {instrument}: fills={stats['num_fills']} volume={stats['volume']:.5g} "
          f"end_position={stats['ending_position']:.5g}")
print("fills:", result.fills_csv)
