"""Find the recorded segments the synthetic generator rewrites, and group
them by risk asset and time so that every segment of one asset over one
window follows one fair price."""

from __future__ import annotations

import json
import re
from dataclasses import dataclass, field
from pathlib import Path

import fastavro

SYNTHETIC = Path(__file__).resolve().parent
MARKET_DATA = SYNTHETIC.parent / "market_data"

# The venues whose recordings are replaced with synthetic data.
SYNTHETIC_VENUES = ("binance", "bybit", "okx", "coinbase", "kraken", "hyperliquid", "lighter")
# Recordings that stay real, and so anchor any window they share: on-chain
# venues, whose data is public, first.
REAL_VENUES = ("kuru", "kuru2", "hellotrade")
REAL_ANCHORS = ("KURU2", "KURU1", "HELLOTRADE")
# Among synthetic instruments, the one that anchors a window with no real
# one: the most liquid first. Each entry is a venue and whether it is a perp.
SYNTHETIC_ANCHOR_ORDER = (
    ("BINANCE", True),
    ("BYBIT", True),
    ("OKX", True),
    ("BINANCE", False),
    ("BYBIT", False),
    ("OKX", False),
    ("COINBASE", False),
    ("KRAKEN", False),
    ("HYPERLIQUID", True),
    ("LIGHTER", True),
)
# How far behind price discovery each venue's prices move, in nanoseconds.
# Invented but plausible: the large perp venues lead, and an on-chain book
# follows them by about a second.
VENUE_LAG_NS = {
    "BINANCE": 0,
    "BYBIT": 20_000_000,
    "OKX": 40_000_000,
    "COINBASE": 60_000_000,
    "KRAKEN": 80_000_000,
    "LIGHTER": 120_000_000,
    "HYPERLIQUID": 250_000_000,
    "KURU1": 1_000_000_000,
    "KURU2": 1_000_000_000,
    # Retained for MON_1782204300 in params.json (whose anchor was PERPL.MONAUSDP).
    "PERPL": 1_000_000_000,
    "HELLOTRADE": 1_000_000_000,
}
# Venues whose archived trade side is the resting order's, not the taker's
# (see `crates/market_data/src/coinbase.rs`).
MAKER_SIDE_VENUES = {"COINBASE"}
QUOTES = ("USDT", "USDC", "AUSD", "USD")
# Segments this close in time share a group: back-to-back windows of one
# recording are one stretch of market.
JOIN_GAP_NS = 10_000_000_000


@dataclass
class SegmentFile:
    path: Path
    instrument: str
    start_ns: int
    end_ns: int

    @property
    def rel(self) -> str:
        return str(self.path.relative_to(MARKET_DATA))

    @property
    def synthetic(self) -> bool:
        return self.rel.split("/")[0] in SYNTHETIC_VENUES


@dataclass
class Group:
    """Every segment of one risk asset over one stretch of time."""

    asset: str
    segments: list[SegmentFile] = field(default_factory=list)

    @property
    def start_ns(self) -> int:
        return min(s.start_ns for s in self.segments)

    @property
    def end_ns(self) -> int:
        return max(s.end_ns for s in self.segments)

    @property
    def instruments(self) -> list[str]:
        return sorted({s.instrument for s in self.segments})

    @property
    def key(self) -> str:
        return f"{self.asset}_{self.start_ns // 1_000_000_000}"

    def anchor(self) -> str:
        instruments = self.instruments
        for venue in REAL_ANCHORS:
            for instrument in instruments:
                if instrument.split(".")[0] == venue:
                    return instrument
        for venue, perp in SYNTHETIC_ANCHOR_ORDER:
            for instrument in instruments:
                if instrument.split(".")[0] == venue and is_perp(instrument) == perp:
                    return instrument
        raise ValueError(f"no anchor for {self.key}: {instruments}")


def is_perp(instrument: str) -> bool:
    symbol = instrument.split(".", 1)[1]
    return symbol.endswith("P") and symbol[:-1].endswith(QUOTES)


def asset(instrument: str) -> str:
    symbol = instrument.split(".", 1)[1]
    if is_perp(instrument):
        symbol = symbol[:-1]
    for quote in QUOTES:
        if symbol.endswith(quote) and len(symbol) > len(quote):
            return symbol[: -len(quote)]
    raise ValueError(f"cannot read the asset of {instrument}")


def instrument_of(path: Path) -> str:
    directory = path.parent
    while not (directory / "legacy-market.json").exists():
        if directory == MARKET_DATA:
            raise ValueError(f"no legacy-market.json above {path}")
        directory = directory.parent
    instrument = json.loads((directory / "legacy-market.json").read_text())["instrument"]
    # The glossary's name for the first Kuru protocol.
    return re.sub(r"^KURU\.", "KURU1.", instrument)


def row_time(row: dict) -> int | None:
    for key in ("receivedTimestampNs", "blockTimestampNs", "timestampNs"):
        value = row.get(key)
        if value:
            return value
    return None


def segment_file(path: Path) -> SegmentFile | None:
    times = []
    with path.open("rb") as handle:
        for row in fastavro.reader(handle):
            ts = row_time(row)
            if ts:
                times.append(ts)
    if not times:
        return None
    return SegmentFile(path, instrument_of(path), min(times), max(times))


def discover(venues: tuple[str, ...]) -> list[SegmentFile]:
    found = []
    for venue in venues:
        for path in sorted((MARKET_DATA / venue).rglob("*.avro")):
            if "snapshot" in path.parts:
                continue
            segment = segment_file(path)
            if segment is not None:
                found.append(segment)
    return found


def groups(segments: list[SegmentFile]) -> list[Group]:
    """Group segments of one asset whose times overlap, so they share a fair
    price. Real segments join a group only to anchor it."""
    by_asset: dict[str, list[SegmentFile]] = {}
    for segment in segments:
        by_asset.setdefault(asset(segment.instrument), []).append(segment)
    result = []
    for name, members in sorted(by_asset.items()):
        members.sort(key=lambda s: s.start_ns)
        current: Group | None = None
        for segment in members:
            if current is not None and segment.start_ns <= current.end_ns + JOIN_GAP_NS:
                current.segments.append(segment)
                continue
            current = Group(name, [segment])
            result.append(current)
    return [g for g in result if any(s.synthetic for s in g.segments)]


def encode_counts(counts: list[int]) -> str:
    """Run-length text of a list of counts: `value*run`, or `value` alone."""
    out = []
    i = 0
    while i < len(counts):
        j = i
        while j < len(counts) and counts[j] == counts[i]:
            j += 1
        out.append(f"{counts[i]}*{j - i}" if j - i > 1 else str(counts[i]))
        i = j
    return " ".join(out)


def decode_counts(text: str) -> list[int]:
    counts = []
    for token in text.split():
        value, _, run = token.partition("*")
        counts.extend([int(value)] * int(run or 1))
    return counts
