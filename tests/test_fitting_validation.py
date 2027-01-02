from __future__ import annotations

import unittest

import numpy as np
import pandas as pd

from monte.fitting import (
    chronological_split,
    fit_target_horizon,
    independent_window_count,
    out_of_sample_fit_quality,
    sign_stability_frame,
    walk_forward_folds,
)

NS = 1_000_000_000


def _sample_frame(rows: int = 1000, *, step_seconds: float = 1.0, seed: int = 7) -> pd.DataFrame:
    """Build a 1s-clock sample table with one real feature and one noise feature."""
    rng = np.random.default_rng(seed)
    signal = rng.normal(size=rows)
    noise = rng.normal(size=rows)
    target = 0.5 * signal + rng.normal(scale=0.5, size=rows)
    return pd.DataFrame(
        {
            "timestamp": (np.arange(rows) * step_seconds * NS).astype("int64"),
            "signal": signal,
            "noise": noise,
            "target_2s": target,
        }
    )


class ChronologicalSplitTests(unittest.TestCase):
    def test_split_is_chronological_with_embargo_gap(self) -> None:
        df = _sample_frame().sample(frac=1.0, random_state=1)

        train_df, test_df = chronological_split(df, embargo_seconds=10.0, test_fraction=0.25)

        self.assertTrue(train_df["timestamp"].is_monotonic_increasing)
        self.assertTrue(test_df["timestamp"].is_monotonic_increasing)
        gap_ns = int(test_df["timestamp"].iloc[0]) - int(train_df["timestamp"].iloc[-1])
        self.assertGreater(gap_ns, 10 * NS)
        self.assertLessEqual(gap_ns, 11 * NS)
        # The 999s span leaves a 249.75s test window: rows 750..999, train rows 0..739.
        self.assertEqual(len(test_df), 250)
        self.assertEqual(len(train_df), 740)

    def test_split_at_explicit_timestamp(self) -> None:
        df = _sample_frame(100)

        train_df, test_df = chronological_split(
            df, embargo_seconds=2.0, split_timestamp_ns=60 * NS
        )

        self.assertEqual(int(test_df["timestamp"].iloc[0]), 60 * NS)
        self.assertEqual(int(train_df["timestamp"].iloc[-1]), 57 * NS)

    def test_split_rejects_ambiguous_or_empty_requests(self) -> None:
        df = _sample_frame(100)

        with self.assertRaisesRegex(ValueError, "exactly one"):
            chronological_split(df, embargo_seconds=1.0)
        with self.assertRaisesRegex(ValueError, "exactly one"):
            chronological_split(
                df, embargo_seconds=1.0, test_fraction=0.2, split_timestamp_ns=50 * NS
            )
        with self.assertRaisesRegex(ValueError, "between 0 and 1"):
            chronological_split(df, embargo_seconds=1.0, test_fraction=1.0)
        with self.assertRaisesRegex(ValueError, "non-negative"):
            chronological_split(df, embargo_seconds=-1.0, test_fraction=0.2)
        with self.assertRaisesRegex(ValueError, "empty side"):
            chronological_split(df, embargo_seconds=500.0, test_fraction=0.2)
        with self.assertRaisesRegex(ValueError, "empty sample table"):
            chronological_split(df.iloc[0:0], embargo_seconds=1.0, test_fraction=0.2)


class WalkForwardFoldTests(unittest.TestCase):
    def test_folds_expand_train_and_tile_the_test_span(self) -> None:
        df = _sample_frame()

        folds = walk_forward_folds(df, n_folds=4, embargo_seconds=5.0)

        self.assertEqual(len(folds), 4)
        train_sizes = [len(train_df) for train_df, _ in folds]
        self.assertEqual(train_sizes, sorted(train_sizes))
        self.assertLess(train_sizes[0], train_sizes[-1])
        test_timestamps = np.concatenate([test_df["timestamp"].to_numpy() for _, test_df in folds])
        self.assertEqual(len(test_timestamps), len(set(test_timestamps)))
        self.assertEqual(int(test_timestamps[-1]), int(df["timestamp"].iloc[-1]))
        for train_df, test_df in folds:
            gap_ns = int(test_df["timestamp"].iloc[0]) - int(train_df["timestamp"].iloc[-1])
            self.assertGreater(gap_ns, 5 * NS)

    def test_folds_reject_bad_arguments(self) -> None:
        df = _sample_frame(100)

        with self.assertRaisesRegex(ValueError, "n_folds"):
            walk_forward_folds(df, n_folds=0, embargo_seconds=1.0)
        with self.assertRaisesRegex(ValueError, "min_train_fraction"):
            walk_forward_folds(df, n_folds=2, embargo_seconds=1.0, min_train_fraction=0.0)
        with self.assertRaisesRegex(ValueError, "fold 0"):
            walk_forward_folds(df, n_folds=2, embargo_seconds=500.0)


class IndependentWindowCountTests(unittest.TestCase):
    def test_counts_rows_at_least_one_lookahead_apart(self) -> None:
        df = _sample_frame(100)

        self.assertEqual(independent_window_count(df, lookahead_seconds=1.0), 100)
        self.assertEqual(independent_window_count(df, lookahead_seconds=2.0), 50)
        self.assertEqual(independent_window_count(df, lookahead_seconds=30.0), 4)
        self.assertEqual(independent_window_count(df.iloc[0:0], lookahead_seconds=2.0), 0)

    def test_counts_irregular_event_samples(self) -> None:
        df = pd.DataFrame({"timestamp": [0, 1 * NS, 5 * NS, 5 * NS + 1, 20 * NS]})

        self.assertEqual(independent_window_count(df, lookahead_seconds=4.0), 3)

    def test_rejects_non_positive_lookahead(self) -> None:
        with self.assertRaisesRegex(ValueError, "positive"):
            independent_window_count(_sample_frame(10), lookahead_seconds=0.0)


class OutOfSampleFitQualityTests(unittest.TestCase):
    def _fit(self, train_df: pd.DataFrame) -> dict:
        return fit_target_horizon(
            train_df,
            feature_columns=["signal", "noise"],
            target_cols_by_horizon={2.0: "target_2s"},
            fit_lookahead_labels={2.0: "2s"},
            seconds=2.0,
        )

    def test_scores_a_real_fit_on_unseen_rows(self) -> None:
        train_df, test_df = chronological_split(
            _sample_frame(), embargo_seconds=2.0, test_fraction=0.3
        )
        fit_result = self._fit(train_df)

        quality = out_of_sample_fit_quality(fit_result, test_df)

        self.assertEqual(quality["target_col"], "target_2s")
        self.assertEqual(quality["test_rows"], len(test_df))
        self.assertEqual(quality["independent_windows"], (len(test_df) + 1) // 2)
        self.assertEqual(quality["train_r2"], fit_result["r2"])
        self.assertGreater(quality["r2"], 0.3)
        self.assertGreater(quality["r2_vs_no_change"], 0.3)

        predicted = test_df["signal"] * fit_result["weights"]["signal"] + (
            test_df["noise"] * fit_result["weights"]["noise"]
        )
        residual = test_df["target_2s"] - predicted
        self.assertAlmostEqual(quality["rmse"], float(np.sqrt((residual**2).mean())))

    def test_fit_on_noise_does_not_beat_no_change_out_of_sample(self) -> None:
        df = _sample_frame()
        df["target_2s"] = np.random.default_rng(11).normal(size=len(df))
        train_df, test_df = chronological_split(df, embargo_seconds=2.0, test_fraction=0.3)

        quality = out_of_sample_fit_quality(self._fit(train_df), test_df)

        self.assertLess(quality["r2_vs_no_change"], 0.02)

    def test_skips_rows_with_missing_values_and_rejects_none_left(self) -> None:
        train_df, test_df = chronological_split(
            _sample_frame(), embargo_seconds=2.0, test_fraction=0.3
        )
        fit_result = self._fit(train_df)
        test_df.loc[test_df.index[:10], "signal"] = np.nan

        self.assertEqual(
            out_of_sample_fit_quality(fit_result, test_df)["test_rows"], len(test_df) - 10
        )
        with self.assertRaisesRegex(ValueError, "No out-of-sample rows"):
            out_of_sample_fit_quality(fit_result, test_df.assign(signal=np.nan))


class SignStabilityTests(unittest.TestCase):
    def test_flags_feature_whose_sign_flips_between_train_and_test(self) -> None:
        train_df, test_df = chronological_split(
            _sample_frame(), embargo_seconds=2.0, test_fraction=0.3
        )
        train_df["flipped"] = train_df["target_2s"]
        test_df["flipped"] = -test_df["target_2s"]
        train_df["constant"] = 1.0
        test_df["constant"] = 1.0

        frame = sign_stability_frame(
            train_df,
            test_df,
            feature_columns=["signal", "flipped", "constant"],
            target_col="target_2s",
        )

        self.assertEqual(list(frame["feature"]), ["signal", "flipped", "constant"])
        self.assertEqual(list(frame["sign_stable"]), [True, False, False])
        self.assertGreater(frame.loc[0, "train_corr"], 0.5)
        self.assertGreater(frame.loc[0, "test_corr"], 0.5)
        self.assertAlmostEqual(frame.loc[1, "test_corr"], -1.0)
        self.assertTrue(np.isnan(frame.loc[2, "train_corr"]))
        self.assertEqual(int(frame.loc[0, "train_rows"]), len(train_df))
        self.assertEqual(int(frame.loc[0, "test_rows"]), len(test_df))


if __name__ == "__main__":
    unittest.main()
