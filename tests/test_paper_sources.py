"""The settings API reports connection state, never credential values."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest import mock

from monte.paper import session, sources


class SourceTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.paper = session.PaperSession(self.root, dict.fromkeys(session.BINARIES, Path("unused")), Path("unused"))
        self.addCleanup(self.paper.close)
        self.directory = self.paper.directory
        self.directory.listings["pyth"] = {"PYTH.CRYPTO.BTCUSD": {"pyth_lazer_id": 1}}
        self.directory.listings["kalshi"] = {
            "KALSHI.KXTEST": {"category": "event", "ticker": "KXTEST"},
            "KALSHI.PERP.BTCUSDP": {"category": "perp", "ticker": "KXBTCPERP"},
        }
        self.fields = {"PYTH_PRO_API_KEY": "example-placeholder"}

    def change(self, action, venue="pyth", **options):
        with mock.patch.object(self.directory, "_launch"):
            self.paper.update_source(json.dumps({"action": action, "venue": venue, **options}))

    def watch(self, *names):
        self.paper.update_watchlists(json.dumps({
            "revision": self.paper.watchlists["revision"], "active": "A",
            "lists": {"A": {"markets": list(names), "layout": "charts", "minutes": 5}},
        }))

    def test_session_only_and_hidden_markets(self):
        name = "PYTH.CRYPTO.BTCUSD"
        listing = self.directory.snapshot()
        self.assertNotIn(name, listing["markets"])
        self.assertNotIn("DB.EQUSM.SPY", listing["markets"])
        self.assertNotIn("KALSHI", listing["native"])
        self.change("save", fields=self.fields)
        self.assertIn(name, self.directory.snapshot()["markets"])
        self.assertFalse(self.paper.sources.path.exists())
        self.watch(name)
        self.assertEqual(self.paper._recorders["pyth"].env["PYTH_PRO_API_KEY"], "example-placeholder")
        self.assertNotIn("PYTH_PRO_API_KEY", self.paper._recorders["lighter"].env)
        self.assertNotIn("example-placeholder", json.dumps(self.paper.source_status()))
        self.change("disable")
        self.assertNotIn("pyth", self.paper._recorders)
        self.assertNotIn(name, self.directory.snapshot()["markets"])
        self.change("enable")
        self.assertIn("pyth", self.paper._recorders)
        self.change("forget")
        self.assertNotIn("pyth", self.paper._recorders)
        self.assertEqual(self.paper.source_status()["pyth"], {"origin": "", "enabled": False})

    def test_local_persistence_and_removal(self):
        self.change("save", fields=self.fields, remember=True)
        path = self.paper.sources.path
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        loaded = sources.DataSources(self.root, set())
        self.assertEqual(loaded.enabled, {"pyth"})
        self.assertEqual(loaded.environment("pyth")["PYTH_PRO_API_KEY"], "example-placeholder")
        self.change("disable")
        self.assertFalse(sources.DataSources(self.root, set()).enabled)
        self.change("forget")
        self.assertNotIn("example-placeholder", path.read_text())

    def test_environment_precedence_and_disable(self):
        with mock.patch.dict(os.environ, {"DATABENTO_API_KEY": "external"}):
            config = sources.DataSources(self.root, {"databento"})
            self.assertEqual(config.status()["databento"]["origin"], "Environment")
            self.assertNotIn("DATABENTO_API_KEY", config.environment("pyth"))
            config.update("databento", "save", {"DATABENTO_API_KEY": "session"}, False)
            self.assertEqual(config.environment("databento")["DATABENTO_API_KEY"], "session")
            config.update("databento", "forget", {}, False)
            self.assertFalse(config.enabled)
            config.update("databento", "enable", {}, False)
            self.assertEqual(config.environment("databento")["DATABENTO_API_KEY"], "external")

    def test_only_whitelisted_fields(self):
        for fields in ({}, self.fields | {"PYTH_PRO_WS_URLS": "wss://example.invalid"}, {"PYTH_PRO_API_KEY": "a\nb"}):
            with self.assertRaises(ValueError):
                self.change("save", fields=fields)
        with self.assertRaises(ValueError):
            self.change("save", "kalshi", fields={"KALSHI_API_KEY_ID": "id", "KALSHI_PRIVATE_KEY_PATH": "/path"})
        with self.assertRaises(ValueError):
            self.change("save", "../outside", fields=self.fields)

    def test_probe_is_separate_and_redacted(self):
        with mock.patch.object(subprocess, "run") as run:
            self.change("test", fields=self.fields)
            args, kwargs = run.call_args
            self.assertEqual(args[0], ["unused", "--check-connection", "pyth"])
            self.assertEqual(kwargs["env"]["PYTH_PRO_API_KEY"], "example-placeholder")
            self.assertEqual(kwargs["stderr"], subprocess.DEVNULL)
            self.assertFalse(self.paper.sources.enabled)
            self.assertFalse(self.paper.sources.path.exists())
            run.side_effect = subprocess.CalledProcessError(1, "example-placeholder")
            with self.assertRaisesRegex(ValueError, "^Connection failed") as error:
                self.change("test", fields=self.fields)
            self.assertNotIn("example-placeholder", str(error.exception))

    def test_kalshi_separates_categories_and_protects_active_feeds(self):
        self.change("save", "kalshi", fields={
            "KALSHI_API_KEY_ID": "example",
            "KALSHI_PRIVATE_KEY_PEM": "-----BEGIN PRIVATE KEY-----\nplaceholder\n-----END PRIVATE KEY-----",
        })
        self.watch("KALSHI.KXTEST", "KALSHI.PERP.BTCUSDP")
        for group, category in (("kalshi", "event"), ("kalshi_perp", "perp")):
            child = self.paper._recorders[group]
            self.assertEqual(child.command[-1], "kalshi")
            self.assertEqual(child.env["KALSHI_CATEGORY"], category)
            instruments = json.loads(Path(child.env["MARKET_DATA_RECORDED_INSTRUMENTS"]).read_text())
            self.assertEqual([row["category"] for row in instruments["instruments"]], [category])
        with mock.patch.object(self.paper, "_required", {"KALSHI.PERP.BTCUSDP"}):
            with self.assertRaisesRegex(session.StrategyError, "Stop the strategy"):
                self.change("disable", "kalshi")
        self.assertTrue(self.paper.source_status()["kalshi"]["enabled"])
        self.change("disable", "kalshi")
        self.assertNotIn("kalshi_perp", self.paper._recorders)
        self.assertNotIn("kalshi", self.paper._recorders)
