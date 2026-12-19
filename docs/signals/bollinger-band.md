# BollingerBand

Computes one output (`middle`, `upper`, `lower`, or `percent_b`) of
exponentially weighted Bollinger bands on an explicit `clock` signal.

Bollinger bands form a rolling volatility envelope around the input's moving
average: `upper` and `lower` widen during volatile regimes and tighten when the
market is calm, giving a regime-adaptive sense of how extreme the current value
is. `percent_b` rescales that position like a z-score—`0.5` sits right at the
rolling mean, `0` and `1` sit at `±num_std` standard deviations, and values
below `0` or above `1` indicate moves outside the band.

```text
alpha    = 2.0 / (max(length, 2.0) + 1.0)
diff     = (input - previous_input) + previous_residual
residual = (1.0 - alpha) * diff
mean     = input - residual
variance = (1.0 - alpha) * (variance + alpha * diff^2)
upper    = mean + num_std * sqrt(variance)
lower    = mean - num_std * sqrt(variance)
percent_b = 0.5 + residual / (2 * num_std * sqrt(variance))
```

- **Dependencies:** `input`, `clock`, `length`, `num_std`
- **Impulse:** no

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `input` | `Signal` | required | Numeric Signal to track |
| `clock` | `Signal` | required | Numeric Signal; samples when `clock` is valid and nonzero |
| `length` | `Signal` | required | Numeric Signal (typically [`Constant`](constant.md)); clamped to `max(length, 2.0)` |
| `num_std` | `Signal` | required | Numeric Signal (typically [`Constant`](constant.md)); must be non-negative when read |
| `output` | `str` | required | `"middle"`, `"upper"`, `"lower"`, or `"percent_b"` |

## Behavior And Validity

- Samples `input` on the exact same schedule and with the same `alpha` as
  [`EMA`](ema.md) with the same `input`, `clock`, and `length`, so
  `output="middle"` equals that `EMA`.
- The first valid sample sets `mean = input`, `residual = 0`, and `variance = 0`, so the band
  starts narrow and widens over roughly `length` samples.
- **`output`:**
  - `middle`: exponentially weighted mean (ignores `num_std`).
  - `upper` / `lower`: `middle ± num_std * sqrt(variance)`.
  - `percent_b`: `(input - lower) / (upper - lower)` for the last sampled input
    (`0` at `lower`, `1` at `upper`). Invalid while the band has zero width
    (`upper == lower`) or twice the half-width overflows. Using the residual
    directly avoids subtracting nearly equal prices when the band is narrow.
- **Invalidation and restart:**
  - A clocked update where `input` or `length` is invalid invalidates the
    output and restarts from the next valid sample.
  - An invalid or negative `num_std` invalidates `upper`, `lower`, and
    `percent_b` (not `middle`).
- Each `output` is its own Signal with its own state.

## Python Usage

```python
from monte.signals import BollingerBand, Constant, Midpoint, TimeClock

mid = Midpoint("COINBASE.MONUSD")
clock = TimeClock(interval_seconds=1.0)
length = Constant(60)
num_std = Constant(2.0)

upper = BollingerBand(mid, clock, length, num_std, output="upper")
lower = BollingerBand(mid, clock, length, num_std, output="lower")
pct_b = BollingerBand(mid, clock, length, num_std, output="percent_b")
```

## Related Signals

- [`EMA`](ema.md): identical to `BollingerBand(..., output="middle")` without
  tracking variance.
- [`TimeClock`](time-clock.md): typical `clock` input for fixed-interval bands.
