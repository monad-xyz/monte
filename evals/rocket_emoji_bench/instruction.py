"""Render a task's instruction for the agent from `instruction.md`."""

from __future__ import annotations

from datetime import datetime, timezone
from pathlib import Path
from typing import Any

from taskfile import NS, slow_taking, unit

BENCH = Path(__file__).resolve().parent
COUNTS = ("no", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine")


def utc(ns: int) -> str:
    return datetime.fromtimestamp(ns / NS, timezone.utc).strftime("%Y-%m-%d %H:%M UTC")


def plain(number: float) -> str:
    """A number in full: `0.000001` and `600,000`, never `1e-06`."""
    text = f"{number:,.10f}" if number >= 1000 else f"{number:.10f}"
    return text.rstrip("0").rstrip(".")


def count(number: int, noun: str) -> str:
    word = COUNTS[number] if number < len(COUNTS) else str(number)
    return f"{word} {noun}" + ("" if number == 1 else "s")


def listed(names: list[str]) -> str:
    quoted = [f"`{name}`" for name in names]
    return quoted[0] if len(quoted) == 1 else ", ".join(quoted[:-1]) + " and " + quoted[-1]


def table(header: list[str], rows: list[list[str]]) -> str:
    lines = [header, ["---"] * len(header), *rows]
    return "\n".join("  | " + " | ".join(line) + " |" for line in lines)


def history_length(task: dict[str, Any]) -> str:
    hours = round((task["live_start_ns"] - task["history_start_ns"]) / (3600 * NS))
    return f"{hours // 24} days" if hours >= 48 and hours % 24 == 0 else f"{hours} hours"


def live_length(task: dict[str, Any]) -> str:
    minutes = round(task["live_hours"] * 60)
    return f"{minutes // 60} hours" if minutes >= 120 and minutes % 60 == 0 else f"{minutes} minutes"


def data_gaps(task: dict[str, Any]) -> str:
    """A sentence naming the recorder outages in the task's history, if it lists any."""
    gaps = [f"{utc(start)} to {utc(end)[-9:]}" for start, end in task["history_gaps_ns"]]
    if not gaps:
        return ""
    return (
        " The recorder was down, on every venue at once, from "
        + " and from ".join(gaps)
        + ": there is no data for those spans, and a simulation across one sees the market jump."
    )


def render(task: dict[str, Any]) -> str:
    markets, venues = task["markets"], task["venues"]
    instruments = table(
        ["Instrument", "Tick", "Size step", "Minimum order", "Position limit"],
        [
            [
                f"`{name}`",
                f"${plain(market['tick_size'])}",
                f"{plain(market['size_step'])} {unit(name)}",
                f"${plain(market['min_order_notional'])}",
                f"{plain(market['max_position'])} {unit(name)}",
            ]
            for name, market in markets.items()
        ],
    )
    venue_rows = []
    for name, venue in venues.items():
        simulator = venue["simulator"]
        venue_rows.append(
            [
                f"`{name}`",
                f"{plain(venue['fees_bps']['maker'])} bps",
                f"{plain(venue['fees_bps']['taker'])} bps",
                f"{simulator['alo_submit_latency_ms']} ms",
                f"{simulator['non_alo_submit_latency_ms']} ms",
                f"{simulator['cancel_latency_ms']} ms",
                f"{simulator['response_latency_ms']} ms",
            ]
        )
    venues_table = table(
        ["Venue", "Maker fee", "Taker fee", "Post-only order", "Order that can take", "Cancel", "Fill report"],
        venue_rows,
    )
    post_only = [name for name, venue in venues.items() if slow_taking(venue["simulator"])]
    post_only_rule = ""
    if post_only:
        post_only_rule = (
            f"\n- **On {listed(post_only)} a `Quoter` must set `post_only=True`.** Orders that can take\n"
            "  liquidity are slower than cancels there, so the venue refuses a Quoter whose\n"
            "  cancels could overtake its own orders. To take liquidity, use an `Aggressor`.\n"
        )
    if len(markets) == 1:
        what = f"one instrument, the perpetual {listed(list(markets))},"
    else:
        what = f"{count(len(markets), 'perpetual')} on {count(len(venues), 'venue')}"
    data_instruments = "the instrument above" if len(markets) == 1 else "the instruments above"
    if task["reference_instruments"]:
        data_instruments += f" and for {listed(list(task['reference_instruments']))}, which you cannot trade"
    return (BENCH / "instruction.md").read_text(encoding="utf-8").format(
        what=what,
        live_length=live_length(task),
        research_minutes=round(task["research_seconds"] / 60),
        history=history_length(task),
        data_gaps=data_gaps(task),
        live_start_utc=utc(task["live_start_ns"]),
        max_warmup_seconds=task["max_warmup_seconds"],
        instruments_table=instruments,
        venues_table=venues_table,
        post_only_rule=post_only_rule,
        data_instruments=data_instruments,
    )
