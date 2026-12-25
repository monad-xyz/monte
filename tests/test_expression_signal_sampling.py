"""Exercise Expression at floating-point boundaries and across trade impulse resets."""

from __future__ import annotations

import csv
import math
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from monte.signal_sampling import (
    BookSampler, EOPSignalSampler, SignalSampling, SignalSamplingSpec, TradeSampler,
)
from monte.signals import (
    BookField, Constant, Expression, TimeClock, TradeAttrImpulse, deserialize_signal_closure,
)
from tests.signal_sampling_fixture import assert_matches_fixture

FIXTURES = Path(__file__).resolve().parent / "fixtures"


def trade_spec(output: Path) -> SignalSamplingSpec:
    instrument = "BINANCE.MONUSDTP"
    quantity = TradeAttrImpulse(instrument, "signed_quantity")
    clock = TimeClock(10)
    fields = [
        BookField(instrument, "bid", "price", 0),
        BookField(instrument, "bid", "quantity", 0),
        BookField(instrument, "ask", "quantity", 0),
        BookField(instrument, "ask", "price", 0),
        quantity,
        TradeAttrImpulse(instrument, "price"),
        Expression("tanh(s0 / 10000)", [quantity]),
        Expression("log1p(abs(s0))", [quantity]),
    ]
    return SignalSamplingSpec(
        signals=[*fields, clock],
        output_signals=fields,
        samplers=[
            TradeSampler(instrument, intra_packet=True),
            EOPSignalSampler(clock, 1, "absolute"),
        ],
        init_ts="2026-06-23T09:00:00 GMT",
        start_ts="2026-06-23T09:01:00 GMT",
        end_ts="2026-06-23T09:05:00 GMT",
        output_path=str(output),
        output_format="csv",
    )


class ExpressionSignalSamplingTests(unittest.TestCase):
    def test_mod_just_before_midnight(self) -> None:
        # Adding a day to this negative offset rounds to exactly 86400 in f64.
        offset = Constant(-1e-12)
        seconds = Expression("mod(s0, 86400)", [offset])
        hour = Expression("floor(s0 / 3600)", [seconds])
        # Compare before CSV formatting rounds the last representable second to 86400.
        expected = Constant(math.nextafter(86400.0, 0.0))
        fields = [
            Expression("s0 == s1", [seconds, expected]),
            hour,
            Expression("mod(s0, -86400) == s1", [offset, expected]),
        ]
        self.assert_samples(fields, "expression_mod.csv")

    def test_transcendental_functions(self) -> None:
        large = Constant(1000.0)
        tiny = Constant(1e-20)
        fields = [
            Expression("exp(2 * s0)", [large]),
            Expression("ln(1 + s0)", [tiny]),
            Expression("tanh(s0)", [large]),
            Expression("tanh(-s0)", [large]),
            Expression("tanh(s0)", [Constant(0.5)]),
            # Scale before CSV formatting so the tiny result remains visible.
            Expression("log1p(s0) / s0", [tiny]),
            Expression("log1p(s0)", [Constant(-0.5)]),
            Expression("log1p(s0)", [Constant(-1.0)]),
            Expression("log1p(s0)", [Constant(-2.0)]),
        ]
        self.assert_samples(fields, "expression_transcendental.csv")

    def test_composed_math_boundaries(self) -> None:
        large = Constant(1000.0)
        fields = [
            Expression("exp(s0) - 1", [Constant(1e-20)]),
            Expression("sqrt(s0 * s0 + 1)", [Constant(1e200)]),
            Expression("1 / (1 + exp(-s0))", [Constant(-1000.0)]),
            Expression("ln(1 + exp(s0))", [large]),
        ]
        self.assert_samples(fields, "expression_math_boundaries.csv")

    def test_trade_transform_configuration(self) -> None:
        spec = trade_spec(Path("samples.csv"))
        data = spec.to_dict()
        self.assertEqual(data["feeds"], [{"instrument": "BINANCE.MONUSDTP"}])
        restored = deserialize_signal_closure(data["signals"])
        bounded, magnitude = spec.output_signals[-2:]
        self.assertNotEqual(bounded.id, magnitude.id)
        for transform in (bounded, magnitude):
            rebuilt = restored[transform.id]
            self.assertEqual(rebuilt.to_json(), transform.to_json())
            self.assertEqual(rebuilt.signals[0].id, spec.output_signals[4].id)

    def test_trade_transforms_reset_between_packets(self) -> None:
        with TemporaryDirectory() as tmp:
            output = Path(tmp) / "samples.csv"
            spec = trade_spec(output)
            SignalSampling.run(
                spec,
                binary_path=os.environ.get("MONTE_SIGNAL_SAMPLING_BINARY"),
                env={"MARKET_DATA_ROOT": str(FIXTURES / "market_data")},
            )
            samples = output.read_text()
            assert_matches_fixture(
                self, samples, FIXTURES / "expression_trades.csv", min_rows=200
            )
            bounded, magnitude = spec.output_signals[-2:]
            saw_trade = saw_reset = False
            for row in csv.DictReader(samples.splitlines()):
                quantity = float(row["trade_signed_quantity"])
                if row[spec.samplers[0].id] == "1":
                    self.assertNotEqual(quantity, 0)
                    saw_trade = True
                elif saw_trade:
                    self.assertEqual(quantity, 0)
                    saw_reset = True
                self.assertAlmostEqual(float(row[bounded.id]), math.tanh(quantity / 10000), places=12)
                self.assertAlmostEqual(float(row[magnitude.id]), math.log1p(abs(quantity)), places=12)
            self.assertTrue(saw_reset)

    def assert_samples(self, fields: list[Expression], fixture: str) -> None:
        start = 1_795_467_540_000_000_000
        with TemporaryDirectory() as tmp:
            output = Path(tmp) / "samples.csv"
            spec = SignalSamplingSpec(
                signals=fields,
                output_signals=fields,
                samplers=[BookSampler(instrument="EXT_SYNTH.MONUSDC", intra_packet=False)],
                start_ts=start,
                end_ts=start + 300_000_000,
                output_path=str(output),
                output_format="csv",
            )
            SignalSampling.run(
                spec,
                binary_path=os.environ.get("MONTE_SIGNAL_SAMPLING_BINARY"),
                env={"MARKET_DATA_ROOT": str(FIXTURES / "market_data")},
            )
            assert_matches_fixture(
                self, output.read_text(), FIXTURES / fixture, min_rows=1
            )
