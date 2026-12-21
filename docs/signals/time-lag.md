# `TimeLag`

Event-time lagged value of another numeric Signal.

## Parameters

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `input` | `Signal` | Yes | Numeric Signal whose step-function trajectory is lagged. |
| `lag_seconds` | `float` | Yes | Finite duration in seconds. After rounding to the nearest nanosecond, the duration must be at least 1 ns and fit in a `u64`. |

## Behavior

- Tracks `(now_ns, value)` transitions of `input` in a bounded ring buffer, coalescing multiple updates at the same timestamp to the latest value, including after-packet updates. An impulse reset therefore replaces its packet value at the same timestamp.
- Emits the latest recorded sample of `input` with timestamp `<= now_ns - lag_ns`.
- Subscribes to `now_ns` changes (`on_now_changed`), so its output advances strictly by event time even during quiet intervals between `input` updates.
- An initially valid input starts its history at the first event.
- Invalid until at least `lag_seconds` have elapsed since the first sample, or when the lagged sample itself was invalid or non-finite.

## Python Usage

```python
from monte.signals import Expression, Midpoint, TimeLag

mid = Midpoint("HYPERLIQUID.HYPEUSDCP")
mid_1s_ago = TimeLag(mid, lag_seconds=1.0)
ret_1s_bps = Expression("10000.0 * (s0 - s1) / s1", [mid, mid_1s_ago])
```
