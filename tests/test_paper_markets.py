"""Paper market discovery and subscription tests. No requests to venues."""

import json
from pathlib import Path
import tempfile
import time
import unittest
from unittest import mock
import urllib.error

from monte.paper import markets, session


class ListingTests(unittest.TestCase):
    def listing(self, venue, *responses):
        with mock.patch.object(markets, "_json", side_effect=responses):
            return markets.discover(venue)

    def test_lighter_and_coinbase(self):
        books = [{"symbol": "BTC", "multiplier": "1", "market_id": 1, "market_type": "perp"},
                 {"symbol": "BTC/USDC", "multiplier": "1", "market_id": 2, "market_type": "spot"},
                 {"symbol": "OTHER", "multiplier": "2", "market_id": 3, "market_type": "perp"}]
        self.assertEqual(self.listing("lighter", {"order_books": books}), {
            "LIGHTER.BTCUSDCP": {"market_index": 1}, "LIGHTER.BTCUSDC": {"market_index": 2},
        })
        product = {"base_currency": "BTC", "quote_currency": "USD", "status": "online", "id": "BTC-USD"}
        self.assertEqual(self.listing("coinbase", [product]), {"COINBASE.BTCUSD": {"product_id": "BTC-USD"}})
        with self.assertRaises(ValueError):
            self.listing("coinbase", [product, product | {"id": "other"}])

    def test_binance_perpetual_and_spot_are_distinct(self):
        row = {"symbol": "ETHUSDT", "quoteAsset": "USDT", "marginAsset": "USDT", "status": "TRADING"}
        listed = self.listing("binance", {"symbols": [row]}, {"symbols": [
            row | {"contractType": "PERPETUAL"}, row | {"contractType": "DELIVERY", "symbol": "DATED"},
        ]})
        self.assertEqual(listed, {"BINANCE.ETHUSDT": {"category": "spot", "symbol": "ETHUSDT"},
                                  "BINANCE.ETHUSDTP": {"category": "perp", "symbol": "ETHUSDT"}})

    def test_bybit_pagination_and_okx_contracts(self):
        row = {"symbol": "ETHUSDT", "status": "Trading", "quoteCoin": "USDT", "settleCoin": "USDT"}
        listed = self.listing("bybit", {"result": {"list": [row]}},
                              {"result": {"list": [], "nextPageCursor": "more"}},
                              {"result": {"list": [row | {"contractType": "LinearPerpetual"}]}})
        self.assertEqual(listed["BYBIT.ETHUSDTP"], {"category": "linear", "symbol": "ETHUSDT"})
        swap = {"state": "live", "instType": "SWAP", "ctType": "linear", "ctMult": "1",
                "ctValCcy": "ETH", "settleCcy": "USDT", "instId": "ETH-USDT-SWAP"}
        self.assertEqual(self.listing("okx", {"data": []}, {"data": [swap, swap | {"ctType": "inverse"}]}),
                         {"OKX.ETHUSDTP": {"inst_id": "ETH-USDT-SWAP"}})

    def test_kraken_pairs(self):
        pair = {"wsname": "XBT/USD", "status": "online", "lot": "unit5", "lot_multiplier": 1}
        self.assertEqual(self.listing("kraken", {"result": {"XXBTZUSD": pair}}),
                         {"KRAKEN.BTCUSD": {"pair": "BTC/USD"}})
        future = {"symbol": "PF_XBTUSD", "type": "flexible_futures", "base": "BTC", "quote": "USD",
                  "tradeable": True, "suspended": False, "isExpired": False, "contractSize": 1,
                  "contractValueTradePrecision": 4, "tickSize": 1}
        self.assertEqual(self.listing("kraken_futures", {"instruments": [future]}),
                         {"KRAKEN.BTCUSDP": {"pair": "PF_XBTUSD"}})

    def test_hyperliquid_names(self):
        result = self.listing("hyperliquid", {
            "tokens": [{"name": "USDC", "index": 0}, {"name": "FOO", "index": 1}],
            "universe": [{"tokens": [1, 0], "name": "@7"}],
        }, [{"universe": [{"name": "xyz:BAR"}, {"name": "OLD", "isDelisted": True}]}],
            {}, {"outcomes": [{"description": "short:A", "outcome": 2, "sideSpecs": [{"name": "template:{short}"}]}]})
        self.assertEqual(result, {"HYPERLIQUID.FOOUSDC": {"coin": "@7"},
                                  "HYPERLIQUID.XYZ.BARUSDCP": {"coin": "xyz:BAR"},
                                  "HYPERLIQUID.OUTCOME.2_A": {"coin": "#20"}})

    def test_paper_rules_do_not_change_recorder_settings(self):
        btc = dict(active=True, assetName="BTC", collateralAssetName="USD", type="PERPETUAL", name="BTC-USD")
        for tick in ("0.1", "nan", "0", None):
            config = dict(minPriceChange=tick, minOrderSizeChange="0.00001", minOrderSize="0.0001")
            market = self.listing("extended", {"data": [dict(btc, tradingConfig=config)]})["EXTENDED.BTCUSDCP"]
            self.assertEqual(json.loads(json.dumps(market)), {"market": "BTC-USD"})
            if tick == "0.1":
                self.assertEqual(market.rules.venue, dict(type="Extended", market_name="BTC-USD", tick_size=0.1))
                self.assertEqual((market.rules.step, market.rules.minimum), (0.00001, 0.0001))
            else:
                self.assertIsNone(market.rules)

    def test_futures_rules_and_contract_units(self):
        from monte.paper.trading import Market

        kraken = Market({"pair": "PF_XBTUSD"}, "kraken_futures", {
            "tickSize": 0.5, "contractValueTradePrecision": 4, "makerProtectionMillis": 20,
        })
        config = session.sim_config(0, "KRAKEN.BTCUSDP", kraken.rules)
        self.assertEqual(config["simulators"][0]["kraken_futures"], dict(tick_size=0.5, maker_protection_millis=20))
        self.assertEqual(config["size_steps"], {"KRAKEN.BTCUSDP": 0.0001})
        okx = Market({"inst_id": "BTC-USDT-SWAP"}, "okx", dict(
            instType="SWAP", ctVal="0.01", tickSz="0.1", lotSz="0.01", minSz="0.1",
        ))
        self.assertEqual((okx.rules.step, okx.rules.minimum), (0.0001, 0.001))
        self.assertEqual(okx.rules.venue["leverage"], 1)

    def test_extended_excludes_rfq_and_preserves_native_name(self):
        btc = dict(active=True, assetName="BTC", collateralAssetName="USD", type="PERPETUAL", name="BTC-USD")
        rows = [btc, dict(btc, type="SPOT", assetName="BTCSPOT", name="BTCSPOT-USD"),
                dict(btc, name="OTHER", isRfq=True), dict(btc, name="OLD", active=False)]
        self.assertEqual(self.listing("extended", {"data": rows}), {
            "EXTENDED.BTCUSDCP": {"market": "BTC-USD"}, "EXTENDED.BTCUSDC": {"market": "BTCSPOT-USD"},
        })

    def test_centralized_listings(self):
        gate = dict(base="BTC", quote="USDT", id="BTC_USDT", trade_status="tradable")
        perp = dict(name="BTC_USDT", type="direct", in_delisting=False, status="trading",
                    quanto_multiplier="0.01", order_price_round="0.1")
        self.assertEqual(self.listing("gate", [gate], [perp, dict(perp, name="BAD_USDT", in_delisting=True)]), {
            "GATE.BTCUSDT": {"category": "spot", "symbol": "BTC_USDT"},
            "GATE.BTCUSDTP": {"category": "perp", "symbol": "BTC_USDT"},
        })
        bitget = dict(status="online", category="SPOT", symbol="BTCUSDT", baseCoin="BTC", quoteCoin="USDT")
        self.assertEqual(self.listing("bitget", {"data": [bitget]}, {"data": [
            dict(bitget, category="USDT-FUTURES", type="perpetual"), dict(bitget, status="offline")]}), {
            "BITGET.BTCUSDT": {"category": "spot", "symbol": "BTCUSDT"},
            "BITGET.BTCUSDTP": {"category": "perp", "symbol": "BTCUSDT"},
        })
        spot = dict(symbol="BTC-USDT", tradingStatus="1", baseCurrency="BTC", quoteCurrency="USDT")
        future = dict(spot, symbol="XBTUSDTM", baseCurrency="XBT", settlementCurrency="USDT",
                      contractType="0", isInverse=False, unitSize="0.001")
        self.assertEqual(self.listing("kucoin", {"data": {"list": [spot]}},
                                      {"data": {"list": [future, dict(future, symbol="BAD", isInverse=True)]}}), {
            "KUCOIN.BTCUSDT": {"category": "spot", "symbol": "BTC-USDT"},
            "KUCOIN.BTCUSDTP": {"category": "perp", "symbol": "XBTUSDTM"},
        })

    def test_recorder_names_and_entry_shapes(self):
        btc = dict(symbol="BTCUSDT", status="TRADING", contractType="PERPETUAL", baseAsset="BTC",
                   marginAsset="USDT", quoteAsset="USDT")
        usd = dict(btc, symbol="BTC-USD", quoteAsset="USD", marginAsset="USD", contractType="CryptoPerp")
        atlas = dict(btc, kind="perp", status="ACTIVE", multiplier="1", marketId=2**32 + 2)
        coin = dict(coinName="USDC", coinId="1")
        contract = dict(contractName="BTCUSDC", quoteCoinId="1", contractId="99", enableTrade=True)
        cdc = dict(symbol="BTCUSD-PERP", inst_type="PERPETUAL_SWAP", tradable=True,
                   base_ccy="BTC", quote_ccy="USD", contract_size="1")
        cases = [
            ("aster", {"symbols": [btc]}, "BTCUSDTP", {"symbol": "BTCUSDT"}),
            ("based", {"symbols": [btc]}, "BTCUSDTP", {"symbol": "BTCUSDT", "category": "perp"}),
            ("atlas", {"result": [atlas, dict(atlas, marketId=2)]}, "BTCUSDTP", {"market_id": 2**32 + 2}),
            ("arcus", {"markets": [dict(usd, status="ONLINE", type="PERPETUAL", marketDisplayName="BTC-USD")]},
             "BTCUSDGP", {"market": "BTC-USD"}),
            ("bulk", [usd], "BTCUSDCP", {"symbol": "BTC-USD"}),
            ("bullet", {"symbols": [usd]}, "BTCUSDCP", {"symbol": "BTC-USD"}),
            ("cdc", {"result": {"data": [cdc, dict(cdc, symbol="BAD", contract_size="10")]}},
             "BTCUSDP", {"instrument_name": "BTCUSD-PERP"}),
            ("edgex", {"data": {"coinList": [coin], "contractList": [contract]}}, "BTCUSDCP", {"contract_id": "99"}),
            ("gum", [{"symbol": "BTC", "status": "active"}], "BTCUSDCP", {"symbol": "BTC"}),
            ("ondo", {"result": {"perps": {"tradingPairs": [{"market": "BTC-USD.P", "tradingState": "TRADING"}]}}},
             "BTCUSDP", {"market": "BTC-USD.P"}),
            ("phoenix", {"markets": [{"symbol": "BRK.B", "marketStatus": "active"}]}, "BRKBUSDCP", {"symbol": "BRK.B"}),
            ("qfex", {"data": [dict(symbol="CL-USD", status="ACTIVE", base_asset="CL", quote_asset="USD")]},
             "CLUSDP", {"symbol": "CL-USD"}),
            ("travix", {"contracts": [dict(id=1, symbol="BTC-USDC", trade_coin="BTC", settle_coin="USDC", status=1)]},
             "BTCUSDCP", {"symbol": "BTC-USDC"}),
            ("upbit", [{"market": "KRW-BTC"}], "BTCKRW", {"market": "KRW-BTC"}),
        ]
        for venue, response, symbol, entry in cases:
            with self.subTest(venue=venue):
                name = venue.upper() + "." + symbol
                self.assertEqual(self.listing(venue, response), {name: entry})
                self.assertEqual(markets.native_stream(name, entry), (venue, entry))

    def test_prediction_markets(self):
        poly = dict(enableOrderBook=True, acceptingOrders=True, slug="end-of-year", clobTokenIds='["123"]',
                    outcomes='["Yes"]')
        self.assertEqual(self.listing("polymarket", [poly, dict(poly, closed=True, slug="old")]),
                         {"POLYMARKET.END-OF-YEAR_YES_A665A459": {"token_id": "123"}})
        margin = [dict(ticker=t, status="active") for t in ("KXEURUSDPERP", "KXBTCPERP")]
        event = dict(ticker="KXBTC-ABC", status="active", market_type="binary")
        self.assertEqual(self.listing("kalshi", {"markets": margin}, {"markets": [event]}), {
            "KALSHI.PERP.EURUSDP": {"category": "perp", "ticker": "KXEURUSDPERP"},
            "KALSHI.PERP.BTCUSDP": {"category": "perp", "ticker": "KXBTCPERP"},
            "KALSHI.KXBTC-ABC": {"category": "event", "ticker": "KXBTC-ABC"},
        })

    def test_sui_and_pyth(self):
        market = dict(objectId="0x" + "a"*64, marketParams={"baseAssetSymbol": "BTCUSD"},
                      collateralCoinType="0x123::usdc::USDC")
        self.assertEqual(self.listing("aftermath_perps", {"marketDatas": [{"market": market}]}),
                         {"AFPERPS.BTCUSDCP": {"clearing_house_id": market["objectId"]}})
        row = dict(state="stable", asset_type="crypto", symbol="Crypto.BTC/USD", min_channel="real_time", pyth_lazer_id=1)
        self.assertEqual(self.listing("pyth", [row, dict(row, state="inactive"), dict(row, symbol="Crypto.XP")]),
                         {"PYTH.CRYPTO.BTCUSD": {"pyth_lazer_id": 1}})

    def test_pendle_separate_token_subscriptions(self):
        token = dict(decimals=18, symbol="SY-st-ETH-scaled18")
        row = dict(chainId=143, address="0x"+"a"*40, pt=token, yt=token, sy=token, accountingAsset=token,
                   expiry="2099-01-04T00:00:00.000Z", isActive=True, isWhitelistedLimitOrder=True)
        page = {"total": 1, "results": [row]}
        for venue in ("pendle", "pendle_lob"):
            result = self.listing(venue, *([page]*9))
            self.assertEqual(len(result), 2)
            for name, entry in result.items():
                self.assertTrue(name.endswith(f".143.{entry['kind'].upper()}_STETH_04JAN2099_AAAAAA"))
                self.assertEqual(markets.native_stream(name, entry), (venue, entry))


class DirectoryTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.paper = session.PaperSession(self.root, dict.fromkeys(session.BINARIES, Path("unused")), Path("unused"))
        self.addCleanup(self.paper.close)
        self.directory = self.paper.directory

    def test_aftermath_requires_sui_node_for_discovery(self):
        venue = "aftermath_perps"
        name = "AFPERPS.BTCUSDCP"
        entry = {"clearing_house_id": "0x" + "a" * 64}
        self.directory.path(venue).write_text(json.dumps({name: entry}))
        for url, enabled in (("", False), ("  ", False), ("https://node.example", True)):
            with self.subTest(url=url), mock.patch.dict("os.environ", SUI_GRPC_URL=url):
                directory = markets.MarketDirectory(self.root, session.STREAMS)
                with mock.patch.object(markets.threading, "Thread"):
                    directory.refresh()
                listing = directory.snapshot()
                self.assertEqual(name in listing["markets"], enabled)
                self.assertEqual(venue in listing["pending"], enabled)
                self.assertEqual(directory.streams()[name], (venue, entry))

    def test_cache_survives_region_block(self):
        instrument = "COINBASE.BTCUSD"
        with mock.patch.object(markets, "discover", return_value={instrument: {"product_id": "BTC-USD"}}):
            self.directory._load("coinbase")
        restored = markets.MarketDirectory(self.root, session.STREAMS)
        error = urllib.error.HTTPError("url", 451, "Unavailable", {}, None)
        with mock.patch.object(markets, "discover", side_effect=error), self.assertLogs(markets.LOG):
            restored._load("coinbase")
        self.assertIn(instrument, restored.snapshot()["markets"])
        self.assertEqual(restored.snapshot()["errors"]["coinbase"], "Region blocked")
        data = json.loads(session.STARTER_PATH.read_text())
        data["signals"][2]["instrument"] = instrument
        completed = session.complete_feeds(json.dumps(data), restored.streams())
        self.assertIn({"instrument": instrument}, json.loads(completed)["feeds"])

    def test_registration_is_local_and_validated(self):
        item = {"instrument": "GATE.ETHUSDT", "entry": {"category": "spot", "symbol": "ETH_USDT"}}
        self.directory.register(json.dumps(item))
        restored = markets.MarketDirectory(self.root, session.STREAMS)
        self.assertEqual(restored.streams()[item["instrument"]], ("gate", item["entry"]))
        for bad in (item | {"instrument": "../path"}, item | {"entry": {}}, item | {"instrument": "LIGHTER.X"}):
            with self.assertRaises(ValueError):
                restored.register(json.dumps(bad))

    def test_presets_are_available_offline_but_not_subscribed(self):
        for venue, rows in markets.PRESETS.items():
            for symbol, entry in rows.items():
                name = markets.PREFIX.get(venue, venue.upper()) + "." + symbol
                self.assertEqual(self.directory.streams()[name], markets.native_stream(name, entry))
        self.assertEqual(self.paper._subscribed, session.STREAMS)

    def test_second_extended_market_restarts_only_its_recorder(self):
        btc = {"EXTENDED.BTCUSDCP": ("extended", {"market": "BTC-USD"})}
        both = btc | {"EXTENDED.ETHUSDCP": ("extended", {"market": "ETH-USD"})}
        self.paper._configure(session.STREAMS | btc)
        first = self.paper._recorders["extended"]
        other = self.paper._recorders["lighter"]
        with mock.patch.object(self.paper, "_bot", mock.Mock()), mock.patch.object(self.paper, "_required", set(btc)):
            with self.assertRaisesRegex(session.StrategyError, "Stop the strategy"):
                self.paper._configure(session.STREAMS | both)
            self.assertIs(self.paper._recorders["extended"], first)
        self.paper._configure(session.STREAMS | both)
        self.assertIsNot(self.paper._recorders["extended"], first)
        self.assertIs(self.paper._recorders["lighter"], other)
        self.assertEqual(len(json.loads((self.root / "extended_instruments.json").read_text())["instruments"]), 2)

    def test_missing_setup_stops_retries_without_exposing_logs(self):
        name = "KALSHI.PERP.BTCUSDP"
        self.paper._configure(session.STREAMS | {name: ("kalshi", {"category": "perp", "ticker": "KXBTCPERP"})})
        process = self.paper._recorders["kalshi_perp"]
        process.log_path.write_text("private details\nKALSHI_API_KEY_ID is required")
        with mock.patch.object(self.paper, "streams", [process]), mock.patch.object(
            self.paper._closing, "wait", side_effect=[False, True]
        ), mock.patch.object(process, "start") as start:
            self.paper._watch_streams()
            start.assert_not_called()
        self.assertEqual(self.paper.status()["feed_status"][name], "Needs Kalshi API key")

    def test_reuse_and_release(self):
        target = session.STREAMS | {"KRAKEN.BTCUSD": ("kraken", {"pair": "BTC/USD"}),
                                    "COINBASE.BTCUSD": ("coinbase", {"product_id": "BTC-USD"})}
        original = self.paper._recorders["coinbase"]
        self.paper._configure(target)
        self.assertIs(original, self.paper._recorders["coinbase"])
        self.assertEqual(json.loads((self.root / "kraken_instruments.json").read_text()),
                         {"instruments": [{"pair": "BTC/USD"}]})
        self.paper._configure(session.STREAMS)
        self.assertNotIn("kraken", self.paper._recorders)
        self.assertEqual(self.paper._subscribed, session.STREAMS)

    def test_watcher_cannot_start_a_second_writer_during_launch(self):
        self.paper._opened = True
        def check_start(process):
            self.assertNotIn(process, self.paper.streams)
        with mock.patch.object(session.Process, "start", autospec=True, side_effect=check_start) as start:
            self.paper._configure(session.STREAMS | {"KRAKEN.BTCUSD": ("kraken", {"pair": "BTC/USD"})})
            start.assert_called_once()
        self.assertIn(self.paper._recorders["kraken"], self.paper.streams)

    def test_failed_check_keeps_the_running_bot(self):
        self.paper._opened = True
        self.directory.listings["kraken"] = {"KRAKEN.BTCUSD": {"pair": "BTC/USD"}}
        data = json.loads(session.STARTER_PATH.read_text())
        data["feeds"].append({"instrument": "KRAKEN.BTCUSD"})
        bot = mock.Mock()
        with mock.patch.object(self.paper, "_bot", bot), mock.patch.object(session.Process, "start"), \
                mock.patch.object(self.paper, "_prepare", return_value=(json.dumps(data), session.TRADED_INSTRUMENT, session.STARTER_RULES)), \
                mock.patch.object(self.paper, "_check_prices", side_effect=session.StrategyError("Unavailable")):
            with self.assertRaisesRegex(session.StrategyError, "Unavailable"):
                self.paper.start(json.dumps(data))
            bot.stop.assert_not_called()
            self.assertNotIn("kraken", self.paper._recorders)
            self.assertFalse(self.paper.strategy_path.exists())

    def test_only_recent_valid_two_sided_books_are_live(self):
        book = {"instrument": "A", "valid": True, "best_bid": {"price": 1}, "best_ask": {"price": 2},
                "last_update_ns": time.time_ns()}
        self.assertEqual(session.live_books({"books": [book, book | {"instrument": "B", "valid": False},
                          book | {"instrument": "C", "last_update_ns": 1}, book | {"instrument": "D", "best_ask": None}]}),
                         {"A"})
