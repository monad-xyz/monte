"""Named chart layouts shared by the tabs of one Paper session."""

from __future__ import annotations

import json
from pathlib import Path
import tempfile


def read_watchlists(root: Path, defaults: list[str]) -> dict:
    path = root / "watchlists.json"
    if path.exists():
        return json.loads(path.read_text(encoding="utf-8"))
    return {
        "revision": 0, "active": "MON",
        "lists": {"MON": {"markets": defaults, "layout": "charts", "minutes": 5}},
    }


def selection(data: dict) -> list[str]:
    return data["lists"][data["active"]]["markets"]


def edit_watchlists(text: str, current: dict, markets: set[str]) -> dict:
    data = json.loads(text)
    if not isinstance(data, dict) or data.get("revision") != current["revision"]:
        raise ValueError("The watchlists changed in another tab. Try again.")
    lists = data.get("lists")
    active = data.get("active")
    if not isinstance(lists, dict) or not isinstance(active, str) or active not in lists:
        raise ValueError("Select an existing watchlist.")
    # Retain saved instruments if a listing goes offline or a market is delisted.
    saved = {name for group in current["lists"].values() for name in group["markets"]}
    result = {}
    for name, group in lists.items():
        if not name or name != name.strip() or len(name) > 60 or not name.isprintable():
            raise ValueError("Use a watchlist name with 1 to 60 printable characters.")
        if not isinstance(group, dict) or group.get("layout") not in ("charts", "books", "compare"):
            raise ValueError("Select a chart layout.")
        minutes = group.get("minutes")
        if type(minutes) is not int or minutes not in (1, 5, 15, 30):
            raise ValueError("Select a chart time window.")
        ids = group.get("markets")
        if not isinstance(ids, list) or not all(isinstance(i, str) for i in ids):
            raise ValueError("Expected a list of instruments.")
        if len(ids) > 256 or len(ids) != len(set(ids)):
            raise ValueError("Select up to 256 distinct markets per watchlist.")
        unknown = set(ids) - markets - saved
        if unknown:
            raise ValueError("Unknown market: " + sorted(unknown)[0])
        result[name] = {"markets": ids, "layout": group["layout"], "minutes": minutes}
    if len({name.casefold() for name in lists}) != len(lists):
        raise ValueError("Choose a different watchlist name.")
    return {"revision": current["revision"] + 1, "active": active, "lists": result}


def save_watchlists(root: Path, data: dict) -> None:
    with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=root, delete=False) as tmp:
        json.dump(data, tmp, ensure_ascii=False, indent=2)
    Path(tmp.name).replace(root / "watchlists.json")
