"""Public market listings for Paper. Discovery never opens a price subscription."""

from __future__ import annotations

from collections.abc import Iterator
import json
import logging
import os
from pathlib import Path
import re
import tempfile
import threading
import urllib.error
import urllib.parse
import urllib.request

from monte.deployment.recorded_instruments import NATIVE_ID_RECORDERS, parse_instruments
from monte.paper.listings import LISTINGS, PRESETS, Entry, _pair, _part
from monte.paper.sources import FIELDS
from monte.paper.trading import Market

Streams = dict[str, tuple[str, Entry]]
BUILTIN_LISTINGS = ("lighter", "coinbase", "kraken", "kraken_futures", "binance", "bybit", "okx", "hyperliquid")
VENUES = (*BUILTIN_LISTINGS, *LISTINGS)
LOG = logging.getLogger(__name__)
# Some venues publish under a different prefix than their recorder command.
PREFIX = {"kraken_futures": "KRAKEN", "aftermath_perps": "AFPERPS", "pendle_lob": "PENDLELOB", "databento": "DB"}
# Keep native registration for previously manual venues, including saved mappings.
EXTRA = {
    PREFIX.get(venue, venue.upper()): venue for binary in NATIVE_ID_RECORDERS
    if (venue := binary.removesuffix("_recorder")) not in BUILTIN_LISTINGS
}


def native_schemas() -> dict:
    return {prefix: {key: kind.__name__ for key, kind in NATIVE_ID_RECORDERS[venue + "_recorder"].items()}
            for prefix, venue in EXTRA.items()}


def native_stream(instrument: str, entry: Entry) -> tuple[str, Entry]:
    if not isinstance(instrument, str) or not re.fullmatch(r"[A-Z0-9_]+\.[A-Z0-9_-]+(?:\.[A-Z0-9_-]+)*", instrument):
        raise ValueError("Use the full Monte instrument ID, including the venue.")
    prefix, symbol = instrument.split(".", 1)
    if prefix not in EXTRA or len(symbol) > 64:
        raise ValueError("Choose a supported recorder and instrument.")
    venue = EXTRA[prefix]
    parse_instruments(venue, venue + "_recorder", [entry])
    return venue, entry


def _json(url, body=None):
    request = urllib.request.Request(
        url, data=json.dumps(body).encode() if body is not None else None,
        headers={"User-Agent": "Monte-Paper", "Content-Type": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=10) as response:
        return json.load(response)


def _spot_and_perps(venue: str, perp: bool) -> Iterator[tuple[str, Entry]]:
    if venue == "binance":
        url = "https://fapi.binance.com/fapi/v1" if perp else "https://api.binance.com/api/v3"
        for row in _json(url + "/exchangeInfo")["symbols"]:
            if row["status"] != "TRADING" or (not perp and not row.get("isSpotTradingAllowed", True)):
                continue
            if perp and row.get("contractType") not in ("PERPETUAL", "TRADIFI_PERPETUAL"):
                continue
            if perp and row.get("marginAsset") != row["quoteAsset"]:
                continue
            yield row["symbol"], Market({"category": "perp" if perp else "spot", "symbol": row["symbol"]}, venue, row)
    elif venue == "bybit":
        category = "linear" if perp else "spot"
        url = "https://api.bybit.com/v5/market/instruments-info?category=" + category
        cursor = ""
        while True:
            page = _json(url + cursor)["result"]
            for row in page["list"]:
                if row["status"] != "Trading":
                    continue
                if perp and (row["contractType"] != "LinearPerpetual" or row["settleCoin"] != row["quoteCoin"]):
                    continue
                yield row["symbol"], Market({"category": category, "symbol": row["symbol"]}, venue, row)
            if not page.get("nextPageCursor"):
                break
            cursor = "&" + urllib.parse.urlencode({"cursor": page["nextPageCursor"]})
    else:
        kind = "SWAP" if perp else "SPOT"
        for row in _json("https://www.okx.com/api/v5/public/instruments?instType=" + kind)["data"]:
            if row["state"] != "live" or row["instType"] != kind:
                continue
            if perp:
                if row["ctType"] != "linear" or row["ctMult"] != "1":
                    continue
                base, quote = row["ctValCcy"], row["settleCcy"]
            else:
                base, quote = row["baseCcy"], row["quoteCcy"]
            if row["instId"] == base + "-" + quote + ("-SWAP" if perp else "") and (perp or not quote.endswith("P")):
                yield base + quote, Market({"inst_id": row["instId"]}, venue, row)


def _listing(venue: str) -> Iterator[tuple[str, Entry]]:
    if venue in LISTINGS:
        yield from LISTINGS[venue](_json)
    elif venue == "lighter":
        for row in _json("https://mainnet.zklighter.elliot.ai/api/v1/orderBooks")["order_books"]:
            if row.get("status", "active") != "active" or float(row["multiplier"]) != 1:
                continue
            if row["market_type"] == "perp":
                symbol = _pair(row["symbol"], "USDC")
                if symbol:
                    yield symbol + "P", Market({"market_index": row["market_id"]}, venue, row)
            elif row["market_type"] == "spot" and row["symbol"].count("/") == 1:
                yield _pair(*row["symbol"].split("/")), Market({"market_index": row["market_id"]}, venue, row)
    elif venue == "coinbase":
        for row in _json("https://api.exchange.coinbase.com/products"):
            if row["status"] == "online" and not row.get("trading_disabled"):
                yield _pair(row["base_currency"], row["quote_currency"]), Market({"product_id": row["id"]}, venue, row)
    elif venue == "kraken":
        for row in _json("https://api.kraken.com/0/public/AssetPairs")["result"].values():
            if row.get("status") != "online" or not re.fullmatch("unit[0-9]*", row.get("lot", "")):
                continue
            if row.get("lot_multiplier") != 1 or "/" not in row.get("wsname", ""):
                continue
            base, quote = ("BTC" if token == "XBT" else token for token in row["wsname"].split("/"))
            yield _pair(base, quote), Market({"pair": base + "/" + quote}, venue, row)
    elif venue == "kraken_futures":
        for row in _json("https://futures.kraken.com/derivatives/api/v3/instruments")["instruments"]:
            if (row["symbol"].startswith("PF_") and row["type"] == "flexible_futures"
                    and row["contractSize"] == 1 and row["tradeable"] and not row["suspended"]
                    and not row["isExpired"] and row["quote"] == "USD" and row["tickSize"] > 0
                    and 0 <= (row.get("contractValueTradePrecision") or 0) <= 12
                    and row.get("contractValueTradePrecision") is not None and re.fullmatch("[A-Za-z0-9]+", row["base"])):
                yield row["base"].upper() + "USDP", Market({"pair": row["symbol"]}, venue, row)
    elif venue == "hyperliquid":
        url = "https://api.hyperliquid.xyz/info"
        spot = _json(url, {"type": "spotMeta"})
        tokens = {item["index"]: item["name"] for item in spot["tokens"]}
        for row in spot["universe"]:
            base, quote = row["tokens"]
            yield _pair(tokens[base], tokens[quote]), {"coin": row["name"]}
        metas = _json(url, {"type": "allPerpMetas"})
        try:
            mids = _json(url, {"type": "allMids"})
        except (OSError, ValueError):
            mids = {}
        for meta in metas:
            quote = tokens.get(meta.get("collateralToken", 0), "")
            for row in meta["universe"]:
                dex, _, base = row["name"].rpartition(":")
                symbol = _pair(base, quote)
                if not row.get("isDelisted") and symbol and (not dex or _part(dex) not in ("", "OUTCOME")):
                    entry = {"coin": row["name"]}
                    if not dex and row["name"] in mids:
                        entry = Market(entry, venue, dict(row, mid=mids[row["name"]]))
                    yield (_part(dex) + "." if dex else "") + symbol + "P", entry
        try:
            outcomes = _json(url, {"type": "outcomeMeta"})["outcomes"]
        except (OSError, ValueError, KeyError):
            LOG.warning("Hyperliquid outcome listing unavailable")
            return
        for row in outcomes:
            fields = dict(part.split(":", 1) for part in row["description"].split("|") if ":" in part)
            for side, spec in enumerate(row["sideSpecs"][:2]):
                label = spec["name"].removeprefix("template:").strip()
                label = re.sub(r"\{([^{}]+)\}", lambda m: fields.get(m[1], "?"), label)
                if _part(label):
                    yield f"OUTCOME.{row['outcome']}_{_part(label)}", {"coin": f"#{10 * row['outcome'] + side}"}
    elif venue in ("binance", "bybit", "okx"):
        for perp in (False, True):
            for symbol, entry in _spot_and_perps(venue, perp):
                if re.fullmatch("[A-Z0-9]{1,64}", symbol):
                    yield symbol + ("P" if perp else ""), entry


def discover(venue: str) -> dict[str, Entry]:
    entries = {}
    ambiguous = set()
    for symbol, entry in _listing(venue):
        if not re.fullmatch(r"[A-Z0-9_.-]{1,64}", symbol):
            continue
        # Validate each native ID independently. A bad row must not keep valid
        # markets out of the directory or prevent a recorder from starting.
        try:
            parse_instruments(venue, venue + "_recorder", [entry])
        except ValueError:
            continue
        name = PREFIX.get(venue, venue.upper()) + "." + symbol
        if name in entries and entries[name] != entry:
            ambiguous.add(name)
        entries[name] = entry
    for name in ambiguous:
        del entries[name]
    if not entries:
        raise ValueError("No supported markets")
    return entries


class MarketDirectory:
    """Keep independent caches so one inaccessible venue cannot block the others."""

    def __init__(self, root: Path, initial: Streams, enabled: set[str] | None = None) -> None:
        self.root = root
        self.initial = initial
        # Keep cached IDs for saved watchlists and strategies, even when
        # Aftermath discovery is disabled for this session.
        self.venues = tuple(v for v in VENUES if v != "aftermath_perps" or os.getenv("SUI_GRPC_URL", "").strip())
        self.hidden = FIELDS.keys() - (enabled or set())
        self.lock = threading.Lock()
        self.listings = {
            venue: {PREFIX.get(venue, venue.upper()) + "." + name: entry for name, entry in rows.items()}
            for venue, rows in PRESETS.items()
        }
        self.errors = {}
        self.pending = set()
        self.revision = 0
        self.custom: Streams = {}
        self.custom_path = root / "additional_markets.json"
        if self.custom_path.exists():
            for name, entry in json.loads(self.custom_path.read_text()).items():
                self.custom[name] = native_stream(name, entry)
        for venue in VENUES:
            try:
                entries = json.loads(self.path(venue).read_text())
                if isinstance(entries, dict) and all(
                    name.startswith(PREFIX.get(venue, venue.upper()) + ".") and isinstance(item, dict) for name, item in entries.items()
                ):
                    self.listings[venue] = entries
            except (OSError, ValueError):
                pass

    def register(self, text: str) -> None:
        item = json.loads(text)
        if not isinstance(item, dict):
            raise ValueError("Expected an instrument and its recorder settings.")
        name = item.get("instrument")
        stream = native_stream(name, item.get("entry"))
        with self.lock:
            if name in self.custom and self.custom[name] != stream:
                raise ValueError("This instrument already has a different native ID.")
            updated = self.custom | {name: stream}
            with tempfile.NamedTemporaryFile("w", dir=self.root, delete=False) as tmp:
                json.dump({key: entry for key, (_, entry) in updated.items()}, tmp, indent=2)
            Path(tmp.name).replace(self.custom_path)
            self.custom = updated
            self.revision += 1

    def path(self, venue):
        return self.root / f"{venue}_markets.json"

    def set_sources(self, enabled: set[str]) -> None:
        with self.lock:
            added = self.hidden & enabled
            self.hidden = FIELDS.keys() - enabled
            self.revision += 1
            self._launch(added & LISTINGS.keys())

    def streams(self, *, available_only: bool = False) -> Streams:
        with self.lock:
            streams = {name: (venue, entry) for venue, rows in self.listings.items()
                       for name, entry in rows.items()}
            for name, stream in self.initial.items():
                if streams.get(name) != stream:
                    streams[name] = stream
            streams.update(self.custom)
            if available_only:
                return {k: v for k, v in streams.items() if v[0] not in self.hidden}
            return streams

    def snapshot(self) -> dict:
        with self.lock:
            names = {name for venue, rows in self.listings.items()
                     if venue not in self.hidden and (venue in self.venues or venue in PRESETS)
                     for name in rows}
            names.update(name for name, (v, _) in self.custom.items() if v not in self.hidden)
            return {
                "native": {k: v for k, v in native_schemas().items() if EXTRA[k] not in self.hidden},
                "requirements": {
                    "KALSHI": "Kalshi credentials", "PYTH": "Pyth Pro key",
                    "DB": "Databento key", "AFPERPS": "Sui node", "KURU2": "Book snapshot",
                },
                "markets": list(self.initial) + sorted(names - self.initial.keys()),
                "errors": {k: v for k, v in self.errors.items() if k not in self.hidden},
                "pending": sorted(self.pending - self.hidden), "revision": self.revision,
            }

    def refresh(self) -> None:
        with self.lock:
            if self.pending - self.hidden:
                return
            self.revision += 1
            self._launch(set(self.venues) - self.hidden)

    def _launch(self, venues: set[str]) -> None:
        for venue in venues - self.pending:
            self.pending.add(venue)
            threading.Thread(target=self._load, args=(venue,), daemon=True).start()

    def _load(self, venue):
        try:
            entries = discover(venue)
            with self.lock:
                self.listings[venue] = entries
                self.errors.pop(venue, None)
            with tempfile.NamedTemporaryFile("w", dir=self.root, delete=False) as tmp:
                json.dump(entries, tmp)
            Path(tmp.name).replace(self.path(venue))
        except (OSError, ValueError, LookupError, TypeError, AttributeError, OverflowError) as error:
            blocked = isinstance(error, urllib.error.HTTPError) and error.code == 451
            if isinstance(error, urllib.error.HTTPError):
                error.close()
            with self.lock:
                self.errors[venue] = "Region blocked" if blocked else "Listing unavailable"
            LOG.warning("Could not refresh %s markets: %s", venue, error)
        finally:
            with self.lock:
                self.pending.discard(venue)
                self.revision += 1
