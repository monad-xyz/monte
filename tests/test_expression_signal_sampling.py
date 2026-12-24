"""Exercise Expression at floating-point boundaries."""

from __future__ import annotations

import math
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from monte.signal_sampling import BookSampler, SignalSampling, SignalSamplingSpec
from monte.signals import Constant, Expression
from tests.signal_sampling_fixture import assert_matches_fixture

FIXTURES = Path(__file__).resolve().parent / "fixtures"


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
