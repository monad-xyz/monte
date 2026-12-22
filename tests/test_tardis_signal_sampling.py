"""Tardis historical backfill signal sampling tests across Binance, Bybit, OKX, and Hyperliquid."""
from __future__ import annotations

import csv
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from monte.signal_sampling import (
    ClockSampler,
    SignalSampling,
    SignalSamplingSpec,
    TradeSampler,
)
from monte.signals import BookField, Microprice, Midpoint, TradeAttrImpulse
from tests.signal_sampling_fixture import assert_matches_fixture

REPO = Path(__file__).resolve().parents[1]
MARKET_DATA_ROOT = REPO / "tests" / "fixtures" / "market_data_trds"
FIXTURES_DIR = REPO / "tests" / "fixtures"

# 2026-12-01 00:00:05Z -> 00:01:00Z (5s after UTC midnight so every venue's
# daily initial snapshot has arrived).
START_NS = 1796083205000000000
END_NS = 1796083260000000000


def _sample_instrument(
    instrument: str, start_ns: int, end_ns: int, output_path: Path
) -> str:
    signals = [
        BookField(instrument, "bid", "price", 0),
        BookField(instrument, "bid", "quantity", 0),
        BookField(instrument, "ask", "quantity", 0),
        BookField(instrument, "ask", "price", 0),
        Midpoint(instrument),
        Microprice(instrument, exclude_own_orders=True),
        TradeAttrImpulse(instrument, "signed_quantity"),
        TradeAttrImpulse(instrument, "price"),
    ]
    samplers = [ClockSampler(1000), TradeSampler(instrument)]
    spec = SignalSamplingSpec(
        signals=signals,
        output_signals=signals,
        samplers=samplers,
        start_ts=start_ns,
        end_ts=end_ns,
        output_path=str(output_path),
        output_format="csv",
    )
    SignalSampling.run(
        spec,
        env={"MARKET_DATA_ROOT": str(MARKET_DATA_ROOT)},
    )
    return output_path.read_text(encoding="utf-8")


class TardisSignalSamplingTests(unittest.TestCase):
    def _assert_invariants_and_fixture(
        self, instrument: str, fixture_name: str
    ) -> None:
        with TemporaryDirectory() as tmp:
            out1 = Path(tmp) / "run1.csv"
            out2 = Path(tmp) / "run2.csv"
            csv1 = _sample_instrument(instrument, START_NS, END_NS, out1)
            csv2 = _sample_instrument(instrument, START_NS, END_NS, out2)

        # Replay must be byte-for-byte deterministic.
        self.assertEqual(csv1, csv2)

        rows = list(csv.DictReader(csv1.splitlines()))
        self.assertGreaterEqual(len(rows), 50, f"{instrument} needs >= 50 sampled rows")
        mid_col = next(k for k in rows[0] if "mid" in k.lower())
        micro_col = next(k for k in rows[0] if "micro" in k.lower())

        prev_ts = 0
        trade_count = 0
        for row in rows:
            ts = int(row["timestamp"])
            self.assertGreaterEqual(ts, prev_ts)
            prev_ts = ts

            bp = float(row["best_bid_price_0"])
            bq = float(row["best_bid_quantity_0"])
            aq = float(row["best_ask_quantity_0"])
            ap = float(row["best_ask_price_0"])
            mid = float(row[mid_col])
            micro = float(row[micro_col])
            self.assertGreater(bp, 0.0)
            self.assertGreater(ap, bp, f"{instrument} crossed/locked at {ts}")
            self.assertGreater(bq, 0.0)
            self.assertGreater(aq, 0.0)
            self.assertGreater(mid, bp)
            self.assertLess(mid, ap)
            self.assertGreaterEqual(micro, bp)
            self.assertLessEqual(micro, ap)
            sq = row["trade_signed_quantity"]
            if sq and float(sq) != 0.0:
                trade_count += 1
                self.assertGreater(float(row["trade_price"]), 0.0)

        self.assertGreater(trade_count, 0, f"{instrument} expected at least one trade")
        assert_matches_fixture(self, csv1, FIXTURES_DIR / fixture_name)

    def test_tardis_binance_futures_monusdtp(self) -> None:
        self._assert_invariants_and_fixture(
            "BINANCE.MONUSDTP", "tardis_binance_monusdtp_signal_sampling.csv"
        )

    def test_tardis_bybit_linear_monusdtp(self) -> None:
        self._assert_invariants_and_fixture(
            "BYBIT.MONUSDTP", "tardis_bybit_monusdtp_signal_sampling.csv"
        )

    def test_tardis_okx_swap_monusdtp(self) -> None:
        self._assert_invariants_and_fixture(
            "OKX.MONUSDTP", "tardis_okx_monusdtp_signal_sampling.csv"
        )

    def test_tardis_hyperliquid_perp_monusdcp(self) -> None:
        self._assert_invariants_and_fixture(
            "HYPERLIQUID.MONUSDCP", "tardis_hyperliquid_monusdcp_signal_sampling.csv"
        )


if __name__ == "__main__":
    unittest.main()
