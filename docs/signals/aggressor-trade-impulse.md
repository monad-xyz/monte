# AggressorTradeImpulse

Running-mode [impulse](../concepts/signals.md#impulses) Signal that reconstructs
multi-fill aggressor trades by subscribing directly to raw
[`MarketDataUpdate`](../concepts/signal-callbacks.md) events.

- **Subscription:** direct `MarketDataUpdate` events for `instrument` (runs
  before `Feed` applies the update)
- **Impulse:** running mode (accumulates fills while the aggressor key matches,
  resets immediately when a new aggressor arrives)

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `instrument` | `str` | required | Canonical instrument ID |
| `attr` | `str` | required | `"count"`, `"quantity"`, `"signed_quantity"`, `"average_price"`, `"notional"`, `"buy_notional"`, `"sell_notional"`, `"min_price"`, `"max_price"`, `"side"`, or `"aggressor_key"` |

## Aggressor Grouping Key By Venue

- **Coinbase**: `(taker_order_id, side)` (fallback: `(venue_timestamp_ns, side)`)
- **Hyperliquid**: `(tx_hash, taker_user, side)` (fallback: `(venue_timestamp_ns, side)`)
- **Lighter**: `(taker_order_id, side)` (fallback: `(tx_hash, side)`, then `(venue_timestamp_ns, side)`)
- **Binance, Bybit, OKX, Gate, Bitget, Upbit, and other venues**: `(venue_timestamp_ns, side)`

## Behavior And Validity

- Starts **invalid** before the first trade for `instrument`.
- On each trade fill:
  - If `(aggressor_key, side)` matches the open aggressor, accumulates the fill
    into the running totals (`count`, `quantity`, `signed_quantity`,
    `notional`, `buy_notional`, `sell_notional`, `average_price`, `min_price`,
    `max_price`).
  - Otherwise, resets the running totals to the new fill.
- Marks the Signal dirty on every trade fill so `ImpulseSampler` captures every
  step. When sampling multiple sibling `AggressorTradeImpulse` attributes
  together (e.g. `notional` and `aggressor_key`), `signal_sampling` updates all
  subscribed Signals before writing the sampled row, so `aggressor_key` ties
  running rows from the same aggressor together cleanly.

## Python Usage

```python
from monte.signal_sampling import ImpulseSampler
from monte.signals import AggressorTradeImpulse

agg_notional = AggressorTradeImpulse("COINBASE.MONUSD", attr="notional")
agg_key = AggressorTradeImpulse("COINBASE.MONUSD", attr="aggressor_key")
agg_fills = AggressorTradeImpulse("COINBASE.MONUSD", attr="count")

sampler = ImpulseSampler(agg_notional)
```

## Related Signals

- [`TradePacketAccumulatorImpulse`](trade-packet-accumulator-impulse.md):
  aggregates trades within a single market-data packet.
- [`TradeAttrImpulse`](trade-attr-impulse.md): emits each individual trade
  separately.
