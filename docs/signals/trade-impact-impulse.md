# `TradeImpactImpulse`

Packet-local non-linear trade impact impulse.

## Parameters

| Parameter | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `instrument` | `str` | Yes | — | Feed instrument to observe. |
| `metric` | `str` | No | `"signed_power_notional"` | `"signed_power_notional"` (`sign(side) * (price * size)^power`) or `"impact_bps"` (`((price - pre_mid) / pre_mid * 10000) * (price * size)^power`). |
| `power` | `float` | No | `0.5` | Finite, non-negative exponent applied to trade notional (`0.5` = concave sqrt-notional, `1.5` = sweep-amplified, `0.0` = unweighted). |

## Behavior

- Sums per-trade contributions across trades in a packet and resets to `0.0` (valid) in `on_after_packet` so it composes cleanly with `Accumulator` + `TimeClock` + `EMA`.
- If the packet sum overflows, the signal stays invalid until packet cleanup resets it to a valid zero.
- In `"impact_bps"` mode, tracks `pre_mid` from non-synthetic book updates so leading-trade venues still measure trade displacement relative to the pre-trade book midpoint. For a linked fill, the book change takes effect in the reference midpoint only after scoring that fill.

## Python Usage

```python
from monte.signals import Accumulator, Constant, EMA, PreviousPacket, TimeClock, TradeImpactImpulse

clock = TimeClock(0.05)
imp = TradeImpactImpulse("HYPERLIQUID.HYPEUSDCP", metric="signed_power_notional", power=0.5)
bucket = Accumulator(input_signal=imp, snap_signal=Constant(1.0), reset_signal=clock)
flow_500ms = EMA(input=PreviousPacket(bucket), clock=clock, length=Constant(19.99))
```

`PreviousPacket(bucket)` holds the completed bucket while the clock resets the accumulator. This lets the EMA sample once per tick without sampling the reset zero a second time.
