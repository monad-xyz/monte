"""What happened to the strategy's orders, read from the files the bot writes."""

from __future__ import annotations

from collections import deque
from collections.abc import Iterator
import csv
from pathlib import Path
from typing import Any

# How many of each the page can show.
KEEP = 500


class OrderHistory:
    """The latest order updates and fills, across runs of the bot.

    Quotes move many times for each fill, so the two are kept separately:
    otherwise order updates would push every fill out.
    """

    def __init__(self) -> None:
        self._updates: deque[dict[str, Any]] = deque(maxlen=KEEP)
        self._fills: deque[dict[str, Any]] = deque(maxlen=KEEP)
        self._last_id = 0
        self._cleared_id = 0
        self._files: list[_CsvTail] = []

    def follow(self, output_dir: Path) -> None:
        """Read a new run of the bot from now on."""
        self._files = [_CsvTail(output_dir, "*-responses.csv"), _CsvTail(output_dir, "*-fills.csv")]

    def read(self) -> None:
        """Take in what the bot has written since the last call."""
        rows = [row for file in self._files for row in file.new_rows()]
        for row in sorted(rows, key=lambda row: int(row["timestamp"])):
            self._last_id += 1
            event = _event(self._last_id, row)
            self._updates.append(event)
            if event["type"] == "fill":
                self._fills.append(event)

    def clear(self) -> None:
        self._updates.clear()
        self._fills.clear()
        self._files = []
        self._cleared_id = self._last_id

    def since(self, after: int) -> dict[str, Any]:
        """Events with an ID above `after`, oldest first.

        `cleared` is the last ID forgotten by `clear`, for a page still showing it.
        """
        return {
            "updates": [event for event in self._updates if event["id"] > after],
            "fills": [event for event in self._fills if event["id"] > after],
            "last": self._last_id,
            "cleared": self._cleared_id,
        }


def _event(event_id: int, row: dict[str, str]) -> dict[str, Any]:
    return {
        "id": event_id,
        "time_ms": int(row["timestamp"]) // 1_000_000,
        "type": row["response_type"],
        "detail": row["response_detail"],
        "side": row["side"],
        # Text, as the bot wrote it, so the page shows the exact price.
        "price": row["price"],
        "quantity": _number(row["quantity"]),
        "remaining": _number(row["remaining_quantity"]),
        "fee": _number(row["fee_quote"]),
        "position": _number(row["position_instr_after_fill"]),
    }


def _number(text: str) -> float | None:
    return float(text) if text else None


class _CsvTail:
    """Reads the rows added to a CSV file, which may not exist yet."""

    def __init__(self, directory: Path, pattern: str) -> None:
        self._directory = directory
        self._pattern = pattern
        self._offset = 0
        self._columns: list[str] = []

    def new_rows(self) -> Iterator[dict[str, str]]:
        path = next(self._directory.glob(self._pattern), None)
        if path is None:
            return
        with path.open("rb") as handle:
            handle.seek(self._offset)
            data = handle.read()
        # The bot may be partway through writing the last line.
        complete = data[: data.rfind(b"\n") + 1]
        self._offset += len(complete)
        for values in csv.reader(complete.decode("utf-8").splitlines()):
            if self._columns:
                yield dict(zip(self._columns, values))
            else:
                self._columns = values
