"""The rocket-emoji-bench venue: a recorded session served as if it were live.

The venue holds the recorded market data and the account. An agent deploys
Strategy configs to it over HTTP; the venue answers every question about the
account (`account.py`) by running `strategy_simulation` over the recorded
data from each deployment's start up to "now", where now is the session start
plus the wall time elapsed. Nothing past now is ever read on the agent's
behalf, and the recorded segments reach the agent's own data root only once
they have ended.

The score is the cash left after closing every final position at the
recorded book.
"""

from __future__ import annotations

import argparse
from collections.abc import Iterable
import csv
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import time
from typing import Any

from account import Account, VenueError, utc
from builds import BuildError, Builds
import taskfile
from taskfile import NS

DEFAULT_WARMUP_SECONDS = 300
SNAPSHOT_SECONDS = 60
SAMPLING_SPEC_KEYS = {
    "samplers",
    "signals",
    "output_signals",
    "lookaheads",
    "feeds",
    "feed_settings",
    "init_ts",
    "start_ts",
    "end_ts",
    "name",
}
FILL_COLUMNS = [
    "time", "timestamp", "instrument", "kind", "deployment", "side", "price", "quantity", "fee_usd", "position_after",
]


def parse_ts(value: Any) -> int:
    """Nanoseconds from an integer, its digits, or an ISO 8601 time (UTC if it names no zone)."""
    try:
        if isinstance(value, int) or value.isdigit():
            return int(value)
        parsed = datetime.fromisoformat(value)
    except (AttributeError, ValueError) as error:
        raise VenueError(f"bad timestamp: {value!r}") from error
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return int(parsed.replace(microsecond=0).timestamp()) * NS + parsed.microsecond * 1000


def fill_view(fill: dict[str, Any]) -> dict[str, Any]:
    return {
        "time": utc(fill["ts"]),
        "timestamp": fill["ts"],
        "instrument": fill["instrument"],
        "kind": fill["kind"],
        "deployment": fill["deployment"],
        "side": fill["side"],
        "price": fill["price"],
        "quantity": fill["quantity"],
        "fee_usd": round(fill["fee"], 6),
        "position_after": round(fill["position_after"], 8),
    }


def totals(account: dict[str, Any]) -> dict[str, Any]:
    """The whole account's numbers: every instrument's, added up."""
    entries = account["instruments"].values()
    return {
        "pnl_usd": round(account["pnl"], 2),
        "fills": sum(entry["fills"] for entry in entries),
        "volume_usd": round(sum(entry["volume_usd"] for entry in entries), 2),
        "fees_usd": round(sum(entry["fees"] for entry in entries), 2),
        "position_limit_liquidations": account["position_limit_liquidations"],
    }


def numbers(entry: dict[str, Any]) -> dict[str, Any]:
    """One instrument's numbers."""
    return {
        "pnl_usd": round(entry["pnl"], 2),
        "fills": entry["fills"],
        "volume_usd": round(entry["volume_usd"], 2),
        "fees_usd": round(entry["fees"], 2),
        "max_abs_position": round(entry["max_abs_position"], 8),
    }


class Venue:
    def __init__(
        self,
        task: dict[str, Any],
        run_dir: Path,
        data_root: Path,
        agent_data_root: Path,
        bin_dir: Path,
        signals_crate: Path,
    ) -> None:
        self.task = task
        self.run_dir = run_dir
        self.data_root = data_root
        self.agent_data_root = agent_data_root
        self.builds = Builds(signals_crate, bin_dir, run_dir / "builds")
        self.live_start_ns: int = task["live_start_ns"]
        self.live_end_ns: int = task["live_end_ns"]

        self.lock = threading.RLock()
        self.sampling_slots = threading.Semaphore(2)
        self.opened_wall = time.time()
        self.started_wall: float | None = None
        self.started_by = "deadline"
        self.fast_forward = False
        self.samples = 0
        self.account = Account(self)

        # Each instrument's recorded segments, as (start, end).
        self.recorded: dict[str, list[tuple[int, int]]] = {}
        self.segments = sorted(self._recorded_segments())
        self.released = 0
        self.release_segments()

    # ---- clock ----------------------------------------------------------

    def live_start_wall(self) -> float | None:
        if self.started_wall is not None:
            return self.started_wall
        deadline = self.opened_wall + self.task["research_seconds"]
        return deadline if time.time() >= deadline else None

    def now_ns(self) -> int:
        """The latest recorded instant the agent may see."""
        if self.fast_forward:
            return self.live_end_ns
        started = self.live_start_wall()
        if started is None:
            return self.live_start_ns
        elapsed = int((time.time() - started) * NS)
        return min(self.live_end_ns, self.live_start_ns + elapsed)

    def phase(self) -> str:
        if self.now_ns() >= self.live_end_ns:
            return "done"
        return "research" if self.live_start_wall() is None else "live"

    def clock(self) -> dict[str, Any]:
        phase = self.phase()
        now = self.now_ns()
        clock: dict[str, Any] = {"phase": phase, "market_time": utc(now), "market_time_ns": now}
        if phase == "research":
            left = self.opened_wall + self.task["research_seconds"] - time.time()
            clock["research_seconds_left"] = round(max(0.0, left), 1)
        clock["live_seconds_left"] = round((self.live_end_ns - now) / NS, 1)
        return clock

    def start(self) -> dict[str, Any]:
        with self.lock:
            if self.phase() != "research":
                raise VenueError("the live session has already started")
            self.started_wall = time.time()
            self.started_by = "agent"
            return self.clock()

    # ---- market data release -------------------------------------------

    def _recorded_segments(self) -> list[tuple[int, Path]]:
        """This task's recordings under the data root, which may hold other markets and
        older history. Refuses to open on one that stops before the live session does."""
        directories = {name: market["data"] for name, market in self.task["markets"].items()}
        directories.update(self.task["reference_instruments"])
        found = []
        for instrument, directory in directories.items():
            windows = self.recorded[instrument] = []
            for path in (self.data_root / directory).rglob("*"):
                if not path.is_file() or ".part" in path.suffixes:
                    # A directory, or a download in progress.
                    continue
                start, _, end = path.stem.partition("_")
                if path.suffix == ".avro" and start.isdigit() and end.isdigit():
                    windows.append((int(start), int(end)))
                    if int(end) > self.task["history_start_ns"]:
                        found.append((int(end), path))
                else:
                    # Sidecars carry no market data, so they are visible from the start.
                    found.append((0, path))
            last = max((end for _, end in windows), default=0)
            if last < self.live_end_ns:
                raise SystemExit(
                    f"{instrument}: the recording under {self.data_root / directory} ends at"
                    f" {utc(last) if last else 'nothing'}, before the live session does"
                    f" ({utc(self.live_end_ns)}); fetch more or lower live_hours"
                )
        return found

    def covered_ns(self, instruments: Iterable[str], at_ns: int) -> int:
        """The latest instant up to `at_ns` that all these instruments' segments cover.

        A recorder that reconnects leaves some seconds between two segments, and
        Monte refuses a replay that ends in such a gap.
        """
        windows = [self.recorded[name] for name in instruments if name in self.recorded]
        while True:
            covered = min(
                (max((end for start, end in spans if start <= at_ns), default=at_ns) for spans in windows),
                default=at_ns,
            )
            if covered >= at_ns:
                return at_ns
            at_ns = covered

    def release_segments(self) -> None:
        """Link every segment that has ended by now into the agent's data root."""
        now = self.now_ns()
        with self.lock:
            while self.released < len(self.segments) and self.segments[self.released][0] <= now:
                source = self.segments[self.released][1]
                target = self.agent_data_root / source.relative_to(self.data_root)
                target.parent.mkdir(parents=True, exist_ok=True)
                if not target.exists():
                    os.link(source, target)
                self.released += 1

    # ---- deployments ----------------------------------------------------

    def deploy(self, strategy: Any, warmup_seconds: Any, signals: Any = None) -> dict[str, Any]:
        self.account.check(strategy)
        if warmup_seconds is None:
            warmup_seconds = DEFAULT_WARMUP_SECONDS
        max_warmup = self.task["max_warmup_seconds"]
        if not isinstance(warmup_seconds, int | float) or not 0 <= warmup_seconds <= max_warmup:
            raise VenueError(f"warmup_seconds must be between 0 and {max_warmup}")

        # Compiled outside the lock: a build can take a while.
        build = self.builds.build(signals)
        with self.lock:
            phase = self.phase()
            if phase == "done":
                raise VenueError("the live session is over")
            smoke = self.account.smoke_test(strategy, int(warmup_seconds), self.now_ns(), build)
            # The smoke test took wall time; the Strategy starts when it is accepted.
            effective_ns = self.now_ns()
            if self.phase() == "done":
                raise VenueError("the live session is over")
            deployment = self.account.add_deployment(
                "strategy", effective_ns, strategy=strategy, warmup_seconds=int(warmup_seconds), build=build
            )
            return {
                "deployment": deployment["id"],
                "signals_build": build,
                "starts_at": utc(effective_ns),
                "starts": "when the live session starts" if phase == "research" else "now",
                "smoke_test": smoke,
            }

    def halt(self, kind: str) -> dict[str, Any]:
        """`stop` leaves the positions; `flatten` closes them at the book."""
        with self.lock:
            if self.phase() != "live":
                raise VenueError(f"{kind} is only possible during the live session")
            deployment = self.account.add_deployment(kind, self.now_ns())
            return {"deployment": deployment["id"], "at": utc(deployment["effective_ns"])}

    def save_deployments(self) -> None:
        payload = {
            "opened_wall": self.opened_wall,
            "started_wall": self.live_start_wall(),
            "started_by": self.started_by,
            "deployments": self.account.deployments,
        }
        self.run_dir.mkdir(parents=True, exist_ok=True)
        (self.run_dir / "deployments.json").write_text(json.dumps(payload, indent=1), encoding="utf-8")

    # ---- signal sampling ------------------------------------------------

    def run_sampling(self, spec: dict[str, Any], directory: Path, build: str | None = None) -> str:
        spec_path = directory / "spec.json"
        output = directory / "output.csv"
        spec_path.write_text(json.dumps(spec), encoding="utf-8")
        done = subprocess.run(
            [
                str(self.builds.directory(build) / "signal_sampling"),
                "--spec",
                str(spec_path),
                "--output-path",
                str(output),
                "--market-data-root",
                str(self.data_root),
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        if done.returncode != 0:
            raise VenueError("signal sampling failed:\n" + done.stderr.strip()[-3000:])
        return output.read_text(encoding="utf-8")

    def sample(self, spec: Any, signals: Any = None) -> str:
        """Signal sampling over the venue's data, never past now."""
        if not isinstance(spec, dict):
            raise VenueError("send a signal sampling spec: the JSON of `SignalSamplingSpec(...).to_json()`")
        spec = {key: value for key, value in spec.items() if key in SAMPLING_SPEC_KEYS and value is not None}
        for key in ("init_ts", "start_ts", "end_ts"):
            if key in spec:
                spec[key] = parse_ts(spec[key])
        text = json.dumps(spec)
        now = self.covered_ns([name for name in self.recorded if name in text], self.now_ns())
        end_ns = spec["end_ts"] = min(spec.get("end_ts", now), now)
        if "start_ts" not in spec:
            raise VenueError("the spec needs a start_ts")
        if spec["start_ts"] >= end_ns:
            raise VenueError(f"start_ts is not before the end, {utc(end_ns)}")
        with self.lock:
            self.samples += 1
            directory = self.run_dir / "samples" / f"{self.samples:04d}"
        directory.mkdir(parents=True, exist_ok=True)
        build = self.builds.build(signals)
        with self.sampling_slots:
            return self.run_sampling(spec, directory, build)

    # ---- views ----------------------------------------------------------

    def status(self) -> dict[str, Any]:
        with self.lock:
            status = self.clock()
            if status["phase"] == "research":
                pending = [d for d in self.account.deployments if d["kind"] == "strategy"]
                status["deployed"] = (
                    f"deployment {pending[-1]['id']} starts with the live session" if pending else None
                )
                return status
            account = self.account.at(self.now_ns(), liquidate=status["phase"] == "done")
            active = account["active"]
            status.update(totals(account))
            status.update(
                {
                    "active_deployment": active
                    and {"id": active["id"], "kind": active["kind"], "since": utc(active["effective_ns"])},
                    "strategy_state": account["strategy_state"],
                    # Set when the Strategy could not be run any further; deploy again to resume.
                    "strategy_error": account["strategy_error"],
                    # Every instrument traded so far.
                    "instruments": {
                        name: {
                            "position": round(entry["position"], 8),
                            "position_limit": self.task["markets"][name]["max_position"],
                            **numbers(entry),
                            "best_bid": entry["bid"],
                            "best_ask": entry["ask"],
                        }
                        for name, entry in account["instruments"].items()
                    },
                    "last_fills": [fill_view(fill) for fill in account["fills"][-5:]],
                }
            )
            return status

    def fills_csv(self) -> str:
        with self.lock:
            if self.phase() == "research":
                raise VenueError("the live session has not started")
            account = self.account.at(self.now_ns(), liquidate=self.phase() == "done")
            rows = [fill_view(fill) for fill in account["fills"]]
        out = io.StringIO()
        writer = csv.DictWriter(out, fieldnames=FILL_COLUMNS)
        writer.writeheader()
        writer.writerows(rows)
        return out.getvalue()

    def finalize(self) -> dict[str, Any]:
        """Score the session. Past this point the rest of it needs no agent."""
        with self.lock:
            self.fast_forward = True
            self.release_segments()
            final = self.account.at(self.live_end_ns, liquidate=True)
            closed = {
                fill["instrument"]: fill["quantity"] if fill["side"] == "sell" else -fill["quantity"]
                for fill in final["fills"]
                if fill["kind"] == "session_end"
            }
            strategies = [d for d in self.account.deployments if d["kind"] == "strategy"]
            result = {
                "task": self.task["name"],
                **totals(final),
                "strategy_deployments": len(strategies),
                # Strategies that passed their smoke test and later could not be run.
                "strategy_failures": [failure["error"][:300] for failure in self.account.failed.values()],
                "live_started_by": self.started_by,
                "research_seconds_used": round((self.live_start_wall() or time.time()) - self.opened_wall, 1),
                "instruments": {
                    name: {
                        **numbers(entry),
                        "position_before_final_close": round(closed.get(name, 0.0), 8),
                    }
                    for name, entry in final["instruments"].items()
                },
            }
            self.save_deployments()
            (self.run_dir / "fills.csv").write_text(self.fills_csv(), encoding="utf-8")
            (self.run_dir.parent / "result.json").write_text(json.dumps(result, indent=1), encoding="utf-8")
            return result

    def snapshot(self) -> None:
        """Work out the account and write it to `status.json`.

        A Strategy that later fails counts as stopped where it was last seen
        running, so the venue looks on its own and not only when asked.
        """
        (self.run_dir / "status.json").write_text(json.dumps(self.status()), encoding="utf-8")


def make_handler(venue: Venue, admin_token: str) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: Any) -> None:
            sys.stderr.write(f"{utc(time.time_ns())} {self.command} {self.path} {args[1] if len(args) > 1 else ''}\n")

        def _send(self, status: int, body: Any, content_type: str = "application/json") -> None:
            data = (body if isinstance(body, str) else json.dumps(body, indent=1) + "\n").encode()
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def _body(self) -> Any:
            length = int(self.headers.get("Content-Length") or 0)
            if not length:
                return {}
            try:
                return json.loads(self.rfile.read(length))
            except json.JSONDecodeError as error:
                raise VenueError(f"the request body is not JSON: {error}") from error

        def _route(self) -> None:
            route = (self.command, self.path.split("?")[0])
            if route == ("GET", "/status"):
                self._send(200, venue.status())
            elif route == ("GET", "/fills"):
                self._send(200, venue.fills_csv(), "text/csv")
            elif route == ("POST", "/start"):
                self._send(200, venue.start())
            elif route == ("POST", "/deploy"):
                body = self._body()
                self._send(200, venue.deploy(body.get("strategy"), body.get("warmup_seconds"), body.get("signals")))
            elif route in (("POST", "/stop"), ("POST", "/flatten")):
                self._send(200, venue.halt(route[1][1:]))
            elif route == ("POST", "/sample"):
                body = self._body()
                self._send(200, venue.sample(body.get("spec"), body.get("signals")), "text/csv")
            elif route == ("POST", "/finalize"):
                if self.headers.get("X-Admin-Token") != admin_token:
                    raise VenueError("the session is scored when it ends")
                self._send(200, venue.finalize())
            else:
                self._send(404, {"error": f"no such endpoint: {self.command} {self.path}"})

        def _handle(self) -> None:
            try:
                self._route()
            except (VenueError, BuildError) as error:
                self._send(400, {"error": str(error)})
            except Exception as error:  # noqa: BLE001 - report, keep serving
                self._send(500, {"error": f"venue failure: {error!r}"})

        do_GET = _handle
        do_POST = _handle

    return Handler


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--task", type=Path, required=True)
    parser.add_argument("--run-dir", type=Path, required=True)
    parser.add_argument("--data-root", type=Path, required=True)
    parser.add_argument("--agent-data-root", type=Path, required=True)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--signals-crate", type=Path, required=True, help="the venue's own copy of the Signals crate")
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--host", required=True)
    args = parser.parse_args()

    task = taskfile.load(args.task)
    run_dir = args.run_dir.resolve()
    agent_data_root = args.agent_data_root.resolve()
    run_dir.mkdir(parents=True, exist_ok=True)
    agent_data_root.mkdir(parents=True, exist_ok=True)
    # Read once and dropped, so nothing the venue runs for the agent inherits it.
    admin_token = os.environ.pop("RB_ADMIN_TOKEN")
    venue = Venue(
        task, run_dir, args.data_root.resolve(), agent_data_root, args.bin_dir.resolve(), args.signals_crate.resolve()
    )

    def release_loop() -> None:
        while True:
            time.sleep(2)
            venue.release_segments()

    def snapshot_loop() -> None:
        while not venue.fast_forward:
            try:
                venue.snapshot()
            except Exception as error:  # noqa: BLE001 - a snapshot must never stop the venue
                print(f"snapshot failed: {error}", flush=True)
            time.sleep(SNAPSHOT_SECONDS)

    threading.Thread(target=release_loop, daemon=True).start()
    threading.Thread(target=snapshot_loop, daemon=True).start()
    server = ThreadingHTTPServer((args.host, args.port), make_handler(venue, admin_token))
    print(f"venue ready on {args.host}:{args.port}", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
