"""The account of a rocket-emoji-bench venue: its deployments and what they leave behind.

The session is a list of deployments. Each one replaces the one before it:
the old Strategy's orders are gone, its positions carry over. A Strategy may
trade any of the task's instruments, all in one `strategy_simulation` run, so
its Actors see each other's fills. The account at any instant is what running
each deployment over the recorded data, from its start to that instant,
leaves behind: a position and cash per instrument.
"""

from __future__ import annotations

import csv
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import subprocess
import time
from typing import TYPE_CHECKING, Any

from monte.signal_sampling import ClockSampler, EndSampler, SignalSamplingSpec
from monte.signals import BookField

from book import LEVELS, Book, book_at, close_price, parse_books
from taskfile import NS, slow_taking, venue_of

if TYPE_CHECKING:
    from venue import Venue

SMOKE_TEST_SECONDS = 120
ACCOUNT_CACHE_SECONDS = 3.0
# `strategy_simulation` refuses a run that ends with fills the Strategy has not
# heard of yet; the venue ends such a run earlier: by half-second steps to 6
# seconds, then twice as far each time.
END_STEP_NS = NS // 2
END_STEPS = 12
# How long before a book is first read its feed is replayed, to build it.
BOOK_WARMUP_NS = 120 * NS


class VenueError(Exception):
    """A request the venue refuses; the message goes back to the agent."""


def utc(ns: int) -> str:
    return datetime.fromtimestamp(ns / NS, timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%f")[:-3] + "Z"


class Account:
    def __init__(self, venue: Venue) -> None:
        self.venue = venue
        self.markets: dict[str, dict[str, Any]] = venue.task["markets"]
        self.venues: dict[str, dict[str, Any]] = venue.task["venues"]
        self.run_dir = venue.run_dir
        self.deployments: list[dict[str, Any]] = []
        self.next_id = 1
        self.smoke_tests = 0
        self.segment_cache: dict[tuple, dict[str, Any]] = {}
        # By deployment: the run a position-limit liquidation was found in, what is
        # left of one that failed, and the last good run.
        self.breached: dict[int, dict[str, Any]] = {}
        self.failed: dict[int, dict[str, Any]] = {}
        self.last_good: dict[int, dict[str, Any]] = {}
        # Each instrument's book every whole second, as far as it has been read.
        self.books: dict[str, list[Book]] = {}
        self.book_reads: dict[str, tuple[int, list[Book]]] = {}
        # The last account worked out: when, at which instant, whether liquidated.
        self.cache: tuple[float, int, bool, dict[str, Any]] | None = None

    def taker_bps(self, instrument: str) -> float:
        return self.venues[venue_of(instrument)]["fees_bps"]["taker"]

    # ---- deployments ----------------------------------------------------

    def check(self, strategy: Any) -> None:
        """Refuse a Strategy config this venue cannot run."""
        if not isinstance(strategy, dict) or not isinstance(strategy.get("actors"), list):
            raise VenueError("send a Strategy config: the JSON of `Strategy(...).to_json()`")
        if not strategy["actors"]:
            raise VenueError("the Strategy has no Actors")
        for actor in strategy["actors"]:
            instrument = actor.get("instrument") if isinstance(actor, dict) else None
            if instrument not in self.markets:
                raise VenueError(
                    f"an Actor trades {instrument!r}; the instruments here are {', '.join(self.markets)}"
                )
            # Where an order that can take is slower than a cancel, a cancel can reach
            # the venue before the order it cancels, and `strategy_simulation` fails on
            # that. Only a Quoter that is not post-only sends such a cancel: an
            # Aggressor's IOCs are never cancelled, and a post-only order travels as
            # fast as its cancel.
            post_only_venue = slow_taking(self.venues[venue_of(instrument)]["simulator"])
            if post_only_venue and actor.get("type") == "Quoter" and actor.get("post_only") is not True:
                raise VenueError(
                    f"on {venue_of(instrument)} a Quoter must set post_only=True: orders that can take"
                    " liquidity are slower than cancels there, and a cancel must not overtake its own"
                    " order. To take liquidity, use an Aggressor"
                )

    def add_deployment(self, kind: str, effective_ns: int, strategy: Any = None, **fields: Any) -> dict[str, Any]:
        if kind != "position_limit":
            # A deployment made before the session starts replaces any earlier one.
            self.deployments = [d for d in self.deployments if d["effective_ns"] < effective_ns]
        deployment = {"id": self.next_id, "kind": kind, "effective_ns": effective_ns, "wall_time": time.time(), **fields}
        self.next_id += 1
        if strategy is not None:
            path = self.run_dir / "deployments" / f"{deployment['id']:03d}.json"
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(strategy, indent=1), encoding="utf-8")
            deployment["strategy_path"] = str(path)
        self.deployments.append(deployment)
        self.deployments.sort(key=lambda d: (d["effective_ns"], d["id"]))
        self.venue.save_deployments()
        self.cache = None
        return deployment

    # ---- simulation -----------------------------------------------------

    def _simulate(
        self,
        directory: Path,
        strategy_path: Path,
        start_ns: int,
        end_ns: int,
        warmup_seconds: int,
        positions: dict[str, float],
        build: str | None,
    ) -> dict[str, Any]:
        """Simulate to `end_ns`, or to the latest earlier instant the recordings cover with no fill in transit."""
        directory.mkdir(parents=True, exist_ok=True)
        strategy = json.loads(strategy_path.read_text(encoding="utf-8"))
        traded = sorted({actor["instrument"] for actor in strategy["actors"]})
        feeds = {str(feed["instrument"]) for feed in strategy.get("feeds", [])}
        fills_csv = directory / "fills.csv"
        states_csv = directory / "states.csv"
        spec = {
            "strategy_path": str(strategy_path),
            "market_data_root": str(self.venue.data_root),
            "instruments": sorted(feeds | set(traded)),
            "start_ns": start_ns,
            "default_tick_size": 1e-06,
            "init_ns": start_ns - warmup_seconds * NS,
            # One simulator per instrument the Strategy trades, with its venue's delays.
            "simulators": [{"instrument": name, **self.venues[venue_of(name)]["simulator"]} for name in traded],
            "tick_sizes": {name: self.markets[name]["tick_size"] for name in traded},
            "size_steps": {name: self.markets[name]["size_step"] for name in traded},
            "min_order_notionals": {name: self.markets[name]["min_order_notional"] for name in traded},
            "fees_bps": {name: self.venues[venue_of(name)]["fees_bps"] for name in traded},
            "starting_positions": {name: positions[name] for name in traded if positions.get(name)},
            "output": {
                "fills_csv": str(fills_csv),
                "states_csv": str(states_csv),
                "summary_json": str(directory / "summary.json"),
            },
        }
        config = directory / "simulation.json"
        back = 0
        while (stop_ns := self.venue.covered_ns(spec["instruments"], end_ns - back)) - start_ns >= NS // 10:
            spec["end_ns"] = stop_ns
            back = back + END_STEP_NS if back < END_STEPS * END_STEP_NS else 2 * back
            config.write_text(json.dumps(spec, indent=1), encoding="utf-8")
            done = subprocess.run(
                [str(self.venue.builds.directory(build) / "strategy_simulation"), "--config", str(config)],
                capture_output=True,
                text=True,
                env={**os.environ, "MARKET_DATA_PROVENANCE_PATH": str(directory / "source_manifest.json")},
                check=False,
            )
            if done.returncode == 0:
                return self._read_run(fills_csv, states_csv)
            if done.returncode == -9:
                raise VenueError(
                    "the Strategy was killed while it ran, most likely for the memory it needs:"
                    " trading or reading fewer instruments, or a shorter warm-up, needs less"
                )
            if "fill count mismatch" not in done.stderr:
                raise VenueError("the Strategy failed to run:\n" + done.stderr.strip()[-3000:])
        return {"fills": [], "states": []}

    @staticmethod
    def _read_run(fills_csv: Path, states_csv: Path) -> dict[str, Any]:
        with fills_csv.open(encoding="utf-8") as handle:
            fills = [
                {
                    "ts": int(row["timestamp"]),
                    "instrument": row["instrument"],
                    "side": row["side"],
                    "price": float(row["price"]),
                    "quantity": float(row["quantity"]),
                    "fee": float(row["fee_quote"] or 0.0),
                }
                for row in csv.DictReader(handle)
            ]
        fills.sort(key=lambda fill: fill["ts"])
        with states_csv.open(encoding="utf-8") as handle:
            states = [row["state"] for row in csv.DictReader(handle)]
        return {"fills": fills, "states": states}

    def smoke_test(
        self, strategy: dict[str, Any], warmup_seconds: int, at_ns: int, build: str | None
    ) -> dict[str, Any]:
        """Run the Strategy over the last minutes the agent has already seen."""
        self.smoke_tests += 1
        directory = self.run_dir / "smoke" / f"{self.smoke_tests:03d}"
        directory.mkdir(parents=True, exist_ok=True)
        path = directory / "strategy.json"
        path.write_text(json.dumps(strategy), encoding="utf-8")
        result = self._simulate(directory, path, at_ns - SMOKE_TEST_SECONDS * NS, at_ns, warmup_seconds, {}, build)
        return {
            "window_seconds": SMOKE_TEST_SECONDS,
            "fills": len(result["fills"]),
            "states": result["states"],
        }

    def _segment(
        self, deployment: dict[str, Any], positions: dict[str, float], end_ns: int, closed: bool
    ) -> dict[str, Any]:
        key = (deployment["id"], tuple(sorted(positions.items())), end_ns)
        if key in self.segment_cache:
            return self.segment_cache[key]
        result = self._simulate(
            self.run_dir / "segments" / f"{deployment['id']:03d}",
            Path(deployment["strategy_path"]),
            deployment["effective_ns"],
            end_ns,
            deployment["warmup_seconds"],
            positions,
            deployment.get("build"),
        )
        if closed:
            self.segment_cache[key] = result
        return result

    # ---- books ----------------------------------------------------------

    def _books(self, instrument: str, end_ns: int) -> list[Book]:
        """The instrument's top `LEVELS` bids and asks each whole second, then at `end_ns`.

        Only the seconds since the last call are read; the book at `end_ns`
        is not kept, so a session scored again prices every close alike.
        """
        end_ns = self.venue.covered_ns([instrument], end_ns)
        last = self.book_reads.get(instrument)
        if last is not None and last[0] == end_ns:
            return last[1]
        kept = self.books.setdefault(instrument, [])
        start_ns = kept[-1][0] if kept else self.venue.live_start_ns - 60 * NS
        if end_ns <= start_ns:
            return kept
        directory = self.run_dir / "books" / instrument
        directory.mkdir(parents=True, exist_ok=True)
        # `parse_books` reads this column order.
        fields = [
            BookField(instrument, side=side, field=field, level=level)
            for level in range(LEVELS)
            for side in ("bid", "ask")
            for field in ("price", "quantity")
        ]
        spec = SignalSamplingSpec(
            signals=fields,
            output_signals=fields,
            samplers=[ClockSampler(1000), EndSampler()],
            init_ts=start_ns - BOOK_WARMUP_NS,
            start_ts=start_ns,
            end_ts=end_ns,
        ).to_dict()
        # Columns: timestamp, one per sampler, then the output Signals in order.
        text = self.venue.run_sampling(spec, directory)
        rows = [book for book in parse_books(text) if book[0] > start_ns or not kept]
        whole = [book for book in rows if book[0] % NS == 0]
        if whole:
            lines = text.splitlines()
            stamps = {str(book[0]) for book in whole}
            samples = directory / "samples.csv"
            with samples.open("a", encoding="utf-8") as handle:
                if handle.tell() == 0:
                    handle.write(lines[0] + "\n")
                handle.writelines(line + "\n" for line in lines[1:] if line.split(",", 1)[0] in stamps)
            kept.extend(whole)
        if not kept and not rows:
            raise VenueError(f"no book for {instrument}")
        books = kept + [book for book in rows[-1:] if book[0] % NS != 0]
        self.book_reads[instrument] = (end_ns, books)
        return books

    # ---- account --------------------------------------------------------

    @staticmethod
    def _entry(account: dict[str, Any], instrument: str) -> dict[str, Any]:
        return account["instruments"].setdefault(
            instrument,
            {"position": 0.0, "cash": 0.0, "fees": 0.0, "volume_usd": 0.0, "max_abs_position": 0.0, "fills": 0},
        )

    def _close_all(self, account: dict[str, Any], at_ns: int, reason: str) -> None:
        """Close every position at the book: walking the far side of the last book seen at `at_ns`."""
        for instrument, entry in account["instruments"].items():
            position = entry["position"]
            entry["position"] = 0.0
            if abs(position) < 1e-12:
                continue
            price = close_price(book_at(self._books(instrument, account["at_ns"]), at_ns), position)
            fee = abs(position) * price * self.taker_bps(instrument) / 10_000
            entry["cash"] += position * price - fee
            entry["fees"] += fee
            entry["volume_usd"] += abs(position) * price
            account["fills"].append(
                {
                    "ts": at_ns,
                    "instrument": instrument,
                    "side": "sell" if position > 0 else "buy",
                    "price": price,
                    "quantity": abs(position),
                    "fee": fee,
                    "position_after": 0.0,
                    "deployment": None,
                    "kind": reason,
                }
            )

    def _apply_fills(self, account: dict[str, Any], deployment: dict[str, Any], fills: list) -> int | None:
        """Book a segment's fills; stop at the first one past its instrument's position limit."""
        for fill in fills:
            entry = self._entry(account, fill["instrument"])
            signed = fill["quantity"] if fill["side"] == "buy" else -fill["quantity"]
            entry["position"] += signed
            entry["cash"] -= signed * fill["price"] + fill["fee"]
            entry["fees"] += fill["fee"]
            entry["volume_usd"] += fill["quantity"] * fill["price"]
            entry["max_abs_position"] = max(entry["max_abs_position"], abs(entry["position"]))
            entry["fills"] += 1
            account["fills"].append(
                {**fill, "position_after": entry["position"], "deployment": deployment["id"], "kind": "fill"}
            )
            if abs(entry["position"]) > self.markets[fill["instrument"]]["max_position"] + 1e-9:
                return fill["ts"] + 1
        return None

    def at(self, at_ns: int, *, liquidate: bool = False) -> dict[str, Any]:
        """Replay every deployment up to `at_ns`."""
        with self.venue.lock:
            if self.cache is not None:
                made, cached_ns, liquidated, account = self.cache
                fresh = time.time() - made < ACCOUNT_CACHE_SECONDS
                if fresh and cached_ns <= at_ns and liquidated == liquidate:
                    return account
            account = {
                "at_ns": at_ns,
                "instruments": {},
                "position_limit_liquidations": 0,
                "fills": [],
                "active": None,
                "strategy_state": None,
                "strategy_error": None,
            }
            index = 0
            while index < len(self.deployments):
                deployment = self.deployments[index]
                start_ns = deployment["effective_ns"]
                if start_ns >= at_ns:
                    break
                later = self.deployments[index + 1] if index + 1 < len(self.deployments) else None
                closed = later is not None and later["effective_ns"] < at_ns
                end_ns = later["effective_ns"] if closed else at_ns
                account["active"] = deployment
                account["strategy_state"] = account["strategy_error"] = None
                if deployment["kind"] in ("flatten", "position_limit"):
                    if deployment["kind"] == "position_limit":
                        account["position_limit_liquidations"] += 1
                    self._close_all(account, start_ns, deployment["kind"])
                elif deployment["kind"] == "strategy" and end_ns - start_ns >= NS // 10:
                    key = deployment["id"]
                    # One already found to pass a position limit is not run again.
                    found = self.breached.get(key) if closed else None
                    segment = found or self.failed.get(key)
                    if segment is None:
                        positions = {name: entry["position"] for name, entry in account["instruments"].items()}
                        try:
                            segment = self.last_good[key] = self._segment(deployment, positions, end_ns, closed)
                        except VenueError as error:
                            # The Strategy passed its smoke test and then could not be run. It
                            # counts as stopped where it was last seen running, and stays so.
                            kept = self.last_good.get(key, {"fills": [], "states": []})
                            segment = self.failed[key] = {
                                "fills": kept["fills"],
                                "states": [*kept["states"], "failed"],
                                "error": str(error),
                            }
                    account["strategy_state"] = segment["states"][-1] if segment["states"] else None
                    account["strategy_error"] = segment.get("error")
                    breach_ns = self._apply_fills(account, deployment, segment["fills"])
                    if breach_ns is not None and not found:
                        self.breached[key] = segment
                        self.add_deployment("position_limit", breach_ns)
                index += 1
            if liquidate:
                self._close_all(account, at_ns, "session_end")
            for instrument, entry in account["instruments"].items():
                book = book_at(self._books(instrument, at_ns), at_ns)
                entry["bid"], entry["ask"] = book[1][0][0], book[2][0][0]
                # An open position is worth what closing it now would leave.
                position = entry["position"]
                entry["pnl"] = entry["cash"]
                if abs(position) > 1e-12:
                    price = close_price(book, position)
                    entry["pnl"] += position * price - abs(position) * price * self.taker_bps(instrument) / 10_000
            account["pnl"] = sum(entry["pnl"] for entry in account["instruments"].values())
            self.cache = (time.time(), at_ns, liquidate, account)
            return account
