"""Out-of-sample validation helpers for fitted valuations.

These helpers implement the checks in
``docs/core-workflow/signal-research-best-practices.md``: strict chronological
train/test splits with an embargo, the count of independent lookahead windows,
out-of-sample fit quality, and train/test sign stability.
"""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from typing import Any

_NS_PER_SECOND = 1_000_000_000


def _embargo_ns(embargo_seconds: float) -> int:
    if embargo_seconds < 0:
        raise ValueError(f"embargo_seconds must be non-negative; got {embargo_seconds}.")
    return int(round(embargo_seconds * _NS_PER_SECOND))


def _split_at(sorted_df: Any, timestamp_col: str, split_ns: int, embargo_ns: int) -> tuple[Any, Any]:
    timestamps = sorted_df[timestamp_col]
    train_df = sorted_df[timestamps < split_ns - embargo_ns]
    test_df = sorted_df[timestamps >= split_ns]
    return train_df.copy(), test_df.copy()


def chronological_split(
    df: Any,
    *,
    embargo_seconds: float,
    test_fraction: float | None = None,
    split_timestamp_ns: int | None = None,
    timestamp_col: str = "timestamp",
) -> tuple[Any, Any]:
    """Split a sample table by time into train and out-of-sample test frames.

    Rows are never shuffled. Train rows end at least ``embargo_seconds`` before
    the first test row, so a train row's lookahead cannot read prices from the
    test window; pass an embargo at least as long as the longest lookahead
    horizon. Give exactly one of ``test_fraction`` (the last fraction of the
    covered time span becomes the test window) or ``split_timestamp_ns`` (for
    example a UTC day boundary).
    """
    if (test_fraction is None) == (split_timestamp_ns is None):
        raise ValueError("Give exactly one of test_fraction or split_timestamp_ns.")
    embargo_ns = _embargo_ns(embargo_seconds)
    if df.empty:
        raise ValueError("Cannot split an empty sample table.")
    sorted_df = df.sort_values(timestamp_col)
    if split_timestamp_ns is None:
        if not 0.0 < test_fraction < 1.0:
            raise ValueError(f"test_fraction must be between 0 and 1; got {test_fraction}.")
        start_ns = int(sorted_df[timestamp_col].iloc[0])
        end_ns = int(sorted_df[timestamp_col].iloc[-1])
        split_timestamp_ns = end_ns - int(round((end_ns - start_ns) * test_fraction))
    train_df, test_df = _split_at(sorted_df, timestamp_col, int(split_timestamp_ns), embargo_ns)
    if train_df.empty or test_df.empty:
        raise ValueError(
            "Chronological split left an empty side: "
            f"{len(train_df)} train rows and {len(test_df)} test rows. "
            "Sample a longer window or shorten the embargo."
        )
    return train_df, test_df


def walk_forward_folds(
    df: Any,
    *,
    n_folds: int,
    embargo_seconds: float,
    min_train_fraction: float = 0.5,
    timestamp_col: str = "timestamp",
) -> list[tuple[Any, Any]]:
    """Return expanding-window walk-forward ``(train, test)`` folds.

    The time span after the first ``min_train_fraction`` is cut into
    ``n_folds`` equal consecutive test windows. Each fold trains on every row
    that ends at least ``embargo_seconds`` before its test window starts, so
    later folds train on more history and no fold trains on its own future.
    """
    if n_folds < 1:
        raise ValueError(f"n_folds must be at least 1; got {n_folds}.")
    if not 0.0 < min_train_fraction < 1.0:
        raise ValueError(
            f"min_train_fraction must be between 0 and 1; got {min_train_fraction}."
        )
    embargo_ns = _embargo_ns(embargo_seconds)
    if df.empty:
        raise ValueError("Cannot split an empty sample table.")
    sorted_df = df.sort_values(timestamp_col)
    timestamps = sorted_df[timestamp_col]
    start_ns = int(timestamps.iloc[0])
    end_ns = int(timestamps.iloc[-1])
    first_test_ns = start_ns + int(round((end_ns - start_ns) * min_train_fraction))
    fold_ns = (end_ns - first_test_ns) / n_folds

    folds = []
    for fold in range(n_folds):
        test_start_ns = first_test_ns + int(round(fold * fold_ns))
        is_last = fold == n_folds - 1
        test_end_ns = end_ns + 1 if is_last else first_test_ns + int(round((fold + 1) * fold_ns))
        train_df = sorted_df[timestamps < test_start_ns - embargo_ns]
        test_df = sorted_df[(timestamps >= test_start_ns) & (timestamps < test_end_ns)]
        if train_df.empty or test_df.empty:
            raise ValueError(
                f"Walk-forward fold {fold} has {len(train_df)} train rows and "
                f"{len(test_df)} test rows. Use fewer folds, a longer window, or a "
                "shorter embargo."
            )
        folds.append((train_df.copy(), test_df.copy()))
    return folds


def independent_window_count(
    df: Any,
    *,
    lookahead_seconds: float,
    timestamp_col: str = "timestamp",
) -> int:
    """Count the non-overlapping lookahead windows covered by a sample table.

    Rows sampled more often than the lookahead horizon share most of their
    target window, so the row count ``n`` overstates the evidence. This is the
    ``N`` to quote beside ``n`` with any R-squared or t-statistic: the largest
    number of rows that are each at least ``lookahead_seconds`` apart.
    """
    if lookahead_seconds <= 0:
        raise ValueError(f"lookahead_seconds must be positive; got {lookahead_seconds}.")
    lookahead_ns = int(round(lookahead_seconds * _NS_PER_SECOND))
    count = 0
    next_free_ns: int | None = None
    for timestamp_ns in df[timestamp_col].sort_values().to_numpy():
        if next_free_ns is None or timestamp_ns >= next_free_ns:
            count += 1
            next_free_ns = int(timestamp_ns) + lookahead_ns
    return count


def out_of_sample_fit_quality(
    fit_result: Mapping[str, Any],
    test_df: Any,
    *,
    timestamp_col: str = "timestamp",
) -> dict[str, Any]:
    """Score a ``fit_target_horizon`` result on rows it was not fitted on.

    ``r2`` uses the same definition as the in-sample value (variance around
    the test mean). ``r2_vs_no_change`` compares against predicting no price
    change, which is the current-midpoint baseline: a positive value means the
    fitted valuation beats quoting around the current midpoint on unseen data.
    """
    import numpy as np

    target_col = fit_result["target_col"]
    weights = fit_result["weights"]
    feature_columns = list(weights)
    scored_df = test_df.dropna(subset=[target_col, *feature_columns])
    if scored_df.empty:
        raise ValueError(f"No out-of-sample rows have {target_col} and every feature.")

    X = scored_df[feature_columns].to_numpy(dtype=float)
    y = scored_df[target_col].to_numpy(dtype=float)
    feature_weights = np.array([weights[col] for col in feature_columns], dtype=float)
    residual = y - (float(fit_result["intercept"]) + X @ feature_weights)

    squared_error = float(np.sum(residual**2))
    total_variance = float(np.sum((y - y.mean()) ** 2))
    no_change_error = float(np.sum(y**2))
    return {
        "lookahead_seconds": fit_result["lookahead_seconds"],
        "target_col": target_col,
        "test_rows": int(len(scored_df)),
        "independent_windows": independent_window_count(
            scored_df,
            lookahead_seconds=fit_result["lookahead_seconds"],
            timestamp_col=timestamp_col,
        ),
        "train_r2": float(fit_result["r2"]),
        "r2": float("nan") if total_variance == 0.0 else 1.0 - squared_error / total_variance,
        "r2_vs_no_change": (
            float("nan") if no_change_error == 0.0 else 1.0 - squared_error / no_change_error
        ),
        "rmse": float(np.sqrt(squared_error / len(scored_df))),
    }


def sign_stability_frame(
    train_df: Any,
    test_df: Any,
    *,
    feature_columns: Sequence[str],
    target_col: str,
) -> Any:
    """Return each feature's univariate target correlation on train and test.

    A feature whose correlation changes sign between the train and test frames
    is noise or fitted to one regime; ``sign_stable`` is ``False`` for it, and
    for a feature with no measurable correlation on either side.
    """
    import numpy as np
    import pandas as pd

    def correlations(frame: Any) -> tuple[dict[str, float], int]:
        clean_df = frame.dropna(subset=[target_col, *feature_columns])
        y = clean_df[target_col].to_numpy(dtype=float)
        result = {}
        for col in feature_columns:
            x = clean_df[col].to_numpy(dtype=float)
            if len(clean_df) < 2 or x.std() == 0.0 or y.std() == 0.0:
                result[col] = float("nan")
            else:
                result[col] = float(np.corrcoef(x, y)[0, 1])
        return result, int(len(clean_df))

    train_corr, train_rows = correlations(train_df)
    test_corr, test_rows = correlations(test_df)
    rows = []
    for col in feature_columns:
        train_value, test_value = train_corr[col], test_corr[col]
        stable = bool(
            np.isfinite(train_value)
            and np.isfinite(test_value)
            and train_value * test_value > 0.0
        )
        rows.append(
            {
                "feature": col,
                "train_corr": train_value,
                "test_corr": test_value,
                "train_rows": train_rows,
                "test_rows": test_rows,
                "sign_stable": stable,
            }
        )
    return pd.DataFrame(rows)
