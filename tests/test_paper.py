from __future__ import annotations

import http.client
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
from tempfile import TemporaryDirectory
import threading
import time
import unittest
from unittest import mock

from monte.paper import binaries, session as paper
from monte.paper.orders import KEEP, OrderHistory
from monte.paper.catalog import editor_catalog
from monte.paper.trading import Market
from monte.paper.server import PAGE_PATH, PaperServer

STARTER = paper.STARTER_PATH.read_text(encoding="utf-8")
FILL_HEADER = (
    "timestamp,response_type,response_detail,side,price,quantity,remaining_quantity,fee_quote,"
    "position_instr_after_fill,best_bid_price,best_ask_price"
)
# Stands in for `monte_bot`: rejects a strategy naming "bad", and otherwise runs
# until interrupted, then records a fill its last status did not mention.
FAKE_BOT = f"""#!{sys.executable}
import json, pathlib, signal, sys, time
def arg(name): return pathlib.Path(sys.argv[sys.argv.index(name) + 1])
if "bad" in arg("--strategy").read_text(): sys.exit("bad strategy")
assert "--live-sim" in sys.argv and "--live" not in sys.argv
start = json.loads(arg("--sim-config").read_text())["starting_positions"][json.loads(arg("--config").read_text())["venue"]["instrument"]]
if "--max-messages" in sys.argv: sys.exit(0)
out = arg("--output-dir"); out.mkdir()
def stop(*_):
    (out / "run1-fills.csv").write_text(
        "{FILL_HEADER}\\n1000000,fill,,buy,1.00,10,0,0.1,%s,1.00,1.02\\n"
        "3000000,fill,,sell,1.02,5,0,0.1,%s,1.00,1.02\\n" % (start + 10, start + 5))
    sys.exit(0)
signal.signal(signal.SIGINT, stop)
(out / "run1-responses.csv").write_text("{FILL_HEADER}\\n2000000,accepted,,sell,1.02,5,5,,,1.00,1.02\\n")
time.sleep(30)
"""


def status(**fields) -> dict:
    return {"strategies": [{"strategy_id": paper.STATUS_STRATEGY_ID, "session_id": "run1", **fields}]}


class ParseStrategyTests(unittest.TestCase):
    def test_accepts_the_starter(self) -> None:
        paper.parse_strategy(STARTER)

    def test_lighter_and_reference_markets(self) -> None:
        strategy = paper.parse_strategy(STARTER)
        self.assertEqual(strategy["actors"][0]["instrument"], "LIGHTER.MONUSDCP")
        self.assertEqual({feed["instrument"] for feed in strategy["feeds"]}, {"LIGHTER.MONUSDCP", "COINBASE.MONUSD"})
        for instrument in ("BINANCE.MONUSDTP", "BINANCE.MONUSDT"):
            strategy["feeds"].append({"instrument": instrument})
        paper.parse_strategy(json.dumps(strategy))
        self.assertEqual(paper.runtime_config()["venue"]["market_index"], 91)
        self.assertEqual(paper.sim_config(10)["starting_positions"], {"LIGHTER.MONUSDCP": 10})

    def test_adds_only_missing_feeds_and_keeps_existing_settings(self) -> None:
        strategy = json.loads(STARTER)
        strategy["feeds"][0]["setting"] = 7
        strategy["signals"].extend([{"instrument": "BINANCE.MONUSDT"}] * 2)
        text = paper.complete_feeds(json.dumps(strategy))
        feeds = json.loads(text)["feeds"]
        self.assertEqual(feeds, strategy["feeds"] + [{"instrument": "BINANCE.MONUSDT"}])
        self.assertEqual(paper.complete_feeds(text), text)
        self.assertEqual(paper.complete_feeds(STARTER), STARTER)
        del strategy["feeds"]
        self.assertEqual(len(json.loads(paper.complete_feeds(json.dumps(strategy)))["feeds"]), 3)
        strategy["signals"].append({"instrument": "UNKNOWN.MONUSD"})
        with self.assertRaisesRegex(paper.StrategyError, "No live prices"):
            paper.complete_feeds(json.dumps(strategy))

    def test_explains_what_it_cannot_run(self) -> None:
        cases = {
            "{": "Not valid JSON.*line 1",
            "[]": "JSON object",
            "{}": "no actor",
            STARTER.replace("COINBASE.MONUSD", "OKX.MONUSDT"): "No live prices for OKX.MONUSDT",
            STARTER.replace(paper.TRADED_INSTRUMENT, "KURU2.MONUSDC"): "No live prices for KURU2.MONUSDC",
        }
        for text, message in cases.items():
            with self.subTest(message), self.assertRaisesRegex(paper.StrategyError, message):
                paper.parse_strategy(text)


class PaperSessionTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        bot = root / "monte_bot"
        bot.write_text(FAKE_BOT, encoding="utf-8")
        bot.chmod(0o755)
        self.state = {"strategies": []}
        self.session = paper.PaperSession(
            root / "data", dict.fromkeys(paper.BINARIES, bot), bot,
            fetch_state=lambda url: self.state, request=self.request,
        )
        self.replies: list[dict] = []
        self.addCleanup(self.session.close)

    def test_missing_feeds_are_saved_and_passed_to_the_bot(self) -> None:
        strategy = json.loads(STARTER)
        del strategy["feeds"]
        text = json.dumps(strategy)
        saved = self.session.save_strategy("Imported", text, create=True)
        self.assertEqual(json.loads(saved)["feeds"], json.loads(STARTER)["feeds"])
        self.assertEqual(self.session.strategies()["Imported"], saved)
        self.session.start(text)
        self.assertEqual(self.session.strategy_text(), saved)
        self.assertEqual((self.session._bot_dir / "strategy.json").read_text(), saved)

    def test_examples_are_editable_and_seeded_once(self):
        self.session.save_strategy("Existing", STARTER, create=True)
        self.session._seed_examples()
        simple, fitted = paper.EXAMPLES
        library = self.session.strategies()
        self.assertEqual(list(library), [simple, fitted, "Existing"])
        self.assertEqual(library["Existing"], STARTER)
        simple_config = paper.parse_strategy(library[simple])
        fitted_config = paper.parse_strategy(library[fitted])
        self.assertEqual(len(simple_config["signals"]), 1)
        self.assertEqual(simple_config["actors"][0]["valuation"], simple_config["signals"][0]["id"])
        self.assertEqual(simple_config["signals"][0]["type"], "Microprice")
        self.assertEqual(fitted_config["signals"][-1]["weights"], [1, 0.88724922, 0.07829275, 0.07044366])
        self.assertEqual(fitted_config["actors"][0]["valuation"], fitted_config["signals"][-1]["id"])
        self.assertNotIn("pnl_mark_signal", fitted_config)
        self.session.rename_strategy(simple, "My version")
        self.session.save_strategy(fitted, STARTER, create=False)
        self.session._seed_examples()
        self.assertEqual(self.session.strategies(), {"My version": library[simple], fitted: STARTER, "Existing": STARTER})

    def test_named_strategies_are_independent_of_the_running_bot(self) -> None:
        self.start()
        bot = self.session._bot
        self.session.save_strategy("First", STARTER, create=True)
        self.session.save_strategy("Copy", STARTER, create=True)
        changed = STARTER.replace('"quantity": 2000', '"quantity": 3000')
        self.session.save_strategy("Copy", changed, create=False)
        with self.assertRaisesRegex(paper.StrategyError, "already in use"):
            self.session.save_strategy(" first ", changed, create=True)
        with self.assertRaisesRegex(paper.StrategyError, "not found"):
            self.session.save_strategy("Missing", changed, create=False)
        with self.assertRaises(paper.StrategyError):
            self.session.save_strategy("First", "{", create=False)
        self.assertEqual(self.session.strategies(), {"First": STARTER, "Copy": changed})
        self.assertEqual(self.session.strategy_text(), STARTER)
        self.assertIs(self.session._bot, bot)
        self.assertTrue(bot.running)

    def test_rename_preserves_order_and_saved_content(self):
        self.session.save_strategy("First", STARTER, create=True)
        self.session.save_strategy("Other", STARTER, create=True)
        for name in ("other", " ", "x" * 81):
            with self.assertRaises(paper.StrategyError):
                self.session.rename_strategy("First", name)
        self.session.rename_strategy("First", "FIRST")
        self.session.rename_strategy("FIRST", "New name")
        self.assertEqual(list(self.session.strategies().items()), [("New name", STARTER), ("Other", STARTER)])
        with self.assertRaises(paper.StrategyError):
            self.session.rename_strategy("First", "Missing")

    def test_recorder_inputs_and_saved_strategy(self) -> None:
        root = self.session.data_dir
        (root / "strategy.json").write_text("old strategy")
        self.assertEqual(self.session.strategy_text(), STARTER)
        self.assertEqual(json.loads((root / "lighter_instruments.json").read_text())["instruments"], [{"market_index": 91}])
        self.assertCountEqual(json.loads((root / "binance_instruments.json").read_text())["instruments"], [
            {"category": "perp", "symbol": "MONUSDT"},
            {"category": "spot", "symbol": "MONUSDT"},
        ])

    def test_status_without_a_binance_recorder(self):
        self.session._configure({})
        self.assertFalse(self.session.status()["binance_blocked"])
        self.assertEqual(self.session.status()["feed_status"], {})

    def test_binance_access_restriction_stops_retries(self) -> None:
        process = next(item for item in self.session.streams if item.name == "binance recorder")
        process.log_path.write_text("451 Unavailable For Legal Reasons")
        with mock.patch.object(self.session, "streams", [process]), mock.patch.object(
            self.session._closing, "wait", side_effect=[False, True]
        ), mock.patch.object(process, "start") as start:
            self.session._watch_streams()
            start.assert_not_called()
            self.assertTrue(self.session.status()["binance_blocked"])
            self.assertEqual(self.session.status()["stopped_streams"], [])

    def request(self, port: int, subject: str, payload: dict) -> dict:
        self.assertEqual((payload["command"], payload["mode"]), ("set_mode", "Stopped"))
        if not self.replies:
            raise ConnectionError("no reply")
        return {"status": self.replies.pop(0)}

    def start(self, text=STARTER) -> None:
        self.session.start(text)
        deadline = time.monotonic() + 10
        while not list((self.session._bot_dir / "output").glob("run1*")):
            self.assertLess(time.monotonic(), deadline, "the fake bot did not start")
            time.sleep(0.01)

    def test_switching_instruments_keeps_separate_positions(self):
        btc = "EXTENDED.BTCUSDCP"
        self.session.directory.listings["extended"] = {btc: Market({"market": "BTC-USD"}, "extended", {
            "tradingConfig": dict(minPriceChange="0.1", minOrderSizeChange="0.00001", minOrderSize="0.0001"),
        })}
        self.start()
        strategy = json.loads(STARTER)
        strategy["actors"][0]["instrument"] = btc
        self.start(json.dumps(strategy))
        run = self.session._bot_dir
        self.assertIn({"instrument": btc}, json.loads((run / "strategy.json").read_text())["feeds"])
        self.assertEqual(json.loads((run / "runtime.json").read_text())["venue"]["market_name"], "BTC-USD")
        sim = json.loads((run / "sim.json").read_text())
        self.assertEqual(sim["size_steps"], {btc: 0.00001})
        self.assertEqual(sim["starting_positions"], {btc: 0})
        self.assertEqual(self.session.status()["instrument"], btc)
        self.assertEqual(self.session.status()["fills"], 0)
        strategy["actors"].append(dict(instrument=paper.TRADED_INSTRUMENT))
        with self.assertRaisesRegex(paper.StrategyError, "same instrument"):
            self.session.start(json.dumps(strategy))
        self.assertTrue(self.session._bot.running)
        self.session.reset()
        self.start()
        self.assertEqual(self.session.status()["position"], 5)
        self.assertEqual(self.session.status()["fills"], 2)

    def test_signals_are_current_and_scoped_to_the_running_config(self):
        self.start()
        self.assertEqual(self.session._bot.env["MONTE_PAPER_SIGNAL_VALUES"], "1")
        values = {"Microprice:lighter_price": 0.0, "LinearCombination:fair_value": None}
        self.state = status(signal_values=values, received_unix_ms=time.time() * 1000)
        first = self.session.status()["signals"]
        self.assertEqual(first["strategy"], STARTER)
        self.assertEqual(first["values"], values)
        self.assertNotIn("strategy", self.session.status(first["run"])["signals"])
        self.state = status(signal_values=values, received_unix_ms=1)
        self.assertNotIn("values", self.session.status()["signals"])
        self.session.stop()
        self.assertEqual(self.session.status()["signals"], {})

    def test_position_and_totals_carry_over(self) -> None:
        self.start()
        self.state = status(fills=1, pnl=0.0, positions=[])
        self.assertEqual(self.session.status()["state"], "running")
        self.session.stop()
        # The bot did not answer, and its last status covered only the buy. The
        # sell made 5 * (1.02 - 1.01) - 0.1.
        stopped = self.session.status()
        self.assertEqual((stopped["state"], stopped["position"], stopped["fills"]), ("stopped", 5.0, 2))
        self.assertAlmostEqual(stopped["pnl"], -0.05)

        self.start()
        self.session.stop()
        self.assertEqual(self.session.status()["position"], 10.0)
        self.session.reset()
        reset = self.session.status()
        self.assertEqual((reset["position"], reset["pnl"], reset["fills"]), (0.0, 0.0, 0))

    def test_stop_waits_for_the_final_accounting(self) -> None:
        self.start()
        self.replies = [{"fills": 1, "pnl": 1.0, "active_orders": [{}]}, {"fills": 2, "pnl": 3.0, "active_orders": []}]
        self.session.stop()
        self.assertEqual(self.replies, [])
        self.assertEqual((self.session.status()["pnl"], self.session.status()["fills"]), (3.0, 2))

    def test_orders_span_runs_until_reset(self) -> None:
        self.start()
        self.assertEqual([event["type"] for event in self.session.orders(0)["updates"]], ["accepted"])
        self.session.stop()  # The bot writes its fills only now.
        self.start()
        self.session.stop()
        orders = self.session.orders(0)
        self.assertEqual([event["position"] for event in orders["fills"]], [10.0, 5.0, 15.0, 10.0])
        self.assertEqual(len(orders["updates"]), 6)
        self.session.reset()
        self.assertEqual(self.session.orders(orders["last"]), {"updates": [], "fills": [], "last": 6, "cleared": 6})

    def test_does_not_start_once_closed(self) -> None:
        self.session.close()
        with self.assertRaisesRegex(paper.StrategyError, "shutting down"):
            self.session.start(STARTER)
        self.assertIsNone(self.session._bot)

    def test_checks_do_not_share_files(self) -> None:
        directories = []
        with mock.patch.object(self.session, "_write_run_files", side_effect=lambda path, *_: directories.append(path)):
            for _ in range(2):
                with self.assertRaises(paper.StrategyError):  # Nothing was written to check.
                    self.session.validate(STARTER)
        self.assertNotEqual(*directories)

    def test_ignores_the_previous_runs_status(self) -> None:
        self.start()
        self.state = status(fills=7)
        self.state["strategies"][0]["session_id"] = "earlier"
        self.assertEqual(self.session.status()["state"], "starting")

    def test_rejected_strategy_leaves_the_running_one(self) -> None:
        self.start()
        with self.assertRaisesRegex(paper.StrategyError, "bad strategy"):
            self.session.start(STARTER.replace("fair_value", "bad"))
        self.assertTrue(self.session._bot.running)
        self.assertEqual(self.session.strategy_text(), STARTER)

    def test_reports_a_crash(self) -> None:
        self.start()
        self.session._bot.popen.kill()
        self.session._bot.popen.wait()
        self.assertEqual(self.session.status()["state"], "failed")


class OrderHistoryTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.output = Path(tmp.name)
        self.history = OrderHistory()
        self.history.follow(self.output)

    def write(self, name: str, text: str) -> None:
        with (self.output / f"run1-{name}.csv").open("a", encoding="utf-8") as handle:
            handle.write(text)

    def test_reads_only_what_is_new_and_complete(self) -> None:
        self.history.read()  # Before the bot has created its files.
        self.write("responses", f"{FILL_HEADER}\n1000000,rejected,too_small,buy,0.0089,2000,")
        self.write("fills", f"{FILL_HEADER}\n")
        self.history.read()
        self.assertEqual(self.history.since(0)["updates"], [])

        self.write("responses", "0,,,1,2\n5000000,accepted,,buy,0.0088,2000,2000,,,1,2\n")
        self.write("fills", "3000000,fill,,sell,0.0090,500,1500,0.002,-500,1,2\n")
        self.history.read()
        rejected, fill, accepted = self.history.since(0)["updates"]
        self.assertEqual((rejected["type"], rejected["detail"], rejected["position"]), ("rejected", "too_small", None))
        self.assertEqual(self.history.since(0)["fills"], [fill])
        self.assertEqual(
            {key: fill[key] for key in ("time_ms", "price", "quantity", "remaining", "fee", "position")},
            {"time_ms": 3, "price": "0.0090", "quantity": 500, "remaining": 1500, "fee": 0.002, "position": -500},
        )
        self.assertEqual(self.history.since(fill["id"])["updates"], [accepted])

    def test_order_updates_do_not_push_out_fills(self) -> None:
        self.write("fills", f"{FILL_HEADER}\n1,fill,,buy,1,10,0,0.1,10,1,2\n")
        self.write("responses", f"{FILL_HEADER}\n" + "2,accepted,,buy,1,10,10,,,1,2\n" * KEEP)
        self.history.read()
        orders = self.history.since(0)
        self.assertEqual((len(orders["updates"]), len(orders["fills"])), (KEEP, 1))


class FillsPnlTests(unittest.TestCase):
    def test_marks_every_fill_at_one_price(self) -> None:
        book = {"quantity": "10", "fee_quote": "0"}
        buy = book | {"side": "buy", "price": "1.00", "best_bid_price": "0.99", "best_ask_price": "1.01"}
        sell = book | {"side": "sell", "price": "2.00", "best_bid_price": "1.99", "best_ask_price": "2.01"}
        self.assertAlmostEqual(paper._fills_pnl([buy, sell]), 10.0)


class MonteBinariesTests(unittest.TestCase):
    def test_uses_the_checkouts_own_build(self) -> None:
        with TemporaryDirectory() as tmp, mock.patch.dict(os.environ, clear=True):
            debug = Path(tmp) / "target" / "debug"
            debug.mkdir(parents=True)
            for name in paper.BINARIES:
                (debug / name).touch()
            with (
                mock.patch.object(binaries, "install_release_binaries") as install,
                mock.patch.object(binaries.shutil, "which", return_value="cargo"),
                mock.patch.object(binaries.subprocess, "run", return_value=mock.Mock(returncode=0)) as run,
                mock.patch("builtins.print"),
            ):
                found = binaries.monte_binaries(Path(tmp), paper.BINARIES)
        install.assert_not_called()
        self.assertEqual(run.call_args.args[0][:2], ["cargo", "build"])
        self.assertEqual(found["monte_bot"], debug / "monte_bot")


class PaperCommandTests(unittest.TestCase):
    def test_interrupt_stops_every_process(self) -> None:
        # The children write their pids; the fake NATS server also listens.
        child = f"""#!{sys.executable}
import os, pathlib, socket, sys, time
(pathlib.Path(__file__).parent / f"{{os.getpid()}}.pid").touch()
if "-p" in sys.argv:
    server = socket.create_server(("127.0.0.1", int(sys.argv[sys.argv.index("-p") + 1])))
time.sleep(60)
"""
        with TemporaryDirectory() as tmp:
            binary = Path(tmp) / "child"
            binary.write_text(child, encoding="utf-8")
            binary.chmod(0o755)
            run = f"""
import pathlib
from unittest import mock
from monte.paper import cli
binary = pathlib.Path({str(binary)!r})
with (mock.patch.object(cli, "monte_binaries", return_value=dict.fromkeys(cli.BINARIES, binary)),
      mock.patch.object(cli, "configured_sources", return_value=set()),
      mock.patch.object(cli, "nats_server", return_value=binary)):
    cli.main(["--no-browser", "--port", "0", "--data-dir", {str(Path(tmp) / "data")!r}])
"""
            process = subprocess.Popen(
                [sys.executable, "-c", run],
                env=os.environ | {"PYTHONPATH": str(Path(paper.__file__).parents[2])},
                stdout=subprocess.DEVNULL,
                # As a shell starts a background job.
                preexec_fn=lambda: signal.signal(signal.SIGINT, signal.SIG_IGN),
            )
            self.addCleanup(process.kill)
            deadline = time.monotonic() + 20
            while len(pids := list(Path(tmp).glob("*.pid"))) < 5:
                self.assertLess(time.monotonic(), deadline, "the processes did not start")
                time.sleep(0.02)
            started = time.monotonic()
            process.send_signal(signal.SIGINT)
            self.assertEqual(process.wait(20), 0)
            # No child had to be killed after ignoring the signal.
            self.assertLess(time.monotonic() - started, paper.STOP_SECONDS)
            for pid in pids:
                with self.assertRaises(ProcessLookupError):
                    os.kill(int(pid.stem), 0)


class PaperServerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.session = mock.create_autospec(paper.PaperSession, instance=True)
        self.session.status.return_value = {"state": "stopped"}
        self.server = PaperServer(0, self.session)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)

    def request(self, method: str, path: str, body: str = "", **headers: str) -> tuple[int, dict]:
        connection = http.client.HTTPConnection("127.0.0.1", self.server.server_port, timeout=5)
        self.addCleanup(connection.close)
        connection.request(method, path, body, {key.replace("_", "-"): value for key, value in headers.items()})
        response = connection.getresponse()
        return response.status, json.loads(response.read())

    def test_source_descriptions_and_defaults(self) -> None:
        catalog = editor_catalog()
        self.assertIn("base units", catalog["actor"]["quantity"]["text"].lower())
        self.assertIn("peak", catalog["strategy"]["drawdown_reduce"]["text"])
        for name, entry in catalog["signals"].items():
            for key, param in entry["params"].items():
                with self.subTest(name=name, key=key):
                    self.assertTrue(param["text"])
                    self.assertTrue(param["source"].endswith(".rs"))
        depth = catalog["signals"]["PriceForSize"]["params"]
        self.assertIn("insufficient displayed depth makes the signal invalid", depth["invalid_if_out_of_size"]["text"])
        self.assertEqual(depth["metric"]["default"], "mean")
        self.assertEqual(depth["exclude_own_orders"]["source"], "microprice.rs")

    def test_editor_choices_match_parameter_types(self):
        catalog = editor_catalog()
        self.assertEqual(catalog["actor"]["price_change_mode"]["choices"], [
            "cancel_then_submit", "cancel_and_submit", "submit_then_cancel", "modify",
        ])
        for name, signal in catalog["signals"].items():
            for key, param in signal["params"].items():
                with self.subTest(signal=name, key=key):
                    fixed = param["kind"] == "str" and key not in ("instrument", "expression", "key")
                    self.assertEqual(bool(param.get("choices")), fixed)
                    if fixed and "default" in param:
                        self.assertIn(param["default"], param["choices"])
        self.assertEqual(catalog["signals"]["PriceForSize"]["params"]["metric"]["choices"], ["mean", "bid", "ask"])
        self.assertIn("gross_add", catalog["signals"]["BookActivityImpulse"]["params"]["metric"]["choices"])

    def test_block_docs_cover_every_signal_and_actor(self) -> None:
        catalog = editor_catalog()
        docs = catalog["docs"]
        self.assertEqual(set(docs), set(catalog["signals"]) | {"Strategy", "Quoter", "Aggressor"})
        self.assertEqual(docs["LinearCombination"], "/signals/linear-combination")
        self.assertEqual(docs["PassiveOFIImpulse"], "/signals/passive-ofi-impulse")
        self.assertEqual(docs["EWCovariance"], "/signals/ew-covariance")
        root = Path(__file__).resolve().parents[1] / "docs"
        for name, route in docs.items():
            with self.subTest(name=name):
                self.assertTrue((root / (route.lstrip("/") + ".md")).is_file())

    def test_editor_assets(self) -> None:
        for path, mime in [
            ("/watch.js", "text/javascript"),
            ("/watch.css", "text/css"),
            ("/blocks.js", "text/javascript"),
            ("/block_controls.js", "text/javascript"),
            ("/blocks.css", "text/css"),
        ]:
            connection = http.client.HTTPConnection("127.0.0.1", self.server.server_port, timeout=5)
            self.addCleanup(connection.close)
            connection.request("GET", path)
            response = connection.getresponse()
            self.assertEqual(response.status, 200)
            self.assertEqual(response.headers.get_content_type(), mime)
            self.assertEqual(response.read(), PAGE_PATH.with_name(path[1:]).read_bytes())
        self.assertEqual(self.request("GET", "/session.py")[0], 404)

    def test_viewer_opens_the_simulated_strategy_log(self) -> None:
        name = paper.STATUS_STRATEGY_ID.removeprefix("Strategy:")
        self.assertIn(f"&log={name}&", PAGE_PATH.read_text(encoding="utf-8"))

    def test_create_and_update_named_strategy(self) -> None:
        for action in ("create", "save"):
            path = f"/api/{action}?name=My%20strategy"
            self.assertEqual(self.request("POST", path, STARTER)[0], 403)
            self.assertEqual(self.request("POST", path, STARTER, X_Monte_Paper="1")[0], 200)
            self.session.save_strategy.assert_called_with("My strategy", STARTER, create=action == "create")
        self.session.start.assert_not_called()

    def test_watchlist_requests_never_start_the_bot(self) -> None:
        lists = {"active": "BTC", "revision": 2, "lists": {"BTC": {"markets": ["KRAKEN.BTCUSD"],
                                                                  "layout": "charts", "minutes": 5}}}
        self.session.watchlists = lists
        self.assertEqual(self.request("GET", "/api/watchlists"), (200, lists))
        body = json.dumps(lists)
        self.assertEqual(self.request("POST", "/api/watchlists", body)[0], 403)
        self.assertEqual(self.request("POST", "/api/watchlists", body, X_Monte_Paper="1")[0], 200)
        self.session.update_watchlists.assert_called_once_with(body)
        self.session.start.assert_not_called()
        self.session.stop.assert_not_called()

    def test_import_returns_completed_strategy(self) -> None:
        strategy = json.loads(STARTER)
        strategy.pop("feeds")
        text = json.dumps(strategy)
        self.session.save_strategy.return_value = paper.complete_feeds(text)
        code, response = self.request("POST", "/api/create?name=Imported", text, X_Monte_Paper="1")
        self.assertEqual(code, 200)
        self.assertEqual(json.loads(response["strategy"])["feeds"], json.loads(STARTER)["feeds"])

    def test_source_settings_require_local_post_and_return_only_status(self):
        body = json.dumps({"venue": "pyth", "action": "save", "fields": {"PYTH_PRO_API_KEY": "placeholder"}})
        status = {"pyth": {"origin": "Session", "enabled": True}}
        self.session.source_status.return_value = status
        self.assertEqual(self.request("POST", "/api/sources", body)[0], 403)
        self.assertEqual(self.request("POST", "/api/sources", body, Origin="https://example.org", X_Monte_Paper="1")[0], 403)
        self.session.update_source.assert_not_called()
        self.assertEqual(self.request("POST", "/api/sources", body, X_Monte_Paper="1"), (200, status))
        self.session.update_source.assert_called_once_with(body)
        self.assertEqual(self.request("GET", "/api/sources"), (200, status))

    def test_runs_actions(self) -> None:
        self.assertEqual(self.request("GET", "/api/status"), (200, {"state": "stopped"}))
        self.assertEqual(self.request("POST", "/api/start", "{}", X_Monte_Paper="1")[0], 200)
        self.session.start.assert_called_once_with("{}")
        self.session.start.side_effect = paper.StrategyError("nope")
        self.assertEqual(self.request("POST", "/api/start", "{}", X_Monte_Paper="1"), (400, {"error": "nope"}))

    def test_sends_new_orders(self) -> None:
        self.session.orders.return_value = {"updates": []}
        for query, after in (("", 0), ("?after=12", 12), ("?after=x", 0)):
            self.assertEqual(self.request("GET", f"/api/orders{query}"), (200, {"updates": []}))
            self.session.orders.assert_called_with(after)

    def test_refuses_other_sites(self) -> None:
        self.assertEqual(self.request("GET", "/api/status", Host="evil.example")[0], 403)
        self.assertEqual(self.request("POST", "/api/stop")[0], 403)
        origin = {"Origin": "http://evil.example", "X_Monte_Paper": "1"}
        self.assertEqual(self.request("POST", "/api/stop", **origin)[0], 403)
        self.session.stop.assert_not_called()


if __name__ == "__main__":
    unittest.main()
