# TradePacketAccumulatorImpulse

Packet-local [impulse](../concepts/signals.md#impulses) Signal that aggregates
all trades for an instrument within a single market-data packet.

When a single market-data packet or on-chain block carries multiple trades,
[`TradeAttrImpulse`](trade-attr-impulse.md) overwrites its value on each trade
so end-of-packet consumers (such as [`Accumulator`](accumulator.md) or
`EOPSignalSampler`) only see the last print. `TradePacketAccumulatorImpulse`
sums every trade inside the packet so nothing is dropped at the packet boundary.

- **Feed subscription:** trade updates for `instrument`
- **Impulse:** yes (resets during after-packet cleanup)

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `instrument` | `str` | required | Canonical instrument ID |
| `attr` | `str` | required | `"count"`, `"quantity"`, `"signed_quantity"`, `"average_price"`, `"notional"`, `"buy_notional"`, `"sell_notional"`, `"min_price"`, or `"max_price"` |

## Behavior And Validity

Aggregates every trade for `instrument` observed within the current packet:

- `count`: number of trades in the packet.
- `quantity`: total base quantity traded.
- `signed_quantity`: sum of `side * quantity`, where `side` is the
  aggressor/taker direction (`+1` for buyer-initiated trades lifting the ask,
  `-1` for seller-initiated trades hitting the bid).
- `average_price`: quantity-weighted average trade price in the packet.
- `notional`: sum of `price * quantity` across all trades in the packet.
- `buy_notional`: sum of `price * quantity` over buyer-initiated (taker-buy)
  trades.
- `sell_notional`: sum of `price * quantity` over seller-initiated (taker-sell)
  trades.
- `min_price`, `max_price`: minimum and maximum trade price in the packet.

**Reset and validity:**

- `min_price` and `max_price` are **invalid** before a packet's first trade and
  after after-packet cleanup, because a packet without a trade has no price
  range.
- Every other `attr` starts valid at `0.0` and resets to `0.0` during
  after-packet cleanup.

## Python Usage

```python
from monte.signals import Accumulator, TradePacketAccumulatorImpulse

packet_qty = TradePacketAccumulatorImpulse("COINBASE.MONUSD", attr="quantity")
cumulative_qty = Accumulator(input_signal=packet_qty, snap_signal=packet_qty)
```

## FitSignal

See [Fit Signals](fit-signals.md) for what a `FitSignal` is and how it adds
fitting metadata and a stable feature name.

`TradePacketAccumulatorImpulse` has no standalone `FitSignal` wrapper, but it
drives:

- [`CumulativeTradeVolumeFitSignal`](fit-signals.md#cumulativetradevolumefitsignal)

## Related Signals

- [`TradeAttrImpulse`](trade-attr-impulse.md): emits each individual trade
  separately instead of aggregating per packet.
- [`AggressorTradeImpulse`](aggressor-trade-impulse.md): groups multi-print
  taker sweeps by aggressor identity rather than stopping at packet boundaries.
- [`Accumulator`](accumulator.md): accumulates packet-local values across
  packets.
- [`Aggregate`](aggregate.md): computes run-wide statistics over a window.
