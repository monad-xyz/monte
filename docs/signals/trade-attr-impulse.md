# TradeAttrImpulse

Per-trade [impulse](../concepts/signals.md#impulses) Signal that emits one
selected attribute for each trade on an instrument.

- **Feed subscription:** trade updates for `instrument`
- **Impulse:** yes (resets to `0.0` during after-packet cleanup)

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `instrument` | `str` | required | Canonical instrument ID |
| `attr` | `str` | required | `"side"`, `"price"`, `"quantity"`, or `"signed_quantity"` |

## Behavior And Validity

- Starts valid at `0.0`.
- On each trade callback for `instrument`, emits the requested attribute:
  - `side`: direction of the aggressor/taker who crossed the spread—`+1.0` for
    buyer-initiated trades (a taker lifting the resting ask) and `-1.0` for
    seller-initiated trades (a taker hitting the resting bid).
  - `price`: trade execution price.
  - `quantity`: trade base quantity.
  - `signed_quantity`: `side * quantity`.
- Resets to `0.0` during after-packet cleanup after downstream consumers have
  observed the trade value. If a packet contains multiple trades, downstream
  subscribers see each trade callback in order; use
  [`TradePacketAccumulatorImpulse`](trade-packet-accumulator-impulse.md) if you
  want a single packet-level aggregate instead.

## Python Usage

```python
from monte.signals import Hold, TradeAttrImpulse

trade_price = TradeAttrImpulse("COINBASE.MONUSD", attr="price")
trade_qty = TradeAttrImpulse("COINBASE.MONUSD", attr="quantity")
last_trade_price = Hold(input_signal=trade_price, update_signal=trade_qty)
```

## FitSignal

See [Fit Signals](fit-signals.md) for what a `FitSignal` is and how it adds
fitting metadata and a stable feature name.

`TradeAttrImpulse` has no standalone `FitSignal` wrapper, but it drives:

- [`EventWeightedEMATradePriceFitSignal`](fit-signals.md#eventweightedematradepricefitsignal)
- [`VolumeClockedEMATradePriceFitSignal`](fit-signals.md#volumeclockedematradepricefitsignal)
- [`TradeFlowImbalanceFitSignal`](fit-signals.md#tradeflowimbalancefitsignal)

## Related Signals

- [`TradePacketAccumulatorImpulse`](trade-packet-accumulator-impulse.md):
  aggregates all trades within one packet.
- [`AggressorTradeImpulse`](aggressor-trade-impulse.md): combines multi-print
  taker sweeps across fills and packets using venue aggressor keys.
- [`Hold`](hold.md), [`WeightedEMA`](weighted-ema.md),
  [`VolumeClockedEMA`](volume-clocked-ema.md): common consumers of trade
  impulses.
