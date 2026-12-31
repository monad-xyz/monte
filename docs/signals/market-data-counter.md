# MarketDataCounter

Emits a cumulative integer count of market-data packets or updates observed for
one instrument.

- **Feed subscription:** book and trade updates for `instrument`
- **Impulse:** no (though `packets` mode uses after-packet cleanup to reset its
  per-packet flag)

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `instrument` | `str` | required | Canonical instrument ID |
| `mode` | `str` | required | `"packets"` or `"updates"` |

## Behavior And Validity

- Starts valid at `0`.
- A single network packet or on-chain block can bundle multiple book or trade
  updates, so `updates` counts individual source updates while `packets` counts
  the packets that carried them.
- **`updates` mode:** increments on every subscribed source book callback or
  trade callback for `instrument`. A multi-level book batch or snapshot counts
  once.
- **`packets` mode:** increments once per market-data packet that contains at
  least one subscribed source book update or trade callback for `instrument`.
  Uses after-packet cleanup to reset its per-packet flag.
- Synthetic book callbacks (book updates synthesized locally by the Engine,
  such as leading-trade impact; see
  [Market-Data Callbacks](../concepts/signal-callbacks.md#market-data-callbacks))
  are ignored in both modes.

## Python Usage

```python
from monte.signals import Aggregate, MarketDataCounter

packet_count = MarketDataCounter("KURU2.MONUSDC", mode="packets")

# Increase in packet count over a sampled window (pair with EndSampler):
window_packets = Aggregate(packet_count, mode="delta", start_ns=start_ns)
```

## Related Signals

- [`Aggregate`](aggregate.md): `mode="delta"` turns a running
  `MarketDataCounter` into a per-window count.
- [`BlockchainAttr`](blockchain-attr.md): on-chain block and transaction
  metadata.
