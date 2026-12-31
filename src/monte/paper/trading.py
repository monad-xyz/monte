"""Translate public listing metadata to Paper's live simulator settings."""

from __future__ import annotations

from dataclasses import dataclass
import math


@dataclass(frozen=True)
class Rules:
    venue: dict
    step: float
    minimum: float
    notional: float | None
    protection_ms: int | None = None


class Market(dict):
    """Only native ID fields go to the recorder. Rules stay in memory."""

    def __init__(self, entry, venue, row):
        super().__init__(entry)
        try:
            self.rules = _rules(venue, entry, row)
        except (KeyError, ValueError, TypeError, OverflowError, AttributeError):
            # An incomplete listing can still supply prices.
            self.rules = None


def _precision(digits):
    if not 0 <= int(digits) <= 15:
        raise ValueError("Invalid decimal precision")
    return 10.0 ** -int(digits)


def _rules(venue, entry, row):
    # Account fields required by runtime validation are placeholders.
    # Paper starts monte_bot only in --live-sim mode.
    def rules(kind, tick, step, minimum=0, notional=None, protection=None, **native):
        tick, step, minimum = float(tick), float(step), float(minimum)
        if not (0 < tick < math.inf and 0 < step < math.inf and 0 <= minimum < math.inf):
            return None
        # Match size_units_for_step in market_data/src/replay/size_rules.rs.
        units = round(1 / step)
        if not step.is_integer() and (units < 1 or abs(1 / step - units) > units * 1e-9):
            return None
        if notional is not None:
            notional = float(notional)
            if not 0 <= notional < math.inf:
                return None
        return Rules(dict(type=kind, tick_size=tick, **native), step, max(minimum, step), notional, protection)

    if venue == "extended":
        cfg = row["tradingConfig"]
        return rules("Extended", cfg["minPriceChange"], cfg["minOrderSizeChange"], cfg["minOrderSize"],
                     market_name=entry["market"])
    if venue == "lighter":
        return rules("Lighter", _precision(row["supported_price_decimals"]), _precision(row["supported_size_decimals"]),
                     row["min_base_amount"], row["min_quote_amount"], account_index=1, api_key_index=4, **entry)
    if venue == "coinbase":
        return rules("Coinbase", row["quote_increment"], row["base_increment"],
                     notional=row.get("min_market_funds"), **entry)
    if venue == "kraken" and (not entry["pair"].endswith("P") or entry["pair"].endswith("GBP")):
        return rules("Kraken", row["tick_size"], _precision(row["lot_decimals"]), row["ordermin"],
                     row.get("costmin"), native_id=entry["pair"])
    if venue == "kraken_futures":
        return rules("Kraken", row["tickSize"], _precision(row["contractValueTradePrecision"]),
                     protection=int(row.get("makerProtectionMillis") or 0), native_id=entry["pair"])
    if venue == "hyperliquid":
        # A fixed grid for the simulation at the current price (five
        # significant digits, capped at integer prices and 6 - szDecimals).
        digits = int(row["szDecimals"])
        places = min(6 - digits, max(0, 4 - math.floor(math.log10(float(row["mid"])))))
        return rules("Hyperliquid", _precision(places), _precision(digits), notional=10,
                     native_id=entry["coin"], leverage=1)
    leverage = {"leverage": 1} if entry.get("category") in ("perp", "linear") or row.get("instType") == "SWAP" else {}
    if venue in ("binance", "based"):
        filters = {f["filterType"]: f for f in row["filters"]}
        lot = filters["LOT_SIZE"]
        cost = filters.get("NOTIONAL", filters.get("MIN_NOTIONAL", {}))
        return rules(venue.title(), filters["PRICE_FILTER"]["tickSize"], lot["stepSize"], lot["minQty"],
                     cost.get("minNotional", cost.get("notional")), **entry, **leverage)
    if venue == "bybit":
        lot = row["lotSizeFilter"]
        return rules("Bybit", row["priceFilter"]["tickSize"], lot.get("qtyStep", lot.get("basePrecision")),
                     lot["minOrderQty"], lot.get("minNotionalValue", lot.get("minOrderAmt")), **entry, **leverage)
    if venue == "okx":
        unit = float(row["ctVal"]) if row["instType"] == "SWAP" else 1
        return rules("Okx", row["tickSz"], float(row["lotSz"]) * unit, float(row["minSz"]) * unit,
                     native_id=entry["inst_id"], **leverage)
    if venue == "bitget" and entry["category"] == "perp":
        return rules("Bitget", row["priceMultiplier"], row["quantityMultiplier"], row["minOrderQty"],
                     row["minOrderAmount"], symbol=entry["symbol"], leverage=1)
    if venue == "edgex":
        return rules("EdgeX", row["tickSize"], row["stepSize"], row["minOrderSize"],
                     contract_id=int(entry["contract_id"]), account_id=1)
    if venue == "arcus":
        return rules("Arcus", row["tickSize"], row["stepSize"], row["minOrderSize"], row["minOrderNotional"],
                     account_index=0, account_address="0x" + "0" * 40, **entry)
    if venue == "atlas" and row["kind"] == "perp":
        return rules("Atlas", row["tickSize"], row["lotSize"], row["minOrderSize"],
                     row["minOrderNotional"], account="0x" + "0" * 40, **entry)
    if venue == "ondo":
        return rules("Ondo", row["quoteIncrement"], row["baseIncrement"], account_id="1", **entry)
    if venue == "qfex":
        return rules("Qfex", row["tick_size"], row["lot_size"], row["min_quantity"], **entry)
    return None
