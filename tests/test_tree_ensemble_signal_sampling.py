"""Sample `TreeEnsemble` (converted via `xgboost_to_signal`) on real KURU2
MON/USDC data.

Exercises three ensembles side by side:
- A strict regression ensemble (`allow_missing=False`) over best-level book
  imbalance and spread in bps, plus a baseline midpoint + tree delta valuation.
- A strict ensemble wired to a spread-gated feature (`Cond(spread < 15, ...)`),
  exercising invalid/empty rows and mid-stream recovery.
- A missing-tolerant ensemble (`allow_missing=True`) wired to the same gated
  feature, exercising XGBoost's `default_left` missing-value routing.
"""

from __future__ import annotations

import csv
import io
import os
from pathlib import Path
import struct
from tempfile import TemporaryDirectory
import unittest

from monte.fitting import xgboost_to_signal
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
    Midpoint,
    TradeAttrImpulse,
)
from tests.signal_sampling_fixture import assert_matches_fixture

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests/fixtures"
STEM = "kuru2_monusdc_tree_ensemble_2026-10-19_144700_144900"
INSTRUMENT = "KURU2.MONUSDC"


def _f32(value: float) -> float:
    return struct.unpack("<f", struct.pack("<f", value))[0]


def _example_xgb_model() -> dict:
    """Two-tree XGBoost JSON model over (`imbalance`, `unused_feat`, `spread_bps`)."""
    return {
        "learner": {
            "feature_names": ["imbalance", "unused_feat", "spread_bps"],
            "learner_model_param": {
                "base_score": "[0.0]",
                "num_class": "0",
                "num_feature": "3",
                "num_target": "1",
            },
            "objective": {"name": "reg:squarederror"},
            "gradient_booster": {
                "name": "gbtree",
                "model": {
                    "trees": [
                        {
                            # Tree 0: imbalance < 0.0 -> -0.0002,
                            #         else if spread_bps < 15.0 -> 0.0003,
                            #         else -> 0.0001
                            #         (missing spread_bps routes left -> 0.0003)
                            "split_indices": [0, 0, 2, 0, 0],
                            "split_conditions": [0.0, -0.0002, 15.0, 0.0003, 0.0001],
                            "left_children": [1, -1, 3, -1, -1],
                            "right_children": [2, -1, 4, -1, -1],
                            "default_left": [0, 0, 1, 0, 0],
                            "split_type": [0, 0, 0, 0, 0],
                        },
                        {
                            # Tree 1: imbalance < 0.25 -> -0.00005, else -> 0.00015
                            "split_indices": [0, 0, 0],
                            "split_conditions": [0.25, -0.00005, 0.00015],
                            "left_children": [1, -1, -1],
                            "right_children": [2, -1, -1],
                            "default_left": [1, 0, 0],
                            "split_type": [0, 0, 0],
                        },
                    ]
                },
            },
        },
        "version": [2, 1, 0],
    }


def _eval_model_py(imbalance: float, spread_bps: float | None) -> float:
    """Exact Python reference of `_example_xgb_model()` using f32 split/leaf semantics."""
    imb = _f32(imbalance)
    spr = _f32(spread_bps) if spread_bps is not None else None
    t0 = (
        _f32(-0.0002)
        if imb < _f32(0.0)
        else (_f32(0.0003) if (spr is None or spr < _f32(15.0)) else _f32(0.0001))
    )
    t1 = _f32(-0.00005) if imb < _f32(0.25) else _f32(0.00015)
    return t0 + t1


def sampling_spec(output_path: Path) -> SignalSamplingSpec:
    bid_px = BookField(INSTRUMENT, "bid", "price", 0)
    bid_qty = BookField(INSTRUMENT, "bid", "quantity", 0)
    ask_qty = BookField(INSTRUMENT, "ask", "quantity", 0)
    ask_px = BookField(INSTRUMENT, "ask", "price", 0)
    trade_sq = TradeAttrImpulse(INSTRUMENT, "signed_quantity")
    trade_px = TradeAttrImpulse(INSTRUMENT, "price")

    mid = Midpoint(INSTRUMENT)
    imbalance = Expression("(s0 - s1) / (s0 + s1)", [bid_qty, ask_qty])
    spread_bps = Expression("10000 * (s1 - s0) / s2", [bid_px, ask_px, mid])
    gated_spread_bps = Cond(spread_bps < 15.0, spread_bps, Invalid())

    strict_tree = xgboost_to_signal(
        _example_xgb_model(),
        {
            "imbalance": imbalance,
            "unused_feat": trade_px,
            "spread_bps": spread_bps,
        },
        allow_missing=False,
    )
    strict_gated_tree = xgboost_to_signal(
        _example_xgb_model(),
        {
            "imbalance": imbalance,
            "unused_feat": trade_px,
            "spread_bps": gated_spread_bps,
        },
        allow_missing=False,
    )
    missing_tree = xgboost_to_signal(
        _example_xgb_model(),
        {
            "imbalance": imbalance,
            "unused_feat": trade_px,
            "spread_bps": gated_spread_bps,
        },
        allow_missing=True,
    )
    valuation = mid + strict_tree

    fields = [
        bid_px,
        bid_qty,
        ask_qty,
        ask_px,
        trade_sq,
        trade_px,
        imbalance,
        spread_bps,
        strict_tree,
        strict_gated_tree,
        missing_tree,
        valuation,
    ]
    return SignalSamplingSpec(
        signals=fields,
        output_signals=fields,
        samplers=[
            ClockSampler(interval_ms=500),
            BookSampler(instrument=INSTRUMENT, bbo_price_only=True),
            BookSampler(instrument=INSTRUMENT, bbo_quantity_only=True),
            TradeSampler(instrument=INSTRUMENT),
        ],
        start_ts="2026-10-19T14:47:00 GMT",
        end_ts="2026-10-19T14:49:00 GMT",
        output_path=str(output_path),
        output_format="csv",
    )


class TreeEnsembleSignalSamplingTests(unittest.TestCase):
    def test_tree_ensemble_sampling_and_reference_formula(self) -> None:
        with TemporaryDirectory() as tmp:
            output = Path(tmp) / "samples.csv"
            spec = sampling_spec(output)
            SignalSampling.run(
                spec,
                binary_path=os.environ.get("MONTE_SIGNAL_SAMPLING_BINARY"),
                env={
                    "MARKET_DATA_ROOT": FIXTURES / "market_data",
                },
            )
            produced = output.read_text()
            expected = FIXTURES / f"{STEM}.csv"
            assert_matches_fixture(self, produced, expected, min_rows=200)

        rows = list(csv.DictReader(io.StringIO(produced)))
        self.assertGreaterEqual(len(rows), 200)

        imbalance_col = spec.output_signals[6].id
        spread_col = spec.output_signals[7].id
        strict_col = spec.output_signals[8].id
        strict_gated_col = spec.output_signals[9].id
        missing_col = spec.output_signals[10].id
        valuation_col = spec.output_signals[11].id

        seen_strict_outputs: set[float] = set()
        seen_missing_routed = False
        seen_strict_gated_invalid = False
        seen_strict_gated_valid = False

        for row in rows:
            imb = float(row[imbalance_col])
            spr = float(row[spread_col])
            strict_val = float(row[strict_col])
            missing_val = float(row[missing_col])
            valuation_val = float(row[valuation_col])
            mid = 0.5 * (float(row["best_bid_price_0"]) + float(row["best_ask_price_0"]))

            expected_strict = _eval_model_py(imb, spr)
            expected_missing = _eval_model_py(imb, spr if spr < 15.0 else None)

            self.assertAlmostEqual(strict_val, expected_strict, places=12)
            self.assertAlmostEqual(missing_val, expected_missing, places=12)
            self.assertAlmostEqual(valuation_val, mid + expected_strict, places=12)
            seen_strict_outputs.add(round(strict_val, 6))

            if spr < 15.0:
                self.assertAlmostEqual(float(row[strict_gated_col]), expected_strict, places=12)
                seen_strict_gated_valid = True
            else:
                self.assertEqual(row[strict_gated_col], "")
                seen_strict_gated_invalid = True

            if spr >= 15.0 and imb >= 0.0:
                self.assertGreater(missing_val, strict_val)
                seen_missing_routed = True

        self.assertGreaterEqual(len(seen_strict_outputs), 3)
        self.assertTrue(seen_missing_routed)
        self.assertTrue(seen_strict_gated_invalid)
        self.assertTrue(seen_strict_gated_valid)


if __name__ == "__main__":
    unittest.main()
