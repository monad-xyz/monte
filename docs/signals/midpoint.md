# Midpoint

Best bid/ask midpoint for a single instrument:

```text
(best_bid_price + best_ask_price) / 2
```

Because `Midpoint` looks only at the two top prices, it ignores top-of-book
size imbalance, wide spreads, and tiny dust orders sitting at the touch. When
those matter, prefer [`Microprice`](microprice.md) for top-of-book size
imbalance,
[`SpreadFilteredMidpointFitSignal`](fit-signals.md#spreadfilteredmidpointfitsignal)
to gate out wide spreads, or [`PriceForNotional`](price-for-notional.md) /
[`PriceForSize`](price-for-size.md) to walk past tiny top-of-book orders.

- **Feed subscription:** book updates for `instrument`
- **Impulse:** no

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `instrument` | `str` | required | Canonical instrument ID |

## Behavior And Validity

- Starts invalid until the first book update for `instrument`.
- Updates on every book update for `instrument`.
- **Invalid when:** either side of the book is missing, or the book is crossed
  (`best_bid_price > best_ask_price`).
- A locked book (`best_bid_price == best_ask_price`) is valid and emits the
  shared price.

## Python Usage

```python
from monte.signals import Midpoint

mid = Midpoint("KURU2.MONUSDC")
```

## FitSignal

See [Fit Signals](fit-signals.md) for what a `FitSignal` is and how it adds
fitting metadata and a stable feature name.

- [`MidpointFitSignal`](fit-signals.md#midpointfitsignal): direct
  `price_centered` wrapper around `Midpoint`.
- [`SpreadFilteredMidpointFitSignal`](fit-signals.md#spreadfilteredmidpointfitsignal):
  gates `Midpoint` with a maximum relative spread using [`BookField`](book-field.md),
  [`Expression`](expression.md), [`Cond`](cond.md), and [`Invalid`](invalid.md).

## Related Signals

- [`Microprice`](microprice.md): best-level quantity-weighted midpoint.
- [`PriceForNotional`](price-for-notional.md), [`PriceForSize`](price-for-size.md):
  size-aware book prices.
- [`BookField`](book-field.md): individual bid/ask price or quantity levels.
