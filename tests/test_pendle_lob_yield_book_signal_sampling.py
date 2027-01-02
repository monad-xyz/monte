"""Real Pendle Limit Order Book (PENDLELOB) yield books on Ethereum (1), recorded
live on 2027-01-02, 06:35:10 to 06:49:10 UTC, for two markets:

- USDat 14 Jan 2027 (6 decimals), whose book changes six times and has one
  on-chain fill: a taker bought 4,511.9 YT from a maker at the best ask.
- STRCx 25 Feb 2027, whose book is crossed throughout: the best long yield
  (bid) is above the best short yield (ask).

A level's price is an annual implied yield, and `PriceFromApy` turns it into
the price of PT or YT."""

import csv
import math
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
from monte.signals import (
    BookField,
    ImpliedApy,
    MarketDataCounter,
    Microprice,
    Midpoint,
    PriceForSize,
    PriceFromApy,
    TradeAttrImpulse,
    deserialize_signal_closure,
)
from tests.signal_sampling_fixture import assert_matches_fixture
from tests.venue_sampling import book_level_fields, trade_fields


FIXTURES = Path(__file__).parent / "fixtures"
STEM = "pendle_lob_yield_book_ethereum_usdat_strcx_2027-01-02_063510_064910"

USDAT = "PENDLELOB.1.USDAT_14JAN2027_4CCF6D"
STRCX = "PENDLELOB.1.STRCX_25FEB2027_690CE8"
USDAT_EXPIRY_S = 1_799_884_800
SECONDS_PER_YEAR = 31_536_000

_MICRO = Microprice(USDAT, exclude_own_orders=True)
_PT = PriceFromApy(_MICRO, USDAT_EXPIRY_S)
COLUMNS = {
    **dict(zip(("bid", "bid_qty", "ask_qty", "ask"), book_level_fields(USDAT))),
    **dict(zip(("trade_qty", "trade"), trade_fields(USDAT))),
    "packets": MarketDataCounter(USDAT, "packets"),
    "mid": Midpoint(USDAT),
    "micro": _MICRO,
    "bid_1m": PriceForSize(USDAT, 1_000_000, "bid"),
    "pt": _PT,
    "yt": PriceFromApy(_MICRO, USDAT_EXPIRY_S, is_yt_price=True),
    "pt_bid": PriceFromApy(BookField(USDAT, "ask", "price", 0), USDAT_EXPIRY_S),
    "pt_ask": PriceFromApy(BookField(USDAT, "bid", "price", 0), USDAT_EXPIRY_S),
    "yt_trade": PriceFromApy(
        TradeAttrImpulse(USDAT, "price"), USDAT_EXPIRY_S, is_yt_price=True
    ),
    "round_trip": ImpliedApy(_PT, USDAT_EXPIRY_S),
    **dict(
        zip(
            ("crossed_bid", "crossed_bid_qty", "crossed_ask_qty", "crossed_ask"),
            book_level_fields(STRCX),
        )
    ),
    "crossed_mid": Midpoint(STRCX),
}


def sampling_spec(output_path):
    fields = list(COLUMNS.values())
    return SignalSamplingSpec(
        signals=fields,
        output_signals=fields,
        samplers=[
            TradeSampler(instrument=USDAT),
            BookSampler(instrument=USDAT, bbo_price_only=False),
            ClockSampler(interval_ms=4_000),
        ],
        start_ts="2027-01-02T06:35:10 GMT",
        end_ts="2027-01-02T06:49:10 GMT",
        output_path=str(output_path),
        output_format="csv",
    )


def read_rows():
    """The fixture's rows, as numbers by column name; None where invalid."""
    with (FIXTURES / f"{STEM}.csv").open() as handle:
        reader = csv.reader(handle)
        header = next(reader)
        first = len(header) - len(COLUMNS)
        return [
            {"ts": int(row[0])}
            | {
                name: float(value) if value else None
                for name, value in zip(COLUMNS, row[first:])
            }
            for row in reader
        ]


class PendleLobYieldBookSignalSamplingTests(unittest.TestCase):
    def test_01_sampling_matches_fixture(self):
        with TemporaryDirectory() as tmpdir:
            output = Path(tmpdir) / "samples.csv"
            SignalSampling.run(
                sampling_spec(output),
                binary_path=os.environ.get("MONTE_SIGNAL_SAMPLING_BINARY"),
                env={"MARKET_DATA_ROOT": FIXTURES / "market_data"},
            )
            assert_matches_fixture(
                self, output.read_text(), FIXTURES / f"{STEM}.csv", min_rows=200
            )

    def test_02_prices_discount_the_yield_to_maturity(self):
        for row in read_rows():
            years = (USDAT_EXPIRY_S - row["ts"] / 1e9) / SECONDS_PER_YEAR
            self.assertLess(row["bid"], row["micro"])
            self.assertLess(row["micro"], row["ask"])
            self.assertLessEqual(row["bid_1m"], row["bid"])
            self.assertAlmostEqual(row["pt"], (1 + row["micro"]) ** -years, places=12)
            self.assertAlmostEqual(row["pt"] + row["yt"], 1, places=12)
            self.assertAlmostEqual(row["round_trip"], row["micro"], places=11)
            # Lifting the yield ask sells PT, so it is where PT is bid.
            self.assertLess(row["pt_bid"], row["pt"])
            self.assertLess(row["pt"], row["pt_ask"])

    def test_03_price_drifts_while_the_yield_stays(self):
        rows = read_rows()
        still = [row for row in rows if row["micro"] == rows[0]["micro"]]
        self.assertGreater(len(still), 20)
        prices = [row["pt"] for row in still]
        self.assertEqual(prices, sorted(prices))
        self.assertGreater(prices[-1], prices[0])

    def test_04_fill_prints_at_the_makers_yield(self):
        trades = [row for row in read_rows() if row["trade_qty"]]
        self.assertEqual(len(trades), 1)
        (trade,) = trades
        # From the OrderFilledV2 log, in a block 7 s before the recorder
        # received it: the maker sold 4,511.912397 YT. They were not paid in
        # SY, so the PT value (`notionalVolume`) gives the price.
        self.assertEqual(trade["trade_qty"], 4511.912397)
        price = 1 - 4505.123157 / 4511.912397
        block_s = 1_798_871_891
        years = (USDAT_EXPIRY_S - block_s) / SECONDS_PER_YEAR
        self.assertAlmostEqual(
            trade["trade"], math.expm1(-math.log1p(-price) / years), places=11
        )
        # The best short yield was 4.8%. Rounding in `notionalVolume` moves the
        # fill by 0.00003%.
        self.assertEqual(trade["ask"], 0.048)
        self.assertAlmostEqual(trade["trade"], 0.048, delta=1e-6)
        # Seven seconds of drift, since it is priced at the receive time.
        self.assertAlmostEqual(trade["yt_trade"], price, delta=2e-8)

    def test_05_crossed_book_is_kept_without_a_midpoint(self):
        for row in read_rows():
            self.assertGreater(row["crossed_bid"], row["crossed_ask"])
            self.assertIsNone(row["crossed_mid"])

    def test_06_python_wrapper(self):
        midpoint = Midpoint(USDAT)
        pt = PriceFromApy(midpoint, USDAT_EXPIRY_S)
        yt = PriceFromApy(midpoint, USDAT_EXPIRY_S, is_yt_price=True)
        self.assertEqual(pt.name, "PriceFromApy")
        self.assertEqual(pt.id, PriceFromApy(midpoint, USDAT_EXPIRY_S, is_yt_price=False).id)
        ids = {pt.id, yt.id, ImpliedApy(midpoint, USDAT_EXPIRY_S).id}
        self.assertEqual(len(ids), 3)
        self.assertEqual(pt.required_instruments, {USDAT})
        self.assertIn("PriceFromApy(", yt._compact_readable_str())
        specs = [signal.to_json() for signal in yt.closure()]
        self.assertEqual(deserialize_signal_closure(specs)[yt.id], yt)
        with self.assertRaises(ValueError):
            PriceFromApy(midpoint, 0)
        with self.assertRaises(ValueError):
            PriceFromApy(midpoint, USDAT_EXPIRY_S, is_yt_price="yes")  # type: ignore[arg-type]


if __name__ == "__main__":
    unittest.main()
