"""Read the block editor's parameter descriptions from the definitions Monte uses."""

from functools import cache
import inspect
from pathlib import Path
import re
from zoneinfo import available_timezones

from monte import signals
from monte._config import FEED_SEEDING_MODES
from monte.signals import component, rates, trade
from monte.strategy import Actor, Strategy
from monte.strategy.strategies import _WEEKDAYS

SIGNALS = Path(__file__).resolve().parents[3] / "crates/signals/src/signals"


# Scope choices to the constructor. The same parameter name (e.g. metric)
# can take different values on different Signals.
_PRICE_METRICS = ("mean", "bid", "ask")
_BOOK_UNITS = ("base", "notional", "normalized")
_SIGNAL_CHOICES = {
    "Aggregate": {"mode": component.AGGREGATE_MODES},
    "AggressorTradeImpulse": {"attr": trade.AGGRESSOR_TRADE_ATTRS},
    "BlockchainAttr": {"attr": ("BlockNumber", "TransactionIndex", "LogIndex", "TransactionHash")},
    "BollingerBand": {"output": component._BOLLINGER_BAND_OUTPUTS},
    "BookActivityImpulse": {"metric": sorted(signals.BookActivityImpulse._METRICS), "unit": _BOOK_UNITS},
    "BookField": {"side": ("bid", "ask"), "field": ("price", "quantity", "near_price", "far_price")},
    "CandleField": {"field": ("open", "high", "low", "close", "volume")},
    "EWCovariance": {"output": sorted(signals.EWCovariance.VALID_OUTPUTS)},
    "MarketDataCounter": {"mode": ("packets", "updates")},
    "PassiveOFIImpulse": {"unit": _BOOK_UNITS, "component": sorted(signals.PassiveOFIImpulse._VALID_COMPONENTS)},
    "PriceForNotional": {"metric": _PRICE_METRICS},
    "PriceForRestingQuantity": {"metric": _PRICE_METRICS},
    "PriceForSize": {"metric": _PRICE_METRICS},
    "RollingRank": {"output": ("rank", "q25", "median", "q75", "iqr", "scaled")},
    "TimeToExpiry": {"unit": sorted(rates._VALID_EXPIRY_UNITS)},
    "TradeAttrImpulse": {"attr": ("side", "price", "quantity", "signed_quantity")},
    "TradeImpactImpulse": {"metric": ("signed_power_notional", "impact_bps")},
    "TradePacketAccumulatorImpulse": {"attr": trade.TRADE_PACKET_ACCUMULATOR_ATTRS},
    "TreeEnsemble": {"link": sorted(component._VALID_TREE_ENSEMBLE_LINKS)},
}


def _parameters(doc: str, source: str) -> dict:
    """The Rust module headers and Python class docs use the same parameter bullets."""
    section = doc.partition("Parameters:\n")[2].split("\n\n", 1)[0]
    result = {}
    for item in re.split(r"(?m)^- `", section)[1:]:
        key, _, rest = item.partition("`")
        description = " ".join(rest.partition(":")[2].replace("`", "").split())
        if description:
            result[key] = {"text": description, "source": source}
    return result


def _signal_docs(name: str) -> str:
    # Keep runs of capital letters together, as in PassiveOFIImpulse and EMA.
    slug = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1-\2", name)
    return "/signals/" + re.sub(r"([a-z0-9])([A-Z])", r"\1-\2", slug).lower()


@cache
def editor_catalog() -> dict:
    rust = {}
    for path in SIGNALS.glob("*.rs"):
        header = path.read_text(encoding="utf-8").split("\n\n", 1)[0]
        doc = "\n".join(line.removeprefix("//!").rstrip().removeprefix(" ") for line in header.splitlines())
        rust[path.stem.replace("_", "")] = _parameters(doc, path.name)

    catalog = {}
    for name, cls in inspect.getmembers(signals, inspect.isclass):
        if cls is signals.Signal or not issubclass(cls, signals.Signal):
            continue
        doc = inspect.getdoc(cls) or ""
        summary = " ".join(doc.split("\n\n", 1)[0].replace("`", "").split())
        source = f"{cls.__module__}.{name}"
        help_text = _parameters(doc, source) | rust.get(name.lower(), {})
        params = {}
        for key, param in inspect.signature(cls).parameters.items():
            kind = str(param.annotation)
            default = param.default
            info = help_text.get(key)
            if key == "exclude_own_orders" and (not info or info["text"].startswith("see ")):
                info = rust.get("microprice", {}).get(key)
            if not info:
                info = {"text": f"{key} ({kind}). {summary}", "source": source}
            params[key] = {**info, "kind": kind}
            if choices := _SIGNAL_CHOICES.get(name, {}).get(key):
                params[key]["choices"] = list(choices)
            if default is not inspect.Parameter.empty:
                params[key]["default"] = default
        catalog[name] = {"summary": summary, "params": params}
    actor = _parameters(inspect.getdoc(Actor) or "", "monte.strategy.actors.Actor")
    # Canonical serialized names from monte_config::PriceChangeMode.
    actor["price_change_mode"]["choices"] = [
        "cancel_then_submit", "cancel_and_submit", "submit_then_cancel", "modify",
    ]
    return {
        "docs": {
            "Strategy": "/concepts/strategies/config",
            "Quoter": "/concepts/actors/quoter",
            "Aggressor": "/concepts/actors/aggressor",
            **{name: _signal_docs(name) for name in catalog},
        },
        "signals": catalog,
        "actor": actor,
        "feed_settings": {"seeding_mode": FEED_SEEDING_MODES, "archive_source": ("native", "external")},
        "trading_hours": {"days": _WEEKDAYS, "time_zone": sorted(available_timezones())},
        "strategy": _parameters(inspect.getdoc(Strategy) or "", "monte.strategy.strategies.Strategy"),
    }
