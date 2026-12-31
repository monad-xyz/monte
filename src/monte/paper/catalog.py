"""Read the block editor's parameter descriptions from the definitions Monte uses."""

from functools import cache
import inspect
from pathlib import Path
import re

from monte import signals
from monte.strategy import Actor, Strategy

SIGNALS = Path(__file__).resolve().parents[3] / "crates/signals/src/signals"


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
            if default is not inspect.Parameter.empty:
                params[key]["default"] = default
        catalog[name] = {"summary": summary, "params": params}
    return {
        "docs": {
            "Strategy": "/concepts/strategies/config",
            "Quoter": "/concepts/actors/quoter",
            "Aggressor": "/concepts/actors/aggressor",
            **{name: _signal_docs(name) for name in catalog},
        },
        "signals": catalog,
        "actor": _parameters(inspect.getdoc(Actor) or "", "monte.strategy.actors.Actor"),
        "strategy": _parameters(inspect.getdoc(Strategy) or "", "monte.strategy.strategies.Strategy"),
    }
