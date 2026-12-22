"""An instrument's book each second, and the price a position closes at.

The venue samples `LEVELS` price levels a side. A position closes by walking
them: it takes each level's quantity in turn, and whatever is left past the
last level sampled fills at that level's price, which understates the cost of
a position larger than the visible book.
"""

from __future__ import annotations

from bisect import bisect_right
import csv
import io

LEVELS = 20

Level = tuple[float, float]
Book = tuple[int, list[Level], list[Level]]


def parse_books(text: str) -> list[Book]:
    """Rows of `timestamp, ..., then bid price, bid quantity, ask price, ask quantity a level`."""
    books: list[Book] = []
    for row in list(csv.reader(io.StringIO(text)))[1:]:
        cells = row[-4 * LEVELS :]
        bids: list[Level] = []
        asks: list[Level] = []
        for level in range(LEVELS):
            bid_price, bid_quantity, ask_price, ask_quantity = cells[4 * level : 4 * level + 4]
            for side, price, quantity in ((bids, bid_price, bid_quantity), (asks, ask_price, ask_quantity)):
                # A level the book does not have is empty.
                if price and quantity and float(quantity) > 0:
                    side.append((float(price), float(quantity)))
        if bids and asks:
            books.append((int(row[0]), bids, asks))
    return books


def book_at(books: list[Book], at_ns: int) -> Book:
    """The last book at or before `at_ns`, or the first one if none is."""
    return books[max(0, bisect_right(books, at_ns, key=lambda book: book[0]) - 1)]


def close_price(book: Book, position: float) -> float:
    """The average price `position` closes at: a long sells into bids, a short buys asks."""
    levels = book[1] if position > 0 else book[2]
    left = abs(position)
    if left <= 0:
        return levels[0][0]
    value = 0.0
    for price, quantity in levels:
        take = min(left, quantity)
        value += take * price
        left -= take
        if left <= 1e-12:
            break
    else:
        value += left * levels[-1][0]
    return value / abs(position)
