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
import urllib.parse
import urllib.request

from monte.paper import watchlists
from monte.paper.trading import Rules
from monte.paper.sources import DataSources, FIELDS
from monte.paper.markets import MarketDirectory, Streams
from monte.paper.nats import nats_request
from monte.paper.orders import OrderHistory

TRADED_INSTRUMENT = "LIGHTER.MONUSDCP"
LIGHTER_MARKET_INDEX = 91
# Instrument -> its venue, as `recorder` names it, and the venue's name for it.
STREAMS = {
    TRADED_INSTRUMENT: ("lighter", {"market_index": LIGHTER_MARKET_INDEX}),
    "BINANCE.MONUSDTP": ("binance", {"category": "perp", "symbol": "MONUSDT"}),
    "BINANCE.MONUSDT": ("binance", {"category": "spot", "symbol": "MONUSDT"}),
    "COINBASE.MONUSD": ("coinbase", {"product_id": "MON-USD"}),
}
BINARIES = ("monte_bot", "live_viewer", "recorder")
STRATEGY_ID = "Strategy:paper"
# `--live-sim` appends `_sim` so a paper run cannot pass for a live one.
STATUS_STRATEGY_ID = f"{STRATEGY_ID}_sim"
CONTROL_SUBJECT = "strategy.strategy_paper_sim.control"
# Assumed delay for paper orders and cancels.
LATENCY_MS = 400
STARTER_PATH = Path(__file__).with_name("starter_strategy.json")
EXAMPLES = {
    "MON · Simple Microprice": STARTER_PATH.with_name("simple_strategy.json"),
    "MON · Fitted fair value": STARTER_PATH.with_name("fitted_strategy.json"),
}
# These recorders watch the instruments file and subscribe to additions in place.
HOT_ADD = frozenset({
    "based", "binance", "bitget", "bybit", "cdc", "coinbase", "gate", "hyperliquid",
    "kraken", "kraken_futures", "kucoin", "lighter", "okx", "phoenix", "polymarket",
    "qfex", "travix", "upbit",
})
# Only expose known setup messages, never arbitrary process output.
SETUP_ERRORS = {
    "KALSHI_API_KEY_ID is required": "Needs Kalshi API key",
    "set KALSHI_PRIVATE_KEY_PEM or KALSHI_PRIVATE_KEY_PATH": "Needs Kalshi private key",
    "SUI_GRPC_URL is required": "Needs SUI_GRPC_URL",
    "PYTH_PRO_API_KEY is required": "Needs PYTH_PRO_API_KEY",
    "DATABENTO_API_KEY is required": "Needs DATABENTO_API_KEY",
    "KURU2: nothing archived": "Needs KURU2 snapshot",
}
RESTART_SECONDS = 5.0
STOP_SECONDS = 10.0
CANCEL_SECONDS = 3.0


class StrategyError(ValueError):
    """The strategy cannot run; the message says why."""


def parse_strategy(text: str, markets: Streams = STREAMS) -> dict[str, Any]:
    """Check what the bot's own validation cannot: that `monte paper` supports it."""
    try:
        strategy = json.loads(text)
    except json.JSONDecodeError as error:
        raise StrategyError(f"Not valid JSON: {error.msg} at line {error.lineno}, column {error.colno}.") from error
    if not isinstance(strategy, dict):
        raise StrategyError("A strategy must be a JSON object.")
    traded = _instruments(strategy.get("actors"))
    if not traded:
        raise StrategyError("The strategy has no actor with an instrument to trade.")
    if len(traded) != 1:
        raise StrategyError("All actors must trade the same instrument.")
    feeds = strategy.get("feeds", [])
    if not isinstance(feeds, list) or any(
        not isinstance(feed, dict) or not isinstance(feed.get("instrument"), str) for feed in feeds
    ):
        raise StrategyError("Expected an array of feeds with an instrument for each feed.")
    missing = (traded | _instruments(strategy.get("signals")) | _instruments(feeds)) - set(markets)
    if missing:
        raise StrategyError(f"No live prices for {_names(missing)}. Check the instrument name or refresh the feed list.")
    return strategy


def _instruments(value: Any) -> set[str]:
    instruments = set()
    if isinstance(value, dict):
        if "instrument" in value:
            instruments.add(str(value["instrument"]))
        for child in value.values():
            instruments.update(_instruments(child))
    elif isinstance(value, list):
        for child in value:
            instruments.update(_instruments(child))
    return instruments


def complete_feeds(text: str, markets: Streams = STREAMS) -> str:
    """Preserve explicit settings and the original text unless a feed is missing."""
    strategy = parse_strategy(text, markets)
    needed = _instruments(strategy.get("signals")) | _instruments(strategy["actors"])
    feeds = strategy.setdefault("feeds", [])
    missing = needed - {item["instrument"] for item in feeds}
    if not missing:
        return text
    feeds.extend({"instrument": name} for name in sorted(missing))
    return json.dumps(strategy, indent=2)


def _names(instruments: set[str]) -> str:
    return ", ".join(sorted(instruments))


STARTER_RULES = Rules(
    dict(type="Lighter", market_index=LIGHTER_MARKET_INDEX, tick_size=0.00001, account_index=1, api_key_index=4),
    step=0.1, minimum=0.1, notional=10.0,
)


def trading_rules(markets: Streams) -> dict[str, Rules]:
    rules = {name: entry.rules for name, (_, entry) in markets.items() if getattr(entry, "rules", None)}
    if TRADED_INSTRUMENT in markets:
        rules.setdefault(TRADED_INSTRUMENT, STARTER_RULES)
    return rules


def runtime_config(instrument=TRADED_INSTRUMENT, rules=STARTER_RULES) -> dict[str, Any]:
    return {
        "strategy_id": STRATEGY_ID,
        "venue": {
            **rules.venue,
            "instrument": instrument,
            "max_order_quantity": 1_000_000,
            "max_order_quote_notional": 10_000,
        },
    }


def sim_config(position: float, instrument=TRADED_INSTRUMENT, rules=STARTER_RULES) -> dict[str, Any]:
    config = {
        "default_alo_submit_latency_ms": LATENCY_MS,
        "default_non_alo_submit_latency_ms": LATENCY_MS,
        "default_cancel_latency_ms": LATENCY_MS,
        "min_order_notionals": {} if rules.notional is None else {instrument: rules.notional},
        "size_steps": {instrument: rules.step},
        "starting_positions": {instrument: position},
    }
    if rules.protection_ms is not None:
        config["simulators"] = [{"instrument": instrument, "kraken_futures": {
            "tick_size": rules.venue["tick_size"], "maker_protection_millis": rules.protection_ms,
        }}]
    return config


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
        self.log_start = 0
        self.access_blocked = False
        self.setup_error = None

    def start(self) -> None:
        with self.log_path.open("ab") as log:
            self.log_start = log.tell()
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
            with self.log_path.open("rb") as log:
                # Only the latest attempt matters, even after a long recording.
                log.seek(max(self.log_start, log.seek(0, os.SEEK_END) - 8192))
                text = log.read().decode("utf-8", errors="replace")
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
        configured: set[str] | None = None,
        fetch_state: Callable[[str], dict[str, Any]] | None = None,
        request: Callable[[int, str, dict[str, Any]], dict[str, Any]] = nats_request,
    ) -> None:
        self.data_dir = data_dir
        self.binaries = binaries
        self.nats_port = free_port()
        self.viewer_port = free_port()
        self.strategy_path = data_dir / "last-strategy.json"
        self.library_path = data_dir / "strategies.json"
        self._fetch_state = fetch_state or _fetch_json
        self._request = request
        self._lock = threading.RLock()
        self._bot: Process | None = None
        self._bot_dir = data_dir
        self._last_status: dict[str, Any] = {}
        # What earlier runs of the bot left behind; each run counts from zero.
        self._instrument = TRADED_INSTRUMENT
        self._accounts = {}
        self._totals = self._accounts.setdefault(self._instrument, dict(position=0.0, pnl=0.0, fills=0))
        self._orders = OrderHistory()
        self._closing = threading.Event()
        for name in ("market_data", "logs", "runs"):
            (data_dir / name).mkdir(parents=True, exist_ok=True)
        self.sources = DataSources(data_dir, configured or set())
        self._source_test = threading.Lock()
        self.directory = MarketDirectory(data_dir, STREAMS, self.sources.enabled)
        self._transition = threading.RLock()
        self._opened = False
        self._recorders: dict[str, Process] = {}
        self._subscribed: Streams = {}
        self._prune: set[str] = set()
        self._required: set[str] = set()
        self._live: set[str] = set()
        self._pending: set[str] = set()
        self.streams = self._stream_processes(nats_binary)
        self.watchlists = watchlists.read_watchlists(data_dir, list(STREAMS))
        self._configure(self._watch_streams_for(self.watchlists))

    def allow_paper_origin(self, port: int) -> None:
        # Only the two local addresses served by this Paper instance need
        # access to LiveViewer's event stream.
        viewer = next(process for process in self.streams if process.name == "live_viewer")
        viewer.env["LIVE_VIEWER_ALLOWED_ORIGINS"] = f"http://127.0.0.1:{port},http://localhost:{port}"

    def source_status(self) -> dict:
        with self._lock:
            return self.sources.status()

    def update_source(self, text: str) -> None:
        data = json.loads(text)
        if not isinstance(data, dict) or not isinstance(data.get("venue"), str) or data["venue"] not in FIELDS:
            raise ValueError("Choose a data source.")
        venue, action = data["venue"], data.get("action")
        fields = data.get("fields", {})
        if action == "test":
            with self._source_test:
                self.sources.test(self.binaries["recorder"], venue, fields)
            return
        with self._transition, self._lock:
            if self._closing.is_set():
                raise StrategyError("Paper is shutting down.")
            groups = {"kalshi", "kalshi_perp"} if venue == "kalshi" else {venue}
            if any(self._subscribed[name][0] in groups for name in self._required):
                raise StrategyError("Stop the strategy before changing a source that it uses.")
            self.sources.update(venue, action, fields, data.get("remember") is True)
            self.directory.set_sources(self.sources.enabled)
            # Retire only this source. Saved watchlist rows survive disabling it.
            keep = {k: v for k, v in self._subscribed.items() if v[0] not in groups}
            self._configure_locked(keep)
            if venue in self.sources.enabled:
                watched = self._watch_streams_for(self.watchlists)
                self._configure(keep | {k: v for k, v in watched.items() if v[0] == venue})

    def _watch_streams_for(self, lists: dict) -> Streams:
        markets = self.directory.streams(available_only=True)
        return STREAMS | {name: markets[name] for name in watchlists.selection(lists) if name in markets}

    def update_watchlists(self, text: str) -> None:
        # Serialize subscription changes with Apply. A chart never owns a
        # subscription exclusively if a running strategy also requires it.
        with self._transition, self._lock:
            if self._closing.is_set():
                raise StrategyError("monte paper is shutting down.")
            updated = watchlists.edit_watchlists(text, self.watchlists, set(self.directory.streams(available_only=True)))
            previous = self._subscribed.copy()
            required = {name: previous[name] for name in self._required if name in previous}
            try:
                self._configure(self._watch_streams_for(updated) | required)
                watchlists.save_watchlists(self.data_dir, updated)
            except OSError:
                self._configure(previous)
                raise
            self.watchlists = updated

    @property
    def nats_url(self) -> str:
        return f"nats://127.0.0.1:{self.nats_port}"

    @property
    def viewer_url(self) -> str:
        return f"http://127.0.0.1:{self.viewer_port}"

    def _stream_processes(self, nats_binary: Path) -> list[Process]:
        logs = self.data_dir / "logs"
        settings = {
            "NATS_URL": self.nats_url,
            "MARKET_DATA_NATS_URL": self.nats_url,
            "MARKET_DATA_ROOT": str(self.data_dir / "market_data"),
            "MARKET_DATA_SEGMENT_SPOOL": "none",
            "LIVE_VIEWER_BIND": f"127.0.0.1:{self.viewer_port}",
        }
        # Full depth snapshots on major pairs exceed the NATS default of 1 MB.
        config = self.data_dir / "paper-nats.conf"
        config.write_text("max_payload: 8MB\n")
        env = self.sources.environment("") | settings
        self._recorder_env = settings | {"MARKET_DATA_CONFIG_REFRESH_SECONDS": "1"}
        return [
            Process(
                "nats", [str(nats_binary), "-a", "127.0.0.1", "-p", str(self.nats_port), "-c", str(config)],
                env, logs / "nats.log",
            ),
            Process("live_viewer", [str(self.binaries["live_viewer"])], env, logs / "live_viewer.log"),
        ]

    def _configure(self, requested: Streams) -> None:
        """One writer per venue. Hot-add markets and retire idle venues.

        Restart recorders without a file watcher to add markets. Defer
        removals while a running strategy shares the recorder.
        """
        with self._lock:
            # The two Kalshi categories have different gateways and archive locks.
            grouped = {name: ("kalshi_perp" if venue == "kalshi" and entry["category"] == "perp" else venue, entry)
                       for name, (venue, entry) in requested.items()}
            self._configure_locked(grouped)

    def _configure_locked(self, requested: Streams) -> None:
        # Check before stopping any process. A running strategy must keep its feeds.
        restart = {
            venue for name, (venue, entry) in requested.items()
            if venue in self._recorders and venue not in HOT_ADD and self._subscribed.get(name) != (venue, entry)
        }
        if self._bot is not None:
            for name in self._required:
                if name in self._subscribed and self._subscribed[name][0] in restart:
                    raise StrategyError(f"Stop the strategy before restarting the recorder for {name}.")
        for venue in sorted(set(self._recorders) | {v for v, _ in requested.values()}):
            old = {k: v for k, v in self._subscribed.items() if v[0] == venue}
            new = {k: v for k, v in requested.items() if v[0] == venue}
            if old.keys() - new.keys():
                self._prune.add(venue)
            if venue in restart or (venue in self._prune and (not new or self._bot is None)):
                self._prune.discard(venue)
                process = self._recorders.pop(venue)
                self.streams.remove(process)
                process.stop()
                self._live.difference_update(old)
            elif old == new:
                continue
            if not new:
                for name in old:
                    del self._subscribed[name]
                continue
            path = self.data_dir / f"{venue}_instruments.json"
            with tempfile.NamedTemporaryFile("w", dir=self.data_dir, delete=False) as tmp:
                json.dump({"instruments": [entry for _, entry in new.values()]}, tmp)
            Path(tmp.name).replace(path)
            for name in old:
                del self._subscribed[name]
            self._subscribed.update(new)
            if venue not in self._recorders:
                source = "kalshi" if venue == "kalshi_perp" else venue
                env = self.sources.environment(source) | self._recorder_env
                env["MARKET_DATA_RECORDED_INSTRUMENTS"] = str(path)
                if source == "kalshi":
                    env["KALSHI_CATEGORY"] = "perp" if venue == "kalshi_perp" else "event"
                    if venue == "kalshi_perp":
                        env["KALSHI_WS_URL"] = "wss://external-api-margin-ws.kalshi.com/trade-api/ws/v2/margin"
                process = Process(
                    f"{venue} recorder", [str(self.binaries["recorder"]), source],
                    env,
                    self.data_dir / "logs" / f"{venue}_recorder.log",
                )
                # Only expose a new process to the restart watcher after start.
                if self._opened:
                    try:
                        process.start()
                    except OSError:
                        for name in new:
                            del self._subscribed[name]
                        raise
                self._recorders[venue] = process
                self.streams.append(process)

    def _check_prices(self, required: set[str]) -> None:
        # LiveViewer follows only open ladders. Request the candidate books
        # before changing either the user's visible ladders or the current bot.
        query = urllib.parse.urlencode({"instruments": ",".join(sorted(required))})
        deadline = time.monotonic() + 25
        missing = required
        while not self._closing.is_set() and time.monotonic() < deadline:
            try:
                with urllib.request.urlopen(f"{self.viewer_url}/events?{query}", timeout=2) as events:
                    for line in events:
                        if self._closing.is_set() or time.monotonic() >= deadline:
                            break
                        blocked = {
                            name for name in required if self._recorders[self._subscribed[name][0]].access_blocked
                        }
                        if blocked:
                            raise StrategyError(f"Region blocked: {_names(blocked)}.")
                        for name in required:
                            problem = self._recorders[self._subscribed[name][0]].setup_error
                            if problem:
                                raise StrategyError(f"{name}: {problem}.")
                        if not line.startswith(b"data: "):
                            continue
                        state = json.loads(line[6:])
                        if "books" in state:
                            live = live_books(state)
                            self._live = live
                            missing = required - live
                            if not missing:
                                return
            except (OSError, json.JSONDecodeError):
                self._closing.wait(0.3)
        raise StrategyError(f"No current order book for {_names(missing)}. Strategy unchanged.")

    # Price streams

    def open(self) -> None:
        self._seed_examples()
        nats, *others = self.streams
        nats.start()
        deadline = time.monotonic() + 10
        while not _accepts_connections(self.nats_port):
            if not nats.running or time.monotonic() > deadline:
                raise SystemExit(f"The NATS server did not start:\n{nats.log_tail()}")
            time.sleep(0.05)
        for process in others:
            process.start()
        self._opened = True
        self.directory.refresh()
        threading.Thread(target=self._watch_streams, daemon=True).start()

    def _watch_streams(self) -> None:
        while not self._closing.wait(1.0):
            for process in tuple(self.streams):
                if process.running or process.access_blocked or process.setup_error:
                    continue
                if process.name.endswith(" recorder"):
                    log = process.log_tail(10)
                    if "451 Unavailable For Legal Reasons" in log:
                        process.access_blocked = True
                        continue
                    process.setup_error = next((msg for text, msg in SETUP_ERRORS.items() if text in log), None)
                    if process.setup_error:
                        continue
                if time.monotonic() - process.started_at > RESTART_SECONDS:
                    with self._lock:
                        if not self._closing.is_set() and process in self.streams and not process.running:
                            process.start()

    def close(self) -> None:
        self._closing.set()
        with self._transition, self._lock:
            self.stop()
            for process in reversed(self.streams):
                process.stop()

    # The strategy

    def strategy_text(self) -> str:
        path = self.strategy_path
        if not path.is_file():
            legacy = self.data_dir / f"strategy-{TRADED_INSTRUMENT}.json"
            path = legacy if legacy.is_file() else STARTER_PATH
        return path.read_text(encoding="utf-8")

    def _seed_examples(self) -> None:
        """Copy editable examples once, including into existing libraries."""
        marker = self.data_dir / ".paper-examples-v1"
        with self._lock:
            if marker.exists() and self.library_path.exists():
                return
            library = self.strategies()
            existing = {key.casefold() for key in library}
            examples = {
                name: path.read_text(encoding="utf-8")
                for name, path in EXAMPLES.items() if name.casefold() not in existing
            }
            self._write_library(examples | library)
            marker.touch()

    def strategies(self) -> dict[str, str]:
        if not self.library_path.exists():
            return {}
        return json.loads(self.library_path.read_text(encoding="utf-8"))

    def save_strategy(self, name: str, text: str, *, create: bool) -> str:
        """Save a named copy without changing the running bot or its last start."""
        name = self._strategy_name(name)
        text = self.validate(text)
        with self._lock:
            library = self.strategies()
            if create and any(key.casefold() == name.casefold() for key in library):
                raise StrategyError("That name is already in use. Choose another name.")
            if not create and name not in library:
                raise StrategyError("Strategy not found. Reload the page.")
            library[name] = text
            self._write_library(library)
        return text

    @staticmethod
    def _strategy_name(name: str) -> str:
        if not name.strip() or len(name) > 80 or not name.isprintable():
            raise StrategyError("Use a strategy name with 1 to 80 printable characters.")
        return name.strip()

    def rename_strategy(self, old: str, name: str) -> None:
        name = self._strategy_name(name)
        with self._lock:
            library = self.strategies()
            if old not in library:
                raise StrategyError("Strategy not found. Reload the page.")
            if any(key != old and key.casefold() == name.casefold() for key in library):
                raise StrategyError("That name is already in use. Choose another name.")
            self._write_library({name if key == old else key: value for key, value in library.items()})

    def _write_library(self, library: dict[str, str]) -> None:
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=self.data_dir, delete=False) as tmp:
            json.dump(library, tmp, ensure_ascii=False, indent=2)
        Path(tmp.name).replace(self.library_path)

    def validate(self, text: str) -> str:
        """Raise `StrategyError` unless the bot accepts the strategy."""
        return self._prepare(text)[0]

    def _prepare(self, text: str) -> tuple[str, str, Rules]:
        markets = self.directory.streams()
        text = complete_feeds(text, markets)
        instrument = next(iter(_instruments(json.loads(text)["actors"])))
        rules = trading_rules(markets).get(instrument)
        if rules is None:
            raise StrategyError(f"No Paper trading rules for {instrument}. Refresh markets or use it as a feed.")
        # Its own directory: the page checks edits while Apply checks its own.
        with tempfile.TemporaryDirectory(prefix="monte-paper-") as tmp:
            self._write_run_files(Path(tmp), text, 0.0, instrument, rules)
            # Assembles the bot and exits before connecting. Unlike `--dry-run`,
            # this also checks the strategy against the simulator's size rules.
            command = [*self._simulation_command(Path(tmp)), "--max-messages", "0"]
            result = subprocess.run(command, capture_output=True, text=True, env=self.sources.environment(""))
        if result.returncode != 0:
            raise StrategyError((result.stderr or result.stdout).strip() or "The bot rejected the strategy.")
        return text, instrument, rules

    def start(self, text: str) -> str:
        """Run the strategy, replacing any running one and keeping its position."""
        text, instrument, rules = self._prepare(text)
        required = _instruments(json.loads(text)["feeds"])
        if len(required) > 256:
            raise StrategyError("LiveViewer can check at most 256 instruments at once.")
        with self._transition:
            if self._closing.is_set():
                raise StrategyError("monte paper is shutting down.")
            markets = self.directory.streams(available_only=True)
            if required - markets.keys():
                raise StrategyError("Check Settings → Data sources or refresh the market list.")
            previous = self._subscribed.copy()
            target = self._watch_streams_for(self.watchlists) | {name: markets[name] for name in sorted(required)}
            if self._opened:
                try:
                    with self._lock:
                        self._pending = required
                        self._configure(self._subscribed | target)
                    self._check_prices(required)
                except (OSError, StrategyError):
                    with self._lock:
                        self._configure(previous)
                    raise
                finally:
                    self._pending = set()
            with self._lock:
                self._replace(text, instrument, rules)
                self._required = required
                if self._opened:
                    self._configure(target)
        return text

    def _replace(self, text: str, instrument: str, rules: Rules) -> None:
        self._stop_bot()
        self._instrument = instrument
        self._totals = self._accounts.setdefault(instrument, dict(position=0.0, pnl=0.0, fills=0))
        self.strategy_path.write_text(text, encoding="utf-8")
        run_dir = self.data_dir / "runs" / time.strftime("%Y%m%d-%H%M%S")
        while run_dir.exists():
            run_dir = run_dir.with_name(run_dir.name + "a")
        self._write_run_files(run_dir, text, self._totals["position"], instrument, rules)
        command = [*self._simulation_command(run_dir), "--initial-strategy-mode", "normal"]
        self._last_status = {}
        self._bot_dir = run_dir
        self._orders.follow(run_dir / "output")
        env = self.sources.environment("") | {"MONTE_PAPER_SIGNAL_VALUES": "1"}
        self._bot = Process("monte_bot", command, env, run_dir / "bot.log")
        self._bot.start()

    def stop(self) -> None:
        """Stop the strategy, keeping its position and totals for the next run."""
        with self._transition, self._lock:
            self._stop_bot()
            self._required = set()
            if self._opened and not self._closing.is_set():
                self._configure(self._watch_streams_for(self.watchlists))

    def _stop_bot(self) -> None:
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
                self._totals["position"] = float(fills[-1]["position_instr_after_fill"])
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
        with self._transition, self._lock:
            self.stop()
            self._totals.update(position=0.0, pnl=0.0, fills=0)
            self._orders.clear()

    def orders(self, after: int) -> dict[str, Any]:
        """Order updates and fills newer than `after`; see `OrderHistory.since`."""
        with self._lock:
            self._orders.read()
            return self._orders.since(after)

    def _feed_status(self, name: str, venue: str) -> str:
        recorder = self._recorders[venue]
        if recorder.setup_error:
            return recorder.setup_error
        if recorder.access_blocked:
            return "Region blocked"
        if not recorder.running:
            return "Unavailable"
        if name in self._live:
            return "Live"
        if name in self._pending:
            return "Connecting"
        return "Unavailable" if name in self._required else "Subscribed"

    def status(self, known_run: str = "") -> dict[str, Any]:
        with self._lock:
            if self._bot is not None or self._opened:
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
            run = status.get("session_id") if state == "running" else None
            # Send the exact config once per run, including starts in another tab.
            signal_status = {}
            if run:
                signal_status["run"] = run
                if run != known_run:
                    signal_status["strategy"] = (self._bot_dir / "strategy.json").read_text(encoding="utf-8")
                if time.time() * 1000 - status.get("received_unix_ms", 0) < 5000:
                    signal_status["values"] = status.get("signal_values")
                    signal_status["feeds"] = status.get("feeds", [])
            return {
                "state": state,
                "signals": signal_status,
                "error": error,
                "mode": status.get("mode"),
                "instrument": self._instrument,
                "position": _position(status, self._totals["position"], self._instrument),
                "pnl": self._totals["pnl"] + float(status.get("pnl") or 0.0),
                "fills": self._totals["fills"] + int(status.get("fills") or 0),
                "fair_value": actors[0].get("fair_value") if actors[0].get("fair_value_is_valid") else None,
                "waiting_for": [feed["instrument"] for feed in status.get("feeds", []) if not feed.get("valid")],
                "binance_blocked": "binance" in self._recorders and self._recorders["binance"].access_blocked,
                "market_revision": self.directory.revision,
                "watch_revision": self.watchlists["revision"],
                "checking": sorted(self._pending - self._live),
                "viewer_markets": list(STREAMS) + sorted(self._required - STREAMS.keys()),
                "feed_status": {
                    name: self._feed_status(name, venue)
                    for name, (venue, _) in self._subscribed.items()
                },
                "stopped_streams": [
                    process.name for process in self.streams if not process.running and not process.access_blocked
                ],
            }

    def _refresh_status(self) -> None:
        try:
            snapshot = self._fetch_state(f"{self.viewer_url}/state.json")
            self._live = live_books(snapshot)
            strategies = snapshot.get("strategies", []) if self._bot else []
        except (OSError, ValueError):
            self._live = set()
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

    def _write_run_files(self, run_dir: Path, text: str, position: float, instrument: str, rules: Rules) -> None:
        run_dir.mkdir(parents=True, exist_ok=True)
        (run_dir / "strategy.json").write_text(text, encoding="utf-8")
        (run_dir / "runtime.json").write_text(json.dumps(runtime_config(instrument, rules), indent=2), encoding="utf-8")
        (run_dir / "sim.json").write_text(json.dumps(sim_config(position, instrument, rules), indent=2), encoding="utf-8")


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


def _position(status: Mapping[str, Any], default: float, instrument: str) -> float:
    for entry in status.get("positions") or []:
        if entry.get("instrument") == instrument:
            return float(entry["position"])
    return default


def _accepts_connections(port: int) -> bool:
    with socket.socket() as sock:
        sock.settimeout(0.2)
        return sock.connect_ex(("127.0.0.1", port)) == 0


def live_books(snapshot: dict) -> set[str]:
    cutoff = time.time_ns() - 30_000_000_000
    return {book["instrument"] for book in snapshot.get("books", [])
            if book.get("valid") and book.get("best_bid") and book.get("best_ask")
            and (book.get("last_update_ns") or 0) >= cutoff}


def _fetch_json(url: str) -> dict[str, Any]:
    with urllib.request.urlopen(url, timeout=2) as response:
        return json.load(response)
