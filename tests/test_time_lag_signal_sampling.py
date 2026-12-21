"""Sample `TimeLag` on real KURU2 MON/USDC data over a 2-minute window.

Verifies that `TimeLag(Midpoint, 2.0)` stays invalid until 2 seconds have
elapsed, tracks the exact event-time step function of `Midpoint` across both
market-data packets and half-second `ClockSampler` ticks, and feeds derived
return `Expression`s cleanly.
"""
import csv
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from monte.signal_sampling import (
    BookSampler,
    ClockSampler,
    SignalSampling,
    SignalSamplingSpec,
    TradeSampler,
)
from monte.signals import BookField, Expression, Midpoint, TimeLag, TradeAttrImpulse
from tests.signal_sampling_fixture import assert_matches_fixture

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests/fixtures"
STEM = "kuru2_monusdc_time_lag_2026-10-19_144700_144900"
INSTRUMENT = "KURU2.MONUSDC"


def sampling_spec(output_path):
    mid = Midpoint(INSTRUMENT)
    lag_2s = TimeLag(mid, lag_seconds=2.0)
    ret_2s_bps = Expression("10000.0 * (s0 - s1) / s1", [mid, lag_2s])
    fields = [
        BookField(INSTRUMENT, "bid", "price", 0),
        BookField(INSTRUMENT, "bid", "quantity", 0),
        BookField(INSTRUMENT, "ask", "quantity", 0),
        BookField(INSTRUMENT, "ask", "price", 0),
        TradeAttrImpulse(INSTRUMENT, "signed_quantity"),
        TradeAttrImpulse(INSTRUMENT, "price"),
        mid,
        lag_2s,
        ret_2s_bps,
    ]
    return SignalSamplingSpec(
        signals=fields,
        output_signals=fields,
        samplers=[
            ClockSampler(interval_ms=500),
            BookSampler(instrument=INSTRUMENT, bbo_price_only=True),
            TradeSampler(instrument=INSTRUMENT),
        ],
        start_ts="2026-10-19T14:47:00 GMT",
        end_ts="2026-10-19T14:49:00 GMT",
        output_path=str(output_path),
        output_format="csv",
    )


class TimeLagSignalSamplingTests(unittest.TestCase):
    def test_time_lag_sampling(self):
        with TemporaryDirectory() as tmp:
            output = Path(tmp) / "samples.csv"
            SignalSampling.run(
                sampling_spec(output),
                binary_path=os.environ.get("MONTE_SIGNAL_SAMPLING_BINARY"),
                env={"MARKET_DATA_ROOT": FIXTURES / "market_data"},
            )
            expected = FIXTURES / f"{STEM}.csv"
            assert_matches_fixture(self, output.read_text(), expected)

    def test_time_lag_properties(self):
        with (FIXTURES / f"{STEM}.csv").open() as handle:
            rows = list(csv.DictReader(handle))
        self.assertGreaterEqual(len(rows), 200)

        def col(prefix):
            return next(name for name in rows[0] if name.startswith(prefix))

        mid_c, lag_c, ret_c = col("Midpoint"), col("TimeLag"), col("Expression")
        valid_lags = [r for r in rows if r[lag_c] != ""]
        self.assertGreater(len(valid_lags), 150)
        # Verify exact 2s lag against earlier rows in the fixture.
        mid_by_ts = {int(r["timestamp"]): float(r[mid_c]) for r in rows}
        for r in valid_lags:
            ts = int(r["timestamp"])
            m = float(r[mid_c])
            l = float(r[lag_c])
            ret = float(r[ret_c])
            self.assertAlmostEqual(ret, 10000.0 * (m - l) / l, places=6)
            if (ts - 2_000_000_000) in mid_by_ts:
                self.assertEqual(l, mid_by_ts[ts - 2_000_000_000])


if __name__ == "__main__":
    unittest.main()
