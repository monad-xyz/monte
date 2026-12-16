# PassiveOFIImpulse

Packet-local [impulse](../concepts/signals.md#impulses) Signal that measures
near-touch (close to the best bid and ask) passive order-flow imbalance (net
additions minus cancellations on bids vs. asks within a price band in basis
points, `1 bps = 0.01%`, or top-N book levels).

Positive values reflect upward buying pressure (new bids added or resting asks
pulled), and negative values reflect downward selling pressure (bids pulled or
new asks added). Setting `passive_only=true` subtracts same-packet trades so
voluntary maker cancellations are isolated from aggressive fills instead of
double-counting trade flow. Splitting `component` into `queue_*` vs.
`reprice_*` separates pre-move queue pulling at existing levels from post-move
level shifts, while `decay_bps` emphasizes levels near the touch and
`power < 1` dampens large outlier order changes.

- **Feed subscription:** book and trade updates for `instrument`
- **Impulse:** yes (resets to `0.0` during after-packet cleanup)

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `instrument` | `str` | required | Canonical instrument ID |
| `band_bps` | `float` | `15` | `> 0`; price band in basis points from the best bid/ask (ignored when `levels` is set) |
| `unit` | `str` | `"notional"` | `"notional"`, `"base"`, or `"normalized"` |
| `component` | `str` | `"net"` | `"net"`, `"add"`, `"cancel"`, `"queue_add"`, `"queue_cancel"`, `"reprice_add"`, or `"reprice_cancel"` |
| `passive_only` | `bool` | `true` | When `true`, subtracts same-packet trade quantities from near-touch book decreases |
| `decay_bps` | `float \| None` | `None` | Optional `> 0`; exponential distance decay `exp(-dist_bps / decay_bps)` from the inside level (band mode) |
| `levels` | `int \| None` | `None` | Optional `>= 1`; restricts tracking to the top `levels` price levels on each side instead of `band_bps` |
| `power` | `float` | `1.0` | `>= 0`; concave/event exponent applied to each level's unsigned delta (`0` counts events, `0.5` is square-root dampening, `1.0` is linear) |

## Behavior And Validity

Snapshots the visible order book inside `band_bps` of the best bid/ask (or the
top `levels` levels on each side when `levels` is set) at the start of each
packet and compares it against the end-of-packet book:

- Bid quantity increases and ask quantity decreases contribute positively; bid
  quantity decreases and ask quantity increases contribute negatively.
- When `passive_only` is `true`, quantities matched by trades in the same packet
  are attributed to aggressive fills rather than passive cancellations.
- `component` selects either the signed total (`"net"`), all passive additions
  (`"add"`), all passive cancellations (`"cancel"`), or the 4-way
  queue-vs.-reprice decomposition:
  - `"queue_add"` / `"queue_cancel"`: quantity changes at price levels that
    already existed on that side at the start of the packet.
  - `"reprice_add"` / `"reprice_cancel"`: quantity appearing at newly quoted
    price levels or disappearing from levels that were completely pulled.
- `unit="notional"` weights each level's delta by its price (quote currency
  value, `price * Δqty`), `unit="base"` uses base quantity, and
  `unit="normalized"` divides by the packet's starting visible depth inside the
  scope.
- `power` transforms each level's unsigned contribution as `x^power` before
  applying sign (`power=0` yields a signed count of active levels; `power=0.5`
  dampens large outlier order changes).

**Reset and validity:**

- Invalid until the first valid book snapshot is observed (seeding the baseline
  book without emitting a spurious delta), and invalid across feed resets or
  empty/crossed books.
- Otherwise emits the packet's passive OFI delta and resets to `0.0` during
  after-packet cleanup.

## Python Usage

```python
from monte.signals import PassiveOFIImpulse

ofi = PassiveOFIImpulse(
    "BINANCE_PERP.ETHUSDT",
    levels=1,
    unit="notional",
    component="queue_cancel",
    power=0.5,
)
```

## FitSignal

See [Fit Signals](fit-signals.md) for what a `FitSignal` is and how it adds
fitting metadata and a stable feature name.

`PassiveOFIImpulse` has no built-in `FitSignal` wrapper yet.

## Related Signals

- [`BookField`](book-field.md): exposes individual aggregate book level prices
  and quantities.
- [`TradePacketAccumulatorImpulse`](trade-packet-accumulator-impulse.md):
  measures aggressive trade flow per packet.
- [`EMA`](ema.md): smooths impulse streams across packets.
