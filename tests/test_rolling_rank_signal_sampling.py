"""Check every clocked trade against a freshly sorted reference window."""
import csv
from pathlib import Path
from statistics import quantiles
from tempfile import TemporaryDirectory
import unittest

from monte.signal_sampling import SignalSampling, SignalSamplingSpec, TradeSampler
from monte.signals import RollingRank, deserialize_signal_closure
from tests.signal_sampling_fixture import assert_matches_fixture
from tests.venue_sampling import FIXTURES_DIR, MARKET_DATA_ROOT, book_level_fields, trade_fields

INSTRUMENT = "BINANCE.MONUSDTP"
SIZE, PRICE = trade_fields(INSTRUMENT)
WINDOW = 20
OUTPUTS = {
    name: RollingRank(SIZE, PRICE, WINDOW, name)
    for name in ("rank", "q25", "median", "q75", "iqr", "scaled")
}


class RollingRankTests(unittest.TestCase):
    def test_config(self):
        rank = RollingRank(SIZE, PRICE, WINDOW)
        self.assertEqual(rank.id, OUTPUTS["rank"].id)
        self.assertEqual(len({signal.id for signal in OUTPUTS.values()}), 6)
        self.assertNotEqual(rank.id, RollingRank(SIZE, PRICE, WINDOW + 1).id)
        graph = deserialize_signal_closure([s.to_json() for s in rank.closure()])
        self.assertEqual(graph[rank.id], rank)
        self.assertEqual(graph[rank.id].required_instruments, {INSTRUMENT})
        for window in (1, -1, 2.5, True):
            with self.assertRaisesRegex(ValueError, "window"):
                RollingRank(SIZE, PRICE, window)
        with self.assertRaisesRegex(ValueError, "output"):
            RollingRank(SIZE, PRICE, WINDOW, "mean")

    def test_sampling(self):
        fields = [*book_level_fields(INSTRUMENT), SIZE, PRICE, *OUTPUTS.values()]
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "samples.csv"
            spec = SignalSamplingSpec(
                signals=fields,
                output_signals=fields,
                samplers=[TradeSampler(INSTRUMENT, intra_packet=True)],
                start_ts="2026-06-23T09:00:00 GMT",
                end_ts="2026-06-23T09:05:00 GMT",
                output_path=str(path),
                output_format="csv",
            )
            SignalSampling.run(spec, env={"MARKET_DATA_ROOT": MARKET_DATA_ROOT})
            samples = path.read_text()
        rows = list(csv.DictReader(samples.splitlines()))
        self.assertGreaterEqual(len(rows), 200)
        history = []
        for row in rows:
            x = float(row["trade_signed_quantity"])
            history.append(x)
            values = {name: row[s.id] for name, s in OUTPUTS.items()}
            if len(history) < WINDOW:
                self.assertFalse(any(values.values()))
                continue
            window = history[-WINDOW:]
            low, middle, high = quantiles(window, method="inclusive")
            width = high - low
            rank = sum((v < x) + 0.5 * (v == x) for v in window[:-1]) / (WINDOW - 1)
            expected = dict(rank=rank, q25=low, median=middle, q75=high, iqr=width,
                            scaled=(x - middle) / width if width else None)
            for name, value in expected.items():
                if value is None:
                    self.assertEqual(values[name], "")
                else:
                    self.assertAlmostEqual(float(values[name]), value, delta=1e-6)
        assert_matches_fixture(self, samples, FIXTURES_DIR / "binance_perp_monusdt_rolling_rank.csv")
