"""The processes behind `monte paper`, and the strategy they run.

One NATS server carries prices from the recorders to LiveViewer and the bot. The
bot always runs with `--live-sim`: its orders go to a local simulator, never to a
venue, and it is given no keys.
"""

from __future__ import annotations

from collections.abc import Callable, Mapping
import csv
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile
import threading
import time
from typing import Any
import urllib.request

from monte.paper.nats import nats_request
from monte.paper.orders import OrderHistory

TRADED_INSTRUMENT = "HYPERLIQUID.MONUSDCP"
# Instrument -> its venue, as `recorder` names it, and the venue's name for it.
STREAMS = {
    "HYPERLIQUID.MONUSDCP": ("hyperliquid", {"coin": "MON"}),
    "COINBASE.MONUSD": ("coinbase", {"product_id": "MON-USD"}),
}
BINARIES = ("monte_bot", "live_viewer", "recorder")
STRATEGY_ID = "Strategy:paper"
# `--live-sim` appends `_sim` so a paper run cannot pass for a live one.
STATUS_STRATEGY_ID = f"{STRATEGY_ID}_sim"
CONTROL_SUBJECT = "strategy.strategy_paper_sim.control"
# Slower than the 225 ms measured from a Tokyo server: a laptop is farther away.
LATENCY_MS = 400
STARTER_PATH = Path(__file__).with_name("starter_strategy.json")
RESTART_SECONDS = 5.0
STOP_SECONDS = 10.0
CANCEL_SECONDS = 3.0


class StrategyError(ValueError):
    """The strategy cannot run; the message says why."""


def parse_strategy(text: str) -> dict[str, Any]:
    """Check what the bot's own validation cannot: that `monte paper` supports it."""
    try:
        strategy = json.loads(text)
    except json.JSONDecodeError as error:
        raise StrategyError(f"Not valid JSON: {error.msg} at line {error.lineno}, column {error.colno}.") from error
    if not isinstance(strategy, dict):
        raise StrategyError("A strategy must be a JSON object.")
    traded = {instrument for instrument in _instruments(strategy.get("actors"))}
    if not traded:
        raise StrategyError("The strategy has no actor with an instrument to trade.")
    if traded != {TRADED_INSTRUMENT}:
        raise StrategyError(f"monte paper trades only {TRADED_INSTRUMENT}, not {_names(traded - {TRADED_INSTRUMENT})}.")
    missing = (_instruments(strategy.get("signals")) | _instruments(strategy.get("feeds"))) - set(STREAMS)
    if missing:
        raise StrategyError(f"No live prices for {_names(missing)}. Available: {_names(set(STREAMS))}.")
    return strategy


def _instruments(items: Any) -> set[str]:
    if not isinstance(items, list):
        return set()
    return {str(item["instrument"]) for item in items if isinstance(item, dict) and "instrument" in item}


def _names(instruments: set[str]) -> str:
    return ", ".join(sorted(instruments))


def runtime_config() -> dict[str, Any]:
    return {
        "strategy_id": STRATEGY_ID,
        "venue": {
            "type": "Hyperliquid",
            "instrument": TRADED_INSTRUMENT,
            "native_id": "MON",
            "tick_size": 0.000001,
            "leverage": 1,
            "max_order_quantity": 1_000_000,
            "max_order_quote_notional": 10_000,
        },
    }


def sim_config(position: float) -> dict[str, Any]:
    return {
        "default_alo_submit_latency_ms": LATENCY_MS,
        "default_non_alo_submit_latency_ms": LATENCY_MS,
        "default_cancel_latency_ms": LATENCY_MS,
        "min_order_notionals": {TRADED_INSTRUMENT: 10.0},
        "size_steps": {TRADED_INSTRUMENT: 1.0},
        "starting_positions": {TRADED_INSTRUMENT: position},
    }


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Process:
    """A child process whose output goes to a log file."""

    def __init__(self, name: str, command: list[str], env: Mapping[str, str], log_path: Path) -> None:
        self.name = name
        self.command = command
        self.env = dict(env)
        self.log_path = log_path
        self.popen: subprocess.Popen[bytes] | None = None
        self.started_at = 0.0

    def start(self) -> None:
        with self.log_path.open("ab") as log:
            # Its own session, so Ctrl-C reaches only `monte paper`, which then
            # stops the bot before the prices it depends on.
            self.popen = subprocess.Popen(
                self.command, env=self.env, stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True
            )
        self.started_at = time.monotonic()

    @property
    def running(self) -> bool:
        return self.popen is not None and self.popen.poll() is None

    def stop(self) -> None:
        if self.popen is None:
            return
        if self.running:
            self.popen.send_signal(signal.SIGINT)
            try:
                self.popen.wait(STOP_SECONDS)
            except subprocess.TimeoutExpired:
                self.popen.kill()
        self.popen.wait()

    def log_tail(self, lines: int = 3) -> str:
        try:
            text = self.log_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            return ""
        return "\n".join(text.strip().splitlines()[-lines:])


class PaperSession:
    """Runs the price streams throughout, and the bot while the user wants it."""

    def __init__(
        self,
        data_dir: Path,
        binaries: Mapping[str, Path],
        nats_binary: Path,
        *,
        fetch_state: Callable[[str], dict[str, Any]] | None = None,
        request: Callable[[int, str, dict[str, Any]], dict[str, Any]] = nats_request,
    ) -> None:
        self.data_dir = data_dir
        self.binaries = binaries
        self.nats_port = free_port()
        self.viewer_port = free_port()
        self.strategy_path = data_dir / "strategy.json"
        self._fetch_state = fetch_state or _fetch_json
        self._request = request
        self._lock = threading.RLock()
        self._bot: Process | None = None
        self._bot_dir = data_dir
        self._last_status: dict[str, Any] = {}
        # What earlier runs of the bot left behind; each run counts from zero.
        self._position = 0.0
        self._totals = {"pnl": 0.0, "fills": 0}
        self._orders = OrderHistory()
        self._closing = threading.Event()
        for name in ("market_data", "logs", "runs"):
            (data_dir / name).mkdir(parents=True, exist_ok=True)
        self.streams = self._stream_processes(nats_binary)

    @property
    def nats_url(self) -> str:
        return f"nats://127.0.0.1:{self.nats_port}"

    @property
    def viewer_url(self) -> str:
        return f"http://127.0.0.1:{self.viewer_port}"

    def _stream_processes(self, nats_binary: Path) -> list[Process]:
        logs = self.data_dir / "logs"
        env = os.environ | {
            "NATS_URL": self.nats_url,
            "MARKET_DATA_NATS_URL": self.nats_url,
            "MARKET_DATA_ROOT": str(self.data_dir / "market_data"),
            "MARKET_DATA_SEGMENT_SPOOL": "none",
            "LIVE_VIEWER_BIND": f"127.0.0.1:{self.viewer_port}",
        }
        processes = [
            Process("nats", [str(nats_binary), "-a", "127.0.0.1", "-p", str(self.nats_port)], env, logs / "nats.log"),
            Process("live_viewer", [str(self.binaries["live_viewer"])], env, logs / "live_viewer.log"),
        ]
        recorded: dict[str, list[dict[str, str]]] = {}
        for venue, entry in STREAMS.values():
            recorded.setdefault(venue, []).append(entry)
        for venue, entries in recorded.items():
            instruments = self.data_dir / f"{venue}_instruments.json"
            instruments.write_text(json.dumps({"instruments": entries}, indent=2) + "\n", encoding="utf-8")
            processes.append(
                Process(
                    f"{venue} recorder",
                    [str(self.binaries["recorder"]), venue],
                    env | {"MARKET_DATA_RECORDED_INSTRUMENTS": str(instruments)},
                    logs / f"{venue}_recorder.log",
                )
            )
        return processes

    # Price streams

    def open(self) -> None:
        nats, *others = self.streams
        nats.start()
        deadline = time.monotonic() + 10
        while not _accepts_connections(self.nats_port):
            if not nats.running or time.monotonic() > deadline:
                raise SystemExit(f"The NATS server did not start:\n{nats.log_tail()}")
            time.sleep(0.05)
        for process in others:
            process.start()
        threading.Thread(target=self._watch_streams, daemon=True).start()

    def _watch_streams(self) -> None:
        while not self._closing.wait(1.0):
            for process in self.streams:
                if not process.running and time.monotonic() - process.started_at > RESTART_SECONDS:
                    with self._lock:
                        if not self._closing.is_set():
                            process.start()

    def close(self) -> None:
        self._closing.set()
        with self._lock:
            self.stop()
            for process in reversed(self.streams):
                process.stop()

    # The strategy

    def strategy_text(self) -> str:
        path = self.strategy_path if self.strategy_path.is_file() else STARTER_PATH
        return path.read_text(encoding="utf-8")

    def validate(self, text: str) -> None:
        """Raise `StrategyError` unless the bot accepts the strategy."""
        parse_strategy(text)
        # Its own directory: the page checks edits while Apply checks its own.
        with tempfile.TemporaryDirectory(prefix="monte-paper-") as tmp:
            self._write_run_files(Path(tmp), text, 0.0)
            # Assembles the bot and exits before connecting. Unlike `--dry-run`,
            # this also checks the strategy against the simulator's size rules.
            command = [*self._simulation_command(Path(tmp)), "--max-messages", "0"]
            result = subprocess.run(command, capture_output=True, text=True)
        if result.returncode != 0:
            raise StrategyError((result.stderr or result.stdout).strip() or "The bot rejected the strategy.")

    def start(self, text: str) -> None:
        """Run the strategy, replacing any running one and keeping its position."""
        self.validate(text)
        with self._lock:
            if self._closing.is_set():
                raise StrategyError("monte paper is shutting down.")
            self.stop()
            self.strategy_path.write_text(text, encoding="utf-8")
            run_dir = self.data_dir / "runs" / time.strftime("%Y%m%d-%H%M%S")
            while run_dir.exists():
                run_dir = run_dir.with_name(run_dir.name + "a")
            self._write_run_files(run_dir, text, self._position)
            command = [*self._simulation_command(run_dir), "--initial-strategy-mode", "normal"]
            self._last_status = {}
            self._bot_dir = run_dir
            self._orders.follow(run_dir / "output")
            self._bot = Process("monte_bot", command, os.environ, run_dir / "bot.log")
            self._bot.start()

    def stop(self) -> None:
        """Stop the strategy, keeping its position and totals for the next run."""
        with self._lock:
            if self._bot is None:
                return
            self._refresh_status()
            self._cancel_orders()
            self._bot.stop()
            self._orders.read()
            status = self._last_status
            fills = _read_fills(self._bot_dir / "output")
            # None, unless the bot crashed or did not answer.
            unreported = fills[int(status.get("fills") or 0):]
            self._totals["pnl"] += float(status.get("pnl") or 0.0) + _fills_pnl(unreported)
            self._totals["fills"] += len(fills)
            if fills:
                self._position = float(fills[-1]["position_instr_after_fill"])
            self._bot = None
            self._last_status = {}

    def _cancel_orders(self) -> None:
        """Have the bot cancel its orders, and keep the status it ends with.

        Once no order is left, nothing can fill, so that status is final. The
        one LiveViewer holds can predate the last fills.
        """
        deadline = time.monotonic() + CANCEL_SECONDS
        while self._bot is not None and self._bot.running and time.monotonic() < deadline:
            try:
                reply = self._request(
                    self.nats_port,
                    CONTROL_SUBJECT,
                    {"strategy_id": STATUS_STRATEGY_ID, "command": "set_mode", "mode": "Stopped"},
                )
            except (OSError, ValueError):
                return  # Not listening yet, so it has no orders.
            status = reply.get("status")
            if not status:
                return
            self._last_status = status
            if not status.get("active_orders"):
                return
            time.sleep(0.1)

    def reset(self) -> None:
        """Stop the strategy and forget its position and totals."""
        with self._lock:
            self.stop()
            self._position = 0.0
            self._totals = {"pnl": 0.0, "fills": 0}
            self._orders.clear()

    def orders(self, after: int) -> dict[str, Any]:
        """Order updates and fills newer than `after`; see `OrderHistory.since`."""
        with self._lock:
            self._orders.read()
            return self._orders.since(after)

    def status(self) -> dict[str, Any]:
        with self._lock:
            if self._bot is not None:
                self._refresh_status()
            status = self._last_status
            error = None
            if self._bot is None:
                state = "stopped"
            elif self._bot.running:
                state = "running" if status else "starting"
            else:
                state, error = "failed", self._bot.log_tail()
            actors = status.get("actors") or [{}]
            return {
                "state": state,
                "error": error,
                "mode": status.get("mode"),
                "position": _position(status, self._position),
                "pnl": self._totals["pnl"] + float(status.get("pnl") or 0.0),
                "fills": self._totals["fills"] + int(status.get("fills") or 0),
                "fair_value": actors[0].get("fair_value") if actors[0].get("fair_value_is_valid") else None,
                "waiting_for": [feed["instrument"] for feed in status.get("feeds", []) if not feed.get("valid")],
                "stopped_streams": [process.name for process in self.streams if not process.running],
            }

    def _refresh_status(self) -> None:
        try:
            strategies = self._fetch_state(f"{self.viewer_url}/state.json").get("strategies", [])
        except (OSError, ValueError):
            return
        for status in strategies:
            # LiveViewer keeps showing the previous run until this one reports.
            if status.get("strategy_id") == STATUS_STRATEGY_ID and self._is_this_run(status):
                self._last_status = status

    def _is_this_run(self, status: dict[str, Any]) -> bool:
        session = str(status.get("session_id") or "")
        return bool(session) and any((self._bot_dir / "output").glob(f"{session}*"))

    def _simulation_command(self, run_dir: Path) -> list[str]:
        return [
            str(self.binaries["monte_bot"]),
            "--config", str(run_dir / "runtime.json"),
            "--strategy", str(run_dir / "strategy.json"),
            "--live-sim", "--sim-config", str(run_dir / "sim.json"),
            "--nats-url", self.nats_url,
            "--output-dir", str(run_dir / "output"),
        ]

    def _write_run_files(self, run_dir: Path, text: str, position: float) -> None:
        run_dir.mkdir(parents=True, exist_ok=True)
        (run_dir / "strategy.json").write_text(text, encoding="utf-8")
        (run_dir / "runtime.json").write_text(json.dumps(runtime_config(), indent=2), encoding="utf-8")
        (run_dir / "sim.json").write_text(json.dumps(sim_config(position), indent=2), encoding="utf-8")


def _read_fills(output_dir: Path) -> list[dict[str, str]]:
    for path in output_dir.glob("*-fills.csv"):
        with path.open(encoding="utf-8", newline="") as handle:
            return list(csv.DictReader(handle))
    return []


def _fills_pnl(fills: list[dict[str, str]]) -> float:
    """PnL of `fills`, marking what they traded at the last one's midpoint."""
    if not fills:
        return 0.0
    try:
        mark = (float(fills[-1]["best_bid_price"]) + float(fills[-1]["best_ask_price"])) / 2
    except ValueError:  # Blank when the book was not valid.
        mark = float(fills[-1]["price"])
    pnl = 0.0
    for fill in fills:
        direction = 1 if fill["side"] == "buy" else -1
        pnl += direction * (mark - float(fill["price"])) * float(fill["quantity"]) - float(fill["fee_quote"])
    return pnl


def _position(status: Mapping[str, Any], default: float) -> float:
    for entry in status.get("positions") or []:
        if entry.get("instrument") == TRADED_INSTRUMENT:
            return float(entry["position"])
    return default


def _accepts_connections(port: int) -> bool:
    with socket.socket() as sock:
        sock.settimeout(0.2)
        return sock.connect_ex(("127.0.0.1", port)) == 0


def _fetch_json(url: str) -> dict[str, Any]:
    with urllib.request.urlopen(url, timeout=2) as response:
        return json.load(response)
