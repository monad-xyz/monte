# AggressorTradeImpulse

Running-mode [impulse](../concepts/signals.md#impulses) Signal that reconstructs
multi-fill aggressor trades by subscribing directly to raw
[`MarketDataUpdate`](../concepts/signal-callbacks.md) events.

- **Subscription:** direct `MarketDataUpdate` events for `instrument` (runs
  before `Feed` applies the update)
- **Impulse:** yes (published output resets during after-packet cleanup while
  the internal open-aggressor accumulator persists across packets for
  multi-packet sweeps)

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `instrument` | `str` | required | Canonical instrument ID |
| `attr` | `str` | required | `"count"`, `"quantity"`, `"signed_quantity"`, `"average_price"`, `"notional"`, `"buy_notional"`, `"sell_notional"`, `"min_price"`, `"max_price"`, `"side"`, or `"aggressor_key"` |

## Aggressor Grouping Key By Venue

- **Coinbase**: `(taker_order_id, side)` (fallback: `(venue_timestamp_ns, side)`)
- **Hyperliquid**: `(tx_hash, taker_user, side)` when `tx_hash` is non-zero
  (fallback: `(venue_timestamp_ns, side)`)
- **Lighter**: `(taker_order_id, side)` (fallback: `(tx_hash, side)` using the
  40-byte Poseidon2 hash, then `(venue_timestamp_ns, side)`)
- **On-chain `TradeOrder` venues (Kuru, Kuru2, Perpl, Crystal, AftermathPerps)**:
  `(transaction_hash, taker, side)` or `(block_number, transaction_index, taker, side)`
- **Binance, Bybit, OKX, Gate, Bitget, Upbit, and other venues**:
  `(venue_timestamp_ns, side)` (falling back to packet/receive `timestamp_ns`
  when `venue_timestamp_ns` is not populated)

## Behavior And Validity

- `count`, `quantity`, `signed_quantity`, `notional`, `buy_notional`, and
  `sell_notional` start valid at `0.0` and reset their published value to `0.0`
  in `on_after_packet`.
- `average_price`, `min_price`, `max_price`, `side`, and `aggressor_key` start
  invalid and reset to invalid in `on_after_packet`.
- `aggressor_key` is emitted as a 16-character lowercase hex string
  (`SignalValue::Text`) so CSV and DataFrame consumers avoid 64-bit integer
  overflow or float64 precision loss.
- On each finite trade fill:
  - If `(aggressor_key, side)` matches the open aggressor, accumulates the fill
    into the running totals (including across packet boundaries).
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
