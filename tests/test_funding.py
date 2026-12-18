from __future__ import annotations

import csv
import json
from pathlib import Path
import struct
from tempfile import TemporaryDirectory
import unittest

from monte.deployment.services import DeploymentConfig, generate_deployment
from monte.market_data.catalog import build_catalog
from monte.strategy.simulation import run_strategy_simulation_binary
from tests.test_market_data_catalog import _avro_header, _zigzag

REPO = Path(__file__).resolve().parents[1]
FIXTURE = REPO / "tests/fixtures/simulations/binance_btcusdtp_2026-10-22_133500_133600"
ID = "BINANCE.BTCUSDTP"
DAY = 86_400_000_000_000


class FundingTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.config = json.loads((FIXTURE / "simulation.json").read_text())
        self.config.update(
            strategy_path=str(FIXTURE / "strategy.json"),
            include_funding=True,
            funding_root=str(self.root / "univ"),
            output={"states_csv": str(self.root / "states.csv")},
            starting_positions={ID: 1.0},
        )
        self.start = self.config["start_ns"]
        self.time = self.start + 1_000_000
        self.config["end_ns"] = self.start + 100_000_000

    def segment(self, rows, *, count=None):
        day = self.start // DAY * DAY
        path = self.root / f"univ/binance/usdm/funding/BTCUSDT/2026/10/22/{day}_{day + DAY}.avro"
        path.parent.mkdir(parents=True, exist_ok=True)
        header = _avro_header(
            {
                "avro.schema": (REPO / "crates/market_data/schemas/funding.avsc").read_bytes(),
                "market_definition": json.dumps({"instrument": ID}).encode(),
                "funding_coverage": json.dumps([day, day + DAY, len(rows) if count is None else count]).encode(),
            }
        )
        body = b""
        for ts, rate, price in rows:
            body += _zigzag(ts) + struct.pack("<d", rate)
            body += b"\0" if price is None else b"\2" + struct.pack("<d", price)
        if body:
            header += _zigzag(len(rows)) + _zigzag(len(body)) + body + bytes(16)
        path.write_bytes(header)

    def simulate(self, error=None):
        path = self.root / "simulation.json"
        path.write_text(json.dumps(self.config))
        result = run_strategy_simulation_binary(path, REPO)
        if error:
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(error, result.stderr)
            return
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def test_payment_runs_drawdown_between_packets(self):
        self.segment([(self.time, 0.002, 100000.0)])
        result = self.simulate()
        self.assertEqual(result["funding_quote"], -200.0)
        with (self.root / "states.csv").open() as f:
            states = list(csv.DictReader(f))
        self.assertEqual(states[-1]["timestamp"], str(self.time))
        self.assertEqual(states[-1]["state"], "stopped")
        self.assertLess(float(states[-1]["pnl"]), -190.0)
        self.assertEqual(
            build_catalog(market_data_root=self.root / "univ", catalog_root=self.root / "catalog").cataloged_segments, 1
        )

    def test_batch_signed_positions_and_mark_fallback(self):
        self.segment([(self.time, 0.0001, None)])
        self.config.pop("output")
        strategy = self.config.pop("strategy_path")
        self.config["strategy_cases"] = [
            {"name": name, "strategy_path": strategy, "starting_positions": {ID: position}}
            for name, position in [("long", 1.0), ("short", -1.0), ("flat", 0.0)]
        ]
        cases = self.simulate()["strategies"]
        self.assertAlmostEqual(cases["long"]["funding_quote"], -8.202, places=2)
        self.assertEqual(cases["short"]["funding_quote"], -cases["long"]["funding_quote"])
        self.assertEqual(cases["flat"]["funding_quote"], 0.0)

    def test_coverage_and_opt_out(self):
        self.simulate("funding_sync --instrument")
        self.segment([], count=1)
        self.simulate("incomplete funding segment")
        self.segment([(self.start - 1, 1.0, 1.0), (self.config["end_ns"], 1.0, 1.0)])
        self.assertEqual(self.simulate()["funding_quote"], 0.0)
        self.config["include_funding"] = False
        self.assertNotIn("funding_quote", self.simulate())

    def test_universal_collector(self):
        import os
        import shlex
        import subprocess
        import sys

        # Use the actual generated commands with a local object store.
        rclone = self.root / "rclone"
        rclone.write_text(f"""#!{sys.executable}
from pathlib import Path
import sys, shutil
command, path, *args = sys.argv[1:]
path = Path(path)
if command == "rcat":
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(sys.stdin.read())
else:
    assert command == "copy"
    for file in path.glob("*.json"):
        shutil.copy(file, args[0])
""")
        rclone.chmod(0o755)
        settings = dict(
            repo_path=str(REPO),
            python_bin=sys.executable,
            rclone_bin=str(rclone),
            rclone_remote=str(self.root / "archive"),
        )
        out = self.root / "collector"
        generate_deployment(DeploymentConfig.from_dict(dict(settings, colo="univ", funding_sync=True)), out)
        timer = out / "systemd/monte-funding-sync.timer"
        self.assertIn("*:05:00 UTC", timer.read_text())
        unit = (out / "systemd/monte-funding-sync.service").read_text()
        self.assertLess(unit.index("ExecStartPre="), unit.index("ExecStart="))
        refresh = shlex.split(unit.split("ExecStartPre=")[1].splitlines()[0])
        markets = self.root / "funding-sync.json"
        env = dict(os.environ, PYTHONPATH=str(REPO / "src"), MARKET_DATA_RECORDED_INSTRUMENTS=str(markets))

        def sync():
            subprocess.run(refresh, env=env, check=True)
            return json.loads(markets.read_text())["instruments"]

        def publish(colo, ids):
            bundle = self.root / colo
            folder = bundle / "etc/recorded-instruments"
            if not folder.exists():
                config = DeploymentConfig.from_dict(
                    dict(
                        settings,
                        colo=colo,
                        recorded_instruments_dir=str(folder),
                        recorders=[
                            dict(
                                name="swaps",
                                binary="okx_recorder",
                                instruments=[dict(inst_id="BTC-USDT-SWAP")],
                                extra_env={"OKX_CATEGORY": "perp"},
                            )
                        ],
                    )
                )
                generate_deployment(config, bundle)
            (folder / "swaps.json").write_text(json.dumps({"instruments": [dict(inst_id=i) for i in ids]}))
            script = (bundle / "bin/monte-catalog-upload.sh").read_text()
            line = next(line for line in script.splitlines() if "funding publish" in line)
            subprocess.run(["bash", "-ec", line], check=True, env=dict(env, REMOTE=settings["rclone_remote"]))

        btc = dict(venue="OKX", native="BTC-USDT-SWAP")
        eth = dict(venue="OKX", native="ETH-USDT-SWAP")
        publish("fal", [btc["native"]])
        self.assertEqual(sync(), [btc])
        publish("tok", [btc["native"]])
        publish("fal", [btc["native"], eth["native"]])
        self.assertEqual(sync(), [btc, eth])
        publish("fal", ["BTC-USDT"])
        self.assertEqual(sync(), [btc])
        publish("tok", ["BTC-USDT"])
        self.assertEqual(sync(), [])

        saved = markets.read_bytes()
        next((self.root / "archive").rglob("*.json")).write_text("invalid")
        result = subprocess.run(refresh, env=env, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(markets.read_bytes(), saved)

    def test_registered_perpetuals_match_prefetch(self):
        from monte.deployment.funding import registered_markets
        from monte.market_data.funding import FUNDING_VENUES, funding_instruments

        examples = {
            "AFPERPS": ({"clearing_house_id": "0x" + "a" * 64}, "0x" + "a" * 64, "BTCUSDCP"),
            "ATLAS": ({"market_id": 4294967297}, "4294967297", "BTCUSDTP"),
            "BASED": ({"category": "perp", "symbol": "BTCUSDT"}, "BTCUSDT", "BTCUSDTP"),
            "BITGET": ({"category": "perp", "symbol": "BTCUSDT"}, "BTCUSDT", "BTCUSDTP"),
            "CDC": ({"instrument_name": "BTCUSD-PERP"}, "BTCUSD-PERP", "BTCUSDP"),
            "EXTENDED": ({"market": "BTC-USD"}, "BTC-USD", "BTCUSDCP"),
            "GATE": ({"category": "perp", "symbol": "BTC_USDT"}, "BTC_USDT", "BTCUSDTP"),
            "KALSHI": ({"category": "perp", "ticker": "KXBTCPERP"}, "KXBTCPERP", "PERP.BTCUSDP"),
            "KUCOIN": ({"category": "perp", "symbol": "XBTUSDTM"}, "XBTUSDTM", "BTCUSDTP"),
            "LIGHTER": ({"market_index": 4097}, "4097", "PRLUSDCP"),
            "OKX": ({"inst_id": "BTC-USDT-SWAP"}, "BTC-USDT-SWAP", "BTCUSDTP"),
            "QFEX": ({"symbol": "AAPL-USD"}, "AAPL-USD", "AAPLUSDP"),
            "TRAVIX": ({"symbol": "BTC-USDC"}, "BTC-USDC", "BTCUSDCP"),
        }
        self.assertEqual(set(examples) | {"BINANCE", "BYBIT", "HYPERLIQUID"}, FUNDING_VENUES)
        recorders = [
            dict(
                binary="aftermath_perps_recorder" if venue == "AFPERPS" else f"{venue.lower()}_recorder",
                instruments=[item],
            )
            for venue, (item, _, _) in examples.items()
        ]
        for venue, spot in [
            ("atlas", {"market_id": 1}),
            ("okx", {"inst_id": "BTC-USDT"}),
            ("kalshi", {"category": "event", "ticker": "KXTESTP"}),
            ("cdc", {"instrument_name": "BTC_USD"}),
            ("extended", {"market": "BTCSPOT-USD"}),
            ("gate", {"category": "spot", "symbol": "BTC_USDT"}),
        ]:
            recorders.append(dict(binary=f"{venue}_recorder", instruments=[spot]))
        sources = []
        for index, recorder in enumerate(recorders):
            path = self.root / f"{index}.json"
            path.write_text(json.dumps({"instruments": recorder["instruments"]}))
            sources.append((recorder["binary"], path))
        self.assertEqual(
            json.loads(registered_markets(sources))["instruments"],
            [dict(venue=v, native=native) for v, (_, native, _) in examples.items()],
        )
        ids = [f"{v}.{symbol}" for v, (_, _, symbol) in examples.items()]
        payload = dict(
            include_funding=True,
            simulators=[dict(instrument=name) for name in ids + ["KALSHI.KXTESTP", "LIGHTER.ETHUSDC", "OKX.BTCUSDT"]],
        )
        self.assertEqual(funding_instruments(payload), ids)

    def test_new_funding_streams_are_cataloged(self):
        from monte.market_data.catalog import segment_from_path

        day = self.start // DAY * DAY
        for prefix, native, instrument in [
            ("atlas/perp", "4294967297", "ATLAS.BTCUSDTP"),
            ("lighter/perp", "1", "LIGHTER.BTCUSDCP"),
            ("okx/swap", "BTC-USDT-SWAP", "OKX.BTCUSDTP"),
            ("qfex", "AAPL-USD", "QFEX.AAPLUSDP"),
            ("kalshi/perp", "KXBTCPERP", "KALSHI.PERP.BTCUSDP"),
            ("travix", "BTC-USDC", "TRAVIX.BTCUSDCP"),
        ]:
            path = self.root / f"{prefix}/funding/{native}/2026/10/22/{day}_{day + DAY}.avro"
            path.parent.mkdir(parents=True)
            path.write_bytes(_avro_header({"market_definition": json.dumps({"instrument": instrument}).encode()}))
            segment = segment_from_path(self.root, path, closed_only=True)
            self.assertEqual(segment.partition.instrument_id, instrument)
            self.assertEqual(segment.source_stream, "funding")

    def test_local_prefetch_only_on_missing_coverage(self):
        from unittest.mock import patch

        with patch("monte.market_data.funding.prefetch_funding") as fetch:

            def populate(payload, _env, _repo):
                self.assertEqual(payload["simulator"]["instrument"], ID)
                self.segment([])
                return True

            fetch.side_effect = populate
            self.assertEqual(self.simulate()["funding_quote"], 0.0)
            self.assertEqual(self.simulate()["funding_quote"], 0.0)
            fetch.assert_called_once()

    def test_prefetch_only_simulated_perps_from_univ(self):
        from monte.signal_sampling.historical_research import (
            RemoteHistoricalResearchClient,
            RemoteHistoricalResearchConfig,
        )

        client = RemoteHistoricalResearchClient(
            RemoteHistoricalResearchConfig(host="example", colo="tok", fallback_colos=("trds",))
        )
        self.config.pop("funding_root")
        self.config.pop("simulator")
        self.config["simulators"] = [
            {"instrument": name} for name in [ID, "BINANCE.BTCUSDT", "BYBIT.ETHGBP", "HYPERLIQUID.OUTCOME.1P"]
        ]
        (command,) = client._funding_prefetch_commands(self.config, True)
        self.assertIn("--colo univ", command)
        self.assertIn("/data/market_data/univ", command)
        self.assertIn("--instrument " + ID, command)
        self.assertEqual(command.count("--instrument "), 1)
        self.assertNotIn("trds", command)
        self.config["include_funding"] = False
        self.assertEqual(client._funding_prefetch_commands(self.config, True), [])

    def test_settlement_at_start_with_venue_clock(self):
        self.config["simulator"].update(clock="venue", response_latency_ms=5)
        self.segment([(self.start, -0.0001, 100000.0)])
        self.assertEqual(self.simulate()["funding_quote"], 10.0)

    def test_recorded_funding_for_a_window_between_settlements(self):
        root = REPO / "tests/fixtures/funding/univ"
        summary = build_catalog(market_data_root=root, catalog_root=self.root / "catalog")
        self.assertEqual(summary.cataloged_segments, 3)
        self.config["funding_root"] = str(root)
        self.assertEqual(self.simulate()["funding_quote"], 0.0)
