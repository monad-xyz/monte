"""Sample Signals from recorded market data into a CSV.

    python example_sampling.py [INSTRUMENT]          # over history, on your own machine
    python example_sampling.py [INSTRUMENT] --live   # the live session so far, from the venue

Offline you read `$MARKET_DATA_ROOT`, where a recorded segment appears once it
has ended (they are 15 minutes long). `rb sample` asks the venue instead,
which has data up to this second.
"""

from datetime import datetime, timezone
import subprocess
import sys
from pathlib import Path

from monte.signal_sampling import ClockSampler, SignalSampling, SignalSamplingSpec, TimeLookahead
from monte.signals import Midpoint

from bench_env import DATA_INSTRUMENTS, INSTRUMENTS, LIVE_START_NS

arguments = [argument for argument in sys.argv[1:] if not argument.startswith("-")]
instrument = arguments[0] if arguments else INSTRUMENTS[0]
live = "--live" in sys.argv

traded = Midpoint(instrument)
# The same asset on the other venues: `BTC` from `HYPERLIQUID.BTCUSDCP`.
asset = instrument.split(".", 1)[1][:-5]
references = [
    Midpoint(name) for name in DATA_INSTRUMENTS if name != instrument and name.split(".", 1)[1].startswith(asset)
]


def iso(seconds: int) -> str:
    return datetime.fromtimestamp(seconds, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


live_start = LIVE_START_NS // 1_000_000_000
spec = SignalSamplingSpec(
    signals=[traded, *references],
    output_signals=[traded, *references],
    samplers=[ClockSampler(1000)],
    # The traded instrument's midpoint 5 seconds after each row: a fitting target.
    lookaheads=[TimeLookahead(traded, seconds=5)],
    # Offline: the last hour of history. Live: from the start of the live session.
    start_ts=iso(live_start) if live else iso(live_start - 3600),
    end_ts=None if live else iso(live_start),
    output_path=None if live else Path("samples/example.csv").resolve(),
)

Path("samples").mkdir(exist_ok=True)
if live:
    Path("samples/live_spec.json").write_text(spec.to_json(), encoding="utf-8")
    subprocess.run(["rb", "sample", "samples/live_spec.json", "-o", "samples/live.csv"], check=True)
else:
    SignalSampling.run(spec)
    print("wrote samples/example.csv")
