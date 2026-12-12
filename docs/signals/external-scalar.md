# ExternalScalar

Exposes a keyed numeric scalar published on an instrument's market-data feed.

- **Feed subscription:** scalar updates for `instrument`
- **Impulse:** no

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `instrument` | `str` | required | Canonical instrument ID (for example, `EXT_MODEL.MONUSDC` or an existing venue instrument) |
| `key` | `str` | required | Non-empty scalar key name |

## Behavior And Validity

- Subscribes to scalar updates (`ScalarUpdate`) for `instrument` and tracks the
  latest value stored under `key`. Updates for other keys on the same
  instrument do not change this Signal's output.
- Emits a numeric value (`Number`) when the feed holds a finite value for
  `key`.
- Works both on scalar-only feeds (instruments that publish no order book) and
  on feeds that publish book updates, trades, and scalar updates together.
- Starts invalid until the first valid `ScalarUpdate` for `key` arrives.
- **Invalid when:**
  - no valid update for `key` has arrived yet;
  - a `ScalarUpdate` for `key` carries no value (`null` / omitted `value`) or a
    non-finite floating-point value; or
  - the underlying feed is marked stale or gapped in live mode.
- Standard downstream Signals ([`Expression`](expression.md), [`EMA`](ema.md),
  [`LinearCombination`](linear-combination.md), [`Cond`](cond.md)) observe its
  validity automatically.

## Python Usage

```python
from monte.signals import Cond, Expression, ExternalScalar, Invalid, Midpoint

fair = ExternalScalar("EXT_MODEL.MONUSDC", key="fair_value")
confidence = ExternalScalar("EXT_MODEL.MONUSDC", key="confidence")
mid = Midpoint("KURU2.MONUSDC")

edge = fair - mid
gated_fair = Cond(Expression("s0 >= 0.5", [confidence]), fair, Invalid())
```

## Publishing And Archiving

External publishers can publish `Scalar` updates on NATS using the standard
live envelope format (see [Live deployment design](../architecture/live-deployment-design.md#envelope)),
archive them to `MARKET_DATA_ROOT/external/` with `envelope_archiver`, and
replay them identically in `signal_sampling`, `strategy_simulation`, and
`feed_replay`.

When replaying an instrument archived under `MARKET_DATA_ROOT/external/` on a
built-in venue prefix (for example, `BINANCE.BTCUSDT` on channel `bbo`) or on
one of multiple external channels, select the archive explicitly in
`feed_settings`:

```json
{
  "feed_settings": {
    "BINANCE.BTCUSDT": {
      "archive_source": "external",
      "archive_channel": "bbo"
    }
  }
}
```

Setting `archive_channel` implies `archive_source: "external"` when
`archive_source` is omitted; `archive_source: "native"` forces built-in venue
replay and cannot be combined with `archive_channel`.

## Related Signals

- [`BlockchainAttr`](blockchain-attr.md): exposes on-chain metadata carried by a
  feed.
- [`MarketDataCounter`](market-data-counter.md): counts packets or updates for
  an instrument.
- [`Cond`](cond.md): gates a Signal on validity or regime conditions.
- [`Expression`](expression.md): combines `ExternalScalar` with book or trade
  Signals.
