"""Based (Atlas) perpetual signal sampling tests on live recorded data."""
from __future__ import annotations

import csv
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from monte.market_data.catalog import classify_partition
from monte.signal_sampling import (
    BookSampler,
    SignalSampling,
    SignalSamplingSpec,
    TradeSampler,
)
from monte.signals import BookField, MarketDataCounter, PriceForNotional, TradeAttrImpulse
from tests.signal_sampling_fixture import assert_matches_fixture

REPO = Path(__file__).resolve().parents[1]
MARKET_DATA_ROOT = REPO / "tests" / "fixtures" / "market_data"
FIXTURES_DIR = REPO / "tests" / "fixtures"

PERP_START_NS = 1796889156078372000
PERP_END_NS = 1796889336406787000
PERP_SEGMENT = (
    MARKET_DATA_ROOT
    / "based"
    / "perp"
    / "events"
    / "BTCUSDT"
    / "2026"
    / "12"
    / "10"
    / f"{PERP_START_NS}_{PERP_END_NS}.avro"
)


def _sample_instrument(
    instrument: str, start_ns: int, end_ns: int, output_path: Path
) -> tuple[str, dict[str, str]]:
    bid_10k = PriceForNotional(instrument, 10_000.0, metric="bid")
    ask_10k = PriceForNotional(instrument, 10_000.0, metric="ask")
    packets = MarketDataCounter(instrument, "packets")
    signals = [
        BookField(instrument, "bid", "price", 0),
        BookField(instrument, "bid", "quantity", 0),
        BookField(instrument, "ask", "quantity", 0),
        BookField(instrument, "ask", "price", 0),
        bid_10k,
        ask_10k,
        TradeAttrImpulse(instrument, "signed_quantity"),
        TradeAttrImpulse(instrument, "price"),
        packets,
    ]
    spec = SignalSamplingSpec(
        signals=signals,
        output_signals=signals,
        samplers=[BookSampler(instrument), TradeSampler(instrument)],
        start_ts=start_ns,
        end_ts=end_ns,
        output_path=str(output_path),
        output_format="csv",
    )
    SignalSampling.run(
        spec,
        env={"MARKET_DATA_ROOT": str(MARKET_DATA_ROOT)},
    )
    cols = {
        "bid_10k": bid_10k.id,
        "ask_10k": ask_10k.id,
        "packets": packets.id,
    }
    return output_path.read_text(encoding="utf-8"), cols


class BasedSignalSamplingTests(unittest.TestCase):
    def test_based_perp_btcusdtp_signal_sampling(self) -> None:
        instrument = "BASED.BTCUSDTP"
        with TemporaryDirectory() as tmp:
            out1 = Path(tmp) / "run1.csv"
            out2 = Path(tmp) / "run2.csv"
            csv1, cols = _sample_instrument(instrument, PERP_START_NS, PERP_END_NS, out1)
            csv2, _ = _sample_instrument(instrument, PERP_START_NS, PERP_END_NS, out2)

        # Replay must be byte-for-byte deterministic.
        self.assertEqual(csv1, csv2)

        rows = list(csv.DictReader(csv1.splitlines()))
        self.assertGreaterEqual(len(rows), 200, f"{instrument} needs >= 200 rows")

        prev_ts = 0
        prev_packets = 0
        for row in rows:
            ts = int(row["timestamp"])
            self.assertGreaterEqual(ts, prev_ts)
            prev_ts = ts

            bp = float(row["best_bid_price_0"])
            bq = float(row["best_bid_quantity_0"])
            aq = float(row["best_ask_quantity_0"])
            ap = float(row["best_ask_price_0"])
            bid_10k = float(row[cols["bid_10k"]])
            ask_10k = float(row[cols["ask_10k"]])
            packets = int(float(row[cols["packets"]]))

            self.assertGreater(bp, 0.0)
            self.assertGreater(ap, bp, f"{instrument} crossed/locked at {ts}")
            self.assertGreater(bq, 0.0)
            self.assertGreater(aq, 0.0)
            self.assertLessEqual(bid_10k, bp + 1e-9)
            self.assertGreaterEqual(ask_10k, ap - 1e-9)
            self.assertGreaterEqual(packets, prev_packets)
            prev_packets = packets

        assert_matches_fixture(self, csv1, FIXTURES_DIR / "based_perp_btcusdtp_2026-12-10.csv")

    def test_based_recording_catalogs_from_segment_header(self) -> None:
        key, stream = classify_partition(
            ("based", "perp", "events", "BTCUSDT"),
            segment_path=PERP_SEGMENT,
        )
        self.assertEqual(key.instrument_id, "BASED.BTCUSDTP")
        self.assertEqual(stream, "events")


if __name__ == "__main__":
    unittest.main()
