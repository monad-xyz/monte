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
| `invalid_as_zero` | `bool` | `True` | Treat invalid, missing, non-numeric or non-finite values as zero for all three Signals |

## Behavior And Validity

- Starts valid at `0.0`.
- Evaluates during the pre-reset end-of-packet phase (before impulse Signals
  such as [`TradePacketAccumulatorImpulse`](trade-packet-accumulator-impulse.md)
  reset):
  1. If `reset_signal` is provided and nonzero, the accumulator resets to `0.0`
     (and does not add `input_signal` on that packet).
  2. Otherwise, if `snap_signal` is nonzero, `input_signal` is added to the
     running total.
- By default, an invalid `reset_signal` skips the reset and still allows a snap.
  An invalid `snap_signal` skips the addition. An invalid `input_signal` on a
  snap adds zero. The total stays valid in all three cases.
- With `invalid_as_zero=False`, an invalid required Signal makes the total
  invalid. Before the first addition, the total can recover when the required
  Signals become valid. After the first addition, it requires a reset.
- Overflow requires a reset in either mode. Without a reset signal, a total
  that requires a reset stays invalid for the rest of the run.

For example, if the same Signal supplies both input and snap, the sequence
`10`, invalid, `5` produces `10`, `10`, `15` by default. With
`invalid_as_zero=False`, it produces `10`, invalid, invalid.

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
