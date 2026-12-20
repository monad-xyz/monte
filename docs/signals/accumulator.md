# Accumulator

Maintains a rolling numeric sum that snapshots `input_signal` at the pre-reset
end-of-packet boundary whenever `snap_signal` is nonzero, with an optional
`reset_signal`.

- **Dependencies:** `input_signal`, `snap_signal`, and optionally `reset_signal`
- **Impulse:** no

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `input_signal` | `Signal` | required | Numeric Signal to add on each snap |
| `snap_signal` | `Signal` | required | Numeric Signal; nonzero triggers adding `input_signal` |
| `reset_signal` | `Signal \| None` | `None` | Optional numeric Signal; nonzero resets the sum to `0.0` |
| `invalid_as_zero` | `bool` | `True` | Count an invalid, missing, non-numeric or non-finite `input_signal` as zero on a snap |

## Behavior And Validity

- Starts valid at `0.0`.
- Evaluates during the pre-reset end-of-packet phase (before impulse Signals
  such as [`TradePacketAccumulatorImpulse`](trade-packet-accumulator-impulse.md)
  reset):
  1. If `reset_signal` is provided and nonzero, the accumulator resets to `0.0`
     (and does not add `input_signal` on that packet).
  2. Otherwise, if `snap_signal` is nonzero, `input_signal` is added to the
     running total.
- By default, an invalid input on a snap adds zero and the total stays valid.
  For example, snapping `10`, an invalid input, then `5` produces `10`, `10`, `15`.
  With `invalid_as_zero=False`, the same sequence produces `10`, invalid, invalid.
  Between snaps, input validity has no effect.
- An invalid reset signal or an invalid snap signal when no reset fires makes
  the total invalid in either mode. Before the first addition, the total can
  recover when the required signals become valid. A snap that adds zero counts
  as an addition.
- After the first addition, an invalidated total stays invalid until a reset.
  Overflow always requires a reset. Without a reset signal, the total then
  stays invalid for the rest of the run.

## Python Usage

```python
from monte.signals import Accumulator, TradePacketAccumulatorImpulse

packet_qty = TradePacketAccumulatorImpulse("COINBASE.MONUSD", attr="quantity")
cumulative_qty = Accumulator(input_signal=packet_qty, snap_signal=packet_qty)
```

## FitSignal

See [Fit Signals](fit-signals.md) for what a `FitSignal` is and how it adds
fitting metadata and a stable feature name.

- [`CumulativeTradeVolumeFitSignal`](fit-signals.md#cumulativetradevolumefitsignal):
  `zero_centered` recipe composing `TradePacketAccumulatorImpulse` with
  `Accumulator`.

## Related Signals

- [`Aggregate`](aggregate.md): run-wide `sum`, `delta`, `min`, `max`, `mean`,
  `first`, `last`, or `count` from an optional `start_ns` (never resets).
- [`TradePacketAccumulatorImpulse`](trade-packet-accumulator-impulse.md):
  packet-local trade totals commonly fed into `Accumulator`.
