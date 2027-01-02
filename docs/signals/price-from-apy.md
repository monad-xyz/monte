# PriceFromApy

Converts a yearly yield into the price of a Pendle Principal Token (`PT`) or
Yield Token (`YT`).

Makers on Pendle's limit order book quote a yield, so Monte's
[`PENDLELOB`](../venues/market-data/pendle-lob.md) book is in yield too. To value
a `PT` or `YT` position, or to compare the book with a market quoted in prices,
you need the price at that yield today.

- **Feed subscription:** inferred from `input` (plus `now_ns` updates)
- **Impulse:** no (recomputes during after-packet cleanup when `input` changes,
  so an impulse input invalidates it after the packet)

## Example

`PT` pays 1 at maturity. With half a year left and a yield of 21% a year, it is
worth `1.21 ^ -0.5 = 0.909`, and `YT` the remaining `0.091`. If the yield stays at
21%, `PT` still rises toward 1 as maturity nears: with a quarter of a year left
it is worth 0.953.

```python
from monte.signals import Microprice, PriceFromApy

BOOK = "PENDLELOB.1.USDAT_14JAN2027_4CCF6D"
EXPIRY_S = 1_799_884_800  # 2027-01-14T00:00:00Z

rate = Microprice(BOOK, exclude_own_orders=True)
pt_price = PriceFromApy(rate, expiry_s=EXPIRY_S)
yt_price = PriceFromApy(rate, expiry_s=EXPIRY_S, is_yt_price=True)
```

**Sides swap for `PT`.** A high yield is a low `PT` price, so the best price at
which you can sell `PT` comes from the book's **ask**:

```python
from monte.signals import BookField

pt_bid = PriceFromApy(BookField(BOOK, "ask", "price", 0), expiry_s=EXPIRY_S)
```

`YT` keeps its sides: a high yield is a high `YT` price.

## Parameters

| Parameter | Type | Default | Description |
| --- | --- | --- | --- |
| `input` | Signal | *(required)* | Yearly yield as a fraction: `0.05` is 5%. |
| `expiry_s` | integer | *(required)* | Maturity as a UNIX timestamp in seconds. |
| `is_yt_price` | bool | `false` | Return the `YT` price instead of the `PT` price. |

## Formula

With `T = (expiry_ns - now_ns) / (365 * 86_400 * 1e9)`, the 365-day years that
Pendle's contracts use:

```text
pt_price = (1 + input) ^ -T
yt_price = 1 - pt_price
```

Prices are in the market's `accountingAsset`.

## Behavior And Validity

- Recomputes whenever `now_ns` advances, whenever `input` updates or changes
  validity, and during after-packet cleanup if `input` changes.
- Invalid while `input` is invalid, before the first clock time, and from
  maturity on.
- Invalid when the price is not strictly between 0 and 1, so for a yield of zero
  or less.

## Related Signals

- [`ImpliedApy`](implied-apy.md): the inverse, from a `PT` or `YT` price to an
  APY.
- [`TimeToExpiry`](time-to-expiry.md): remaining time to maturity.
- [`RealizedApy`](realized-apy.md): what the underlying asset actually earned.
