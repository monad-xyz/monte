"""Write the synthetic Pyth Pro segments under tests/fixtures/market_data/.

These segments stand in for recorded Pyth Pro data, which may not be
redistributed without Pyth's sign-off. Every price, timestamp, and count in
them is synthetic; only the archive layout, the record schema
(`crates/market_data/schemas/pyth_market_event.avsc`), the segment header,
and the shape of the feed follow the recorder.

Two feeds on `fixed_rate@200ms`, one row per feed per 200 ms channel tick,
over 90 seconds around the US equity close (2026-11-23 21:00 UTC, 16:00 in
New York), split at the 21:00 segment boundary as the recorder would:

- `Metal.XAU/USD` (346), gold-like: a latent price walks at gold's typical
  volatility; publishers move the aggregate on most ticks, so most ticks are
  fresh and the rest carry the last price forward. Bid and ask sit a few
  tens of cents around it. At 21:00 it closes, as for a daily break (real
  gold's starts at 17:00 New York, 22:00 UTC in winter; the fixture puts it
  at the equity close to keep the window short): the session turns `closed`
  and every tick from then on carries the last price forward, as Pyth sends
  a closed market, with `updateMarketSession` still `regular`.
- `Equity.US.SPY/USD` (1398), equity-like: fresh on most ticks until the
  close, then `postMarket` with fewer publishers, a wider spread, and the
  price carried forward on most ticks. One fresh quote just before the close
  is crossed (bid above ask), so the book empties until the next fresh one.

Run it from the repository root to rewrite the segments, then rerun
`tests/test_pyth_signal_sampling.py` and review its fixture diffs:

    python3 tests/fixtures/market_data/pyth/generate_synthetic.py
"""

from __future__ import annotations

import json
import math
import random
from dataclasses import dataclass
from pathlib import Path

import fastavro

ROOT = Path(__file__).resolve().parent
SCHEMA = fastavro.parse_schema(
    json.loads(
        (ROOT.parents[3] / "crates/market_data/schemas/pyth_market_event.avsc").read_text()
    )
)
CHANNEL = "fixed_rate@200ms"
TICK_NS = 200_000_000
WINDOW_NS = 900 * 1_000_000_000
START_NS = 1795467540000000000  # 2026-11-23T20:59:00Z
CLOSE_NS = 1795467600000000000  # 2026-11-23T21:00:00Z, a segment boundary
END_NS = 1795467630000000000  # 2026-11-23T21:00:30Z
YEAR_NS = 365.25 * 86_400 * 1e9


@dataclass
class Feed:
    pyth_lazer_id: int
    instrument: str
    symbol: str
    name: str
    description: str
    asset_type: str
    exponent: int
    min_channel: str
    min_publishers: int
    price: float
    volatility: float
    half_spread: float
    confidence: float
    publishers: tuple[int, int]
    fresh_probability: float
    seed: int
    close_ns: int | None = None
    closed_session: str = "closed"
    closed_fresh_probability: float = 0.0
    crossed_ns: int | None = None


FEEDS = [
    Feed(
        pyth_lazer_id=346,
        instrument="PYTH.METAL.XAUUSD",
        symbol="Metal.XAU/USD",
        name="XAUUSD",
        description="GOLD / US DOLLAR",
        asset_type="metal",
        exponent=-3,
        min_channel="fixed_rate@200ms",
        min_publishers=3,
        price=2648.70,
        volatility=0.16,
        half_spread=0.18,
        confidence=0.25,
        publishers=(9, 13),
        fresh_probability=0.7,
        seed=11,
        close_ns=CLOSE_NS,
    ),
    Feed(
        pyth_lazer_id=1398,
        instrument="PYTH.EQUITY.US.SPYUSD",
        symbol="Equity.US.SPY/USD",
        name="SPY",
        description="SPY / US DOLLAR",
        asset_type="equity",
        exponent=-5,
        min_channel="fixed_rate@50ms",
        min_publishers=1,
        price=684.12,
        volatility=0.18,
        half_spread=0.01,
        confidence=0.02,
        publishers=(4, 7),
        fresh_probability=0.85,
        seed=12,
        close_ns=CLOSE_NS,
        closed_session="postMarket",
        closed_fresh_probability=0.25,
        crossed_ns=CLOSE_NS - 3 * TICK_NS,
    ),
]


def definition(feed: Feed) -> dict:
    """The `market_definition` the recorder writes, minus the schedule."""
    return {
        "schema_version": 1,
        "instrument": feed.instrument,
        "pyth_lazer_id": feed.pyth_lazer_id,
        "symbol": feed.symbol,
        "name": feed.name,
        "description": feed.description,
        "asset_type": feed.asset_type,
        "instrument_type": "spot",
        "exponent": feed.exponent,
        "quote_currency": "USD",
        "min_channel": feed.min_channel,
        "channel": CHANNEL,
        "min_publishers": feed.min_publishers,
        "schedule": None,
    }


def mantissa(value: float, exponent: int) -> int:
    return round(value / 10.0**exponent)


def build(feed: Feed) -> list[dict]:
    rng = random.Random(feed.seed)
    step_sigma = feed.price * feed.volatility * math.sqrt(TICK_NS / YEAR_NS)
    fair = feed.price
    feed_ns = None
    quote: tuple[int, int, int, int, int] | None = None
    feed_session = "regular"
    rows = []
    for index, tick_ns in enumerate(range(START_NS, END_NS, TICK_NS)):
        fair += rng.gauss(0.0, step_sigma)
        closed = feed.close_ns is not None and tick_ns >= feed.close_ns
        session = feed.closed_session if closed else "regular"
        fresh_probability = (
            feed.closed_fresh_probability if closed else feed.fresh_probability
        )
        if quote is None or rng.random() < fresh_probability:
            half_spread = feed.half_spread * (3.0 if closed else 1.0)
            half_spread *= rng.uniform(0.8, 1.4)
            bid = fair - half_spread
            ask = fair + half_spread
            if tick_ns == feed.crossed_ns:
                bid, ask = ask + 0.01, bid + 0.01
            low, high = feed.publishers
            if closed:
                low, high = max(1, low - 3), max(1, high - 3)
            quote = (
                mantissa(fair, feed.exponent),
                mantissa(bid, feed.exponent),
                mantissa(ask, feed.exponent),
                mantissa(feed.confidence * rng.uniform(0.7, 1.5), feed.exponent),
                rng.randint(low, high),
            )
            feed_ns = tick_ns - rng.randrange(5_000_000, 150_000_000, 1_000)
            feed_session = session
        price, bid, ask, confidence, publishers = quote
        rows.append(
            {
                "eventType": "Quote",
                "sequenceNumber": index * len(FEEDS) + FEEDS.index(feed),
                "tsUpdateNs": tick_ns,
                "tsFeedNs": feed_ns,
                "tsLocalRecvNs": tick_ns + rng.randrange(20_000_000, 60_000_000, 1_000),
                "priceFeedId": feed.pyth_lazer_id,
                "symbol": feed.symbol,
                "channel": CHANNEL,
                "exponent": feed.exponent,
                "price": price,
                "bestBidPrice": bid,
                "bestAskPrice": ask,
                "confidence": confidence,
                "publisherCount": publishers,
                "marketSession": session,
                "updateMarketSession": feed_session,
            }
        )
    return rows


def metadata(feed: Feed, start: int, stop: int) -> dict[str, str]:
    # The recorder writes the window into every segment header, as here.
    return {
        "dataset_kind": "events",
        "exchange": "pyth",
        "pyth_lazer_id": str(feed.pyth_lazer_id),
        "channel": CHANNEL,
        "market_symbol": feed.instrument.split(".", 1)[1],
        "market_definition": json.dumps(definition(feed), separators=(",", ":")),
        "schema_version": "v1",
        "window_start_ns": str(start),
        "window_end_ns": str(stop),
    }


def main() -> None:
    market_data_root = ROOT.parent
    for feed in FEEDS:
        rows = build(feed)
        # One segment per 15-minute window, named by its start and its window
        # cutoff (or run end), as the recorder names finalized segments.
        windows: dict[int, list[dict]] = {}
        for row in rows:
            windows.setdefault(row["tsUpdateNs"] // WINDOW_NS, []).append(row)
        for window, records in windows.items():
            start = records[0]["tsUpdateNs"]
            stop = min((window + 1) * WINDOW_NS, END_NS)
            path = (
                market_data_root
                / f"pyth/events/{feed.pyth_lazer_id}/2026/11/23/{start}_{stop}.avro"
            )
            path.parent.mkdir(parents=True, exist_ok=True)
            with path.open("wb") as output:
                fastavro.writer(
                    output,
                    SCHEMA,
                    records,
                    codec="null",
                    metadata=metadata(feed, start, stop),
                    # Fixed, so rerunning rewrites the same bytes.
                    sync_marker=b"synthetic-pyth!!",
                )
            print(f"{path.relative_to(market_data_root)}: {len(records)} records")


if __name__ == "__main__":
    main()
