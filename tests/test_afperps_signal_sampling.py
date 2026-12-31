"""Sample `AFPERPS.BTCUSDCP` order book and trade signals on the live mainnet fixture.

The archive under `tests/fixtures/market_data/afperps/` is a live Sui mainnet
recording of `AFPERPS.BTCUSDCP` (checkpoints 354675780..=354676085,
`2026-12-11T05:13:46Z..05:15:00Z`) seeded from the on-chain B+ tree at
checkpoint 354675779 and covering the 05:14:00Z minute snapshot, live maker
quote updates, cancels, and taker fills.
"""
from __future__ import annotations

import csv
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from monte.fit_signals import TopOfBookImbalanceFitSignal
from monte.signal_sampling import (
    BookSampler,
    ClockSampler,
    SignalSampling,
    SignalSamplingSpec,
    TradeSampler,
)
from monte.signals import (
    BookField,
    Cond,
    Expression,
    Invalid,
    Microprice,
    Midpoint,
    TradeAttrImpulse,
)
from tests.signal_sampling_fixture import assert_matches_fixture

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests/fixtures"
FIXTURE = FIXTURES / "afperps_btcusdcp_2026-12-11_051400_051500.csv"
INSTRUMENT = "AFPERPS.BTCUSDCP"

BID = BookField(INSTRUMENT, "bid", "price", 0)
BID_QUANTITY = BookField(INSTRUMENT, "bid", "quantity", 0)
ASK_QUANTITY = BookField(INSTRUMENT, "ask", "quantity", 0)
ASK = BookField(INSTRUMENT, "ask", "price", 0)
MIDPOINT = Midpoint(INSTRUMENT)
MICROPRICE = Microprice(INSTRUMENT, exclude_own_orders=True)
BOOK_IMBALANCE = TopOfBookImbalanceFitSignal(INSTRUMENT).get_signal()
SPREAD = Cond(
    Expression(
        "(min(s0, s1, s2, s3) > 0) * (s3 >= s0)",
        [BID, BID_QUANTITY, ASK_QUANTITY, ASK],
    ),
    Expression("s1 - s0", [BID, ASK]),
    Invalid(),
)
TRADE_SIGNED_QTY = TradeAttrImpulse(INSTRUMENT, "signed_quantity")
TRADE_PRICE = TradeAttrImpulse(INSTRUMENT, "price")


def sampling_spec(output_path: Path) -> SignalSamplingSpec:
    fields = [
        BID,
        BID_QUANTITY,
        ASK_QUANTITY,
        ASK,
        MIDPOINT,
        MICROPRICE,
        SPREAD,
        BOOK_IMBALANCE,
        TRADE_SIGNED_QTY,
        TRADE_PRICE,
    ]
    return SignalSamplingSpec(
        signals=fields,
        output_signals=fields,
        samplers=[
            ClockSampler(interval_ms=1000),
            BookSampler(instrument=INSTRUMENT),
            TradeSampler(instrument=INSTRUMENT),
        ],
        start_ts="2026-12-11T05:14:01 GMT",
        end_ts="2026-12-11T05:14:59 GMT",
        output_path=str(output_path),
        output_format="csv",
    )


class AfperpsSignalSamplingTests(unittest.TestCase):
    def test_afperps_signal_sampling_matches_fixture(self) -> None:
        with TemporaryDirectory() as tmp:
            output = Path(tmp) / "samples.csv"
            SignalSampling.run(
                sampling_spec(output),
                binary_path=os.environ.get("AFPERPS_TEST_SIGNAL_SAMPLING_BINARY"),
                env={"MARKET_DATA_ROOT": FIXTURES / "market_data"},
            )
            assert_matches_fixture(self, output.read_text(), FIXTURE, min_rows=50)

    def test_fixture_values_and_spread_invariants(self) -> None:
        with FIXTURE.open() as handle:
            rows = list(csv.DictReader(handle))
        self.assertGreaterEqual(len(rows), 50)

        columns = {
            BID.id: "best_bid_price_0",
            BID_QUANTITY.id: "best_bid_quantity_0",
            ASK_QUANTITY.id: "best_ask_quantity_0",
            ASK.id: "best_ask_price_0",
        }

        def number(row: dict[str, str], signal) -> float:
            raw = row[columns.get(signal.id, signal.id)]
            self.assertNotIn(raw, ("", "nan"), f"unexpected invalid value in {row}")
            return float(raw)

        trade_count = 0
        for row in rows:
            bid = number(row, BID)
            bid_qty = number(row, BID_QUANTITY)
            ask_qty = number(row, ASK_QUANTITY)
            ask = number(row, ASK)
            midpoint = number(row, MIDPOINT)
            microprice = number(row, MICROPRICE)
            spread = number(row, SPREAD)
            imbalance = number(row, BOOK_IMBALANCE)

            # Seeded at window start: zero crossed or locked spreads anywhere.
            self.assertGreater(bid, 0.0)
            self.assertGreater(bid_qty, 0.0)
            self.assertGreater(ask_qty, 0.0)
            self.assertLess(bid, ask, f"crossed or locked book in {row}")
            self.assertGreater(spread, 0.0)
            self.assertAlmostEqual(spread, ask - bid, places=5)
            self.assertAlmostEqual(midpoint, 0.5 * (bid + ask), places=5)

            expected_imbalance = (bid_qty - ask_qty) / (bid_qty + ask_qty)
            self.assertAlmostEqual(imbalance, expected_imbalance, places=5)
            self.assertTrue(-1.0 <= imbalance <= 1.0)

            expected_microprice = (bid * ask_qty + ask * bid_qty) / (bid_qty + ask_qty)
            self.assertAlmostEqual(microprice, expected_microprice, places=4)
            self.assertLess(bid, microprice)
            self.assertLess(microprice, ask)

            signed_qty = float(row["trade_signed_quantity"])
            if signed_qty != 0.0:
                trade_count += 1
                self.assertGreater(float(row["trade_price"]), 0.0)

        self.assertGreaterEqual(trade_count, 1)


if __name__ == "__main__":
    unittest.main()
