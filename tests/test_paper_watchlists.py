"""Chart selections persist without controlling a paper strategy."""

import json
from pathlib import Path
import tempfile
import unittest
from unittest import mock

from monte.paper import session, watchlists


class WatchlistTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.paper = self.create_session()
        self.paper.directory.listings["kraken"] = {
            "KRAKEN.BTCUSD": {"pair": "BTC/USD"}, "KRAKEN.ETHUSD": {"pair": "ETH/USD"},
        }
        self.btc = {"markets": ["KRAKEN.BTCUSD"], "layout": "compare", "minutes": 15}

    def create_session(self):
        paper = session.PaperSession(self.root, dict.fromkeys(session.BINARIES, Path("unused")), Path("unused"))
        self.addCleanup(paper.close)
        return paper

    def update(self, active, group):
        current = self.paper.watchlists
        self.paper.update_watchlists(json.dumps({
            "revision": current["revision"], "active": active, "lists": current["lists"] | {active: group},
        }))

    def test_selection_and_order_restore_with_cached_directory(self):
        with mock.patch("monte.paper.markets.discover", return_value=self.paper.directory.listings["kraken"]):
            self.paper.directory._load("kraken")
        group = self.btc | {"markets": ["KRAKEN.ETHUSD", "KRAKEN.BTCUSD"]}
        self.update("Pairs", group)
        self.assertIsNone(self.paper._bot)
        restored = self.create_session()
        self.assertEqual(restored.watchlists["active"], "Pairs")
        self.assertEqual(restored.watchlists["lists"]["Pairs"], group)
        self.assertIn("KRAKEN.ETHUSD", restored._subscribed)
        self.assertFalse(restored.library_path.exists())
        self.assertFalse(restored.strategy_path.exists())

    def test_removing_a_chart_keeps_the_running_bots_feed(self):
        self.update("BTC", self.btc)
        recorder = self.paper._recorders["kraken"]
        with mock.patch.object(self.paper, "_bot", mock.Mock()) as bot:
            self.paper._required = {"KRAKEN.BTCUSD"}
            self.update("Empty", self.btc | {"markets": []})
            self.assertIs(self.paper._recorders["kraken"], recorder)
            self.assertIn("KRAKEN.BTCUSD", self.paper._subscribed)
            bot.stop.assert_not_called()
        self.paper._required.clear()
        self.update("Empty", self.btc | {"markets": []})
        self.assertNotIn("kraken", self.paper._recorders)

    def test_start_stop_and_failed_apply_keep_watched_markets(self):
        self.update("BTC", self.btc)
        self.paper._opened = True
        text = session.STARTER_PATH.read_text()
        with mock.patch.object(self.paper, "_prepare", return_value=(text, session.TRADED_INSTRUMENT, session.STARTER_RULES)), \
                mock.patch.object(self.paper, "_check_prices") as check, \
                mock.patch.object(self.paper, "_replace"):
            self.paper.start(text)
            self.assertNotIn("KRAKEN.BTCUSD", check.call_args.args[0])
            self.assertIn("KRAKEN.BTCUSD", self.paper._subscribed)
            check.side_effect = session.StrategyError("Missing prices")
            with self.assertRaises(session.StrategyError):
                self.paper.start(text)
            self.paper.stop()
            self.assertIn("KRAKEN.BTCUSD", self.paper._subscribed)

    def test_rejects_invalid_and_stale_updates(self):
        stale = json.dumps(self.paper.watchlists)
        self.update("BTC", self.btc)
        with self.assertRaisesRegex(ValueError, "another tab"):
            self.paper.update_watchlists(stale)
        for change in ({"layout": "bad"}, {"markets": ["UNKNOWN.INVALID"]},
                       {"minutes": True}, {"markets": ["KRAKEN.BTCUSD"] * 2}):
            with self.subTest(change), self.assertRaises(ValueError):
                self.update("BTC", self.btc | change)
        self.assertEqual(watchlists.read_watchlists(self.root, []), self.paper.watchlists)
        self.assertEqual(self.paper.watchlists["lists"]["BTC"], self.btc)

    def test_write_error_rolls_back_subscription(self):
        with mock.patch.object(watchlists, "save_watchlists", side_effect=OSError("full")):
            with self.assertRaises(OSError):
                self.update("BTC", self.btc)
        self.assertNotIn("kraken", self.paper._recorders)
        self.assertEqual(self.paper.watchlists["revision"], 0)
