from __future__ import annotations

import contextlib
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tarfile
from tempfile import TemporaryDirectory
import unittest

from monte.signal_sampling import BookSampler, SignalSamplingSpec
from monte.signal_sampling.historical_research import (
    HistoricalResearchClient,
    HistoricalResearchConfig,
    RemoteHistoricalResearchClient,
    RemoteHistoricalResearchConfig,
    _run_checked,
    partitions_for_range,
)
from monte.simulation_research import SimulationResearch
from monte.signals import Midpoint
from monte.strategy import (
    Quoter,
    SimulationCase,
    SIMULATION_CSVS,
    SimulationOutput,
    SimulatorConfig,
    Strategy,
    StrategySimulation,
    StrategySimulationBatch,
)


class HistoricalResearchTests(unittest.TestCase):
    def test_run_checked_includes_stdout_and_stderr_on_failure(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "historical research command failed") as error:
            _run_checked(
                [
                    "python3",
                    "-c",
                    (
                        "import sys; "
                        "print('out text'); "
                        "print('err text', file=sys.stderr); "
                        "sys.exit(7)"
                    ),
                ]
            )

        message = str(error.exception)
        self.assertIn("returncode: 7", message)
        self.assertIn("out text", message)
        self.assertIn("err text", message)

    def test_partitions_for_range_splits_by_day_and_deduplicates(self) -> None:
        partitions = partitions_for_range(
            ["KURU1.MONUSDC", "KURU1.MONUSDC", "COINBASE.MONUSD"],
            start="2026-06-01T12:00:00Z",
            end="2026-06-03T00:30:00Z",
        )

        self.assertEqual(
            partitions,
            [
                "KURU/MONUSDC/default/2026-06-01",
                "KURU/MONUSDC/default/2026-06-02",
                "KURU/MONUSDC/default/2026-06-03",
                "COINBASE/MONUSD/default/2026-06-01",
                "COINBASE/MONUSD/default/2026-06-02",
                "COINBASE/MONUSD/default/2026-06-03",
            ],
        )

    def test_prefetch_downloads_manifest_then_sidecar_and_segment_when_manifest_missing(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            market_data_root = root / "market_data"
            catalog_root = root / "catalog"
            segment_body = b"segment"
            relative = "coinbase/events/MON-USD/2026/06/20/100_200.avro"
            commands: list[list[str]] = []
            client = HistoricalResearchClient(
                HistoricalResearchConfig(
                    colo="fal",
                    market_data_root=market_data_root,
                    catalog_root=catalog_root,
                    remote="hetzner:team-bucket",
                )
            )

            def fake_runner(argv: list[str]) -> subprocess.CompletedProcess[str]:
                commands.append(argv)
                if argv[1] == "copy":
                    # The market directory's sidecar, copied whole into it.
                    local_dir = Path(argv[-1])
                    local_dir.mkdir(parents=True, exist_ok=True)
                    (local_dir / "legacy-market.json").write_text("{}", encoding="utf-8")
                    return subprocess.CompletedProcess(argv, 0, "", "")
                local_path = Path(argv[3])
                local_path.parent.mkdir(parents=True, exist_ok=True)
                if local_path.name == "manifest.json":
                    local_path.write_text(
                        json.dumps(
                            {
                                "segments": [
                                    {
                                        "path": relative,
                                        "start_ns": 100,
                                        "end_ns": 200,
                                        "closed": True,
                                        "byte_size": len(segment_body),
                                        "sha256": hashlib.sha256(segment_body).hexdigest(),
                                    }
                                ]
                            }
                        ),
                        encoding="utf-8",
                    )
                else:
                    local_path.write_bytes(segment_body)
                return subprocess.CompletedProcess(argv, 0, "", "")

            plans = client.prefetch(
                ["COINBASE.MONUSD"],
                start="2026-06-20T00:00:00Z",
                end="2026-06-20T00:01:00Z",
                runner=fake_runner,
            )

            self.assertEqual(len(plans), 2)
            self.assertEqual([action.kind for action in plans[0].actions], ["download_manifest"])
            self.assertEqual(
                [action.kind for action in plans[1].actions], ["download_sidecar", "download_segment"]
            )
            self.assertEqual([command[1] for command in commands], ["copyto", "copy", "copyto"])
            self.assertEqual(commands[1][-2], "hetzner:team-bucket/fal/market-data/v1/coinbase/events/MON-USD")
            self.assertTrue((market_data_root / relative).exists())
            self.assertTrue((market_data_root / "coinbase/events/MON-USD/legacy-market.json").exists())

    def test_signal_sampling_invokes_sampling_binary_with_market_data_env(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = root / "fake_signal_sampling.py"
            output_path = root / "samples.csv"
            binary.write_text(
                "\n".join(
                    [
                        "#!/usr/bin/env python3",
                        "import json",
                        "import os",
                        "import pathlib",
                        "import sys",
                        "payload = json.loads(sys.stdin.read())",
                        "path = pathlib.Path(payload['output_path'])",
                        "path.write_text('timestamp,mid\\n1,2\\n', encoding='utf-8')",
                        "print(os.environ['MARKET_DATA_ROOT'])",
                    ]
                ),
                encoding="utf-8",
            )
            binary.chmod(0o755)

            instrument = "COINBASE.MONUSD"
            mid = Midpoint(instrument)
            spec = SignalSamplingSpec(
                signals=[mid],
                output_signals=[mid],
                samplers=[BookSampler(instrument, bbo_price_only=True)],
                start_ts="2026-06-20T00:00:00Z",
                end_ts="2026-06-20T00:01:00Z",
            )
            client = HistoricalResearchClient(
                HistoricalResearchConfig(
                    colo="fal",
                    market_data_root=root / "market_data",
                    catalog_root=root / "catalog",
                    signal_sampling_binary_path=binary,
                )
            )

            result = client.sample_signals(spec, output_path=output_path, fetch=False)

            self.assertEqual(result.stdout.strip(), str(root / "market_data"))
            self.assertEqual(
                output_path.read_text(encoding="utf-8"),
                "timestamp,mid\n1,2\n",
            )

    def test_remote_sampling_prefetches_on_host_and_copies_result_back(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            output_path = root / "samples.csv"
            instrument = "COINBASE.MONUSD"
            mid = Midpoint(instrument)
            spec = SignalSamplingSpec(
                name="coinbase_demo",
                signals=[mid],
                output_signals=[mid],
                samplers=[BookSampler(instrument, bbo_price_only=True)],
                start_ts="2026-06-21T05:45:00Z",
                end_ts="2026-06-21T05:49:00Z",
            )
            client = RemoteHistoricalResearchClient(
                RemoteHistoricalResearchConfig(
                    host="hetzner",
                    user="monte",
                    repo_path="/srv/monte",
                    colo="tok",
                    remote="hetzner:your-bucket-name",
                    remote_rclone_config_path="/etc/monte/rclone.conf",
                    remote_output_root="/data/historical_outputs",
                )
            )
            commands: list[list[str]] = []
            uploaded_spec: dict[str, object] | None = None

            def fake_runner(argv: list[str]) -> subprocess.CompletedProcess[str]:
                nonlocal uploaded_spec
                commands.append(argv)
                if argv[0] == "scp" and not str(argv[-1]).startswith("monte@"):
                    Path(argv[-1]).write_text("timestamp,mid\n1,2\n", encoding="utf-8")
                if argv[0] == "scp" and str(argv[-1]).startswith("monte@"):
                    uploaded_spec = json.loads(Path(argv[-2]).read_text(encoding="utf-8"))
                return subprocess.CompletedProcess(argv, 0, "", "")

            stdout = io.StringIO()
            with contextlib.redirect_stdout(stdout):
                result = client.sample_signals(
                    spec,
                    output_path=output_path,
                    runner=fake_runner,
                )

            self.assertEqual(result.returncode, 0)
            progress = stdout.getvalue()
            self.assertRegex(
                progress,
                r"remote sampling completed at .+ in \d+\.\d{3}s",
            )
            self.assertRegex(
                progress,
                rf"remote sampling copied back to {output_path} in \d+\.\d{{3}}s",
            )
            self.assertEqual(
                output_path.read_text(encoding="utf-8"),
                "timestamp,mid\n1,2\n",
            )
            self.assertIsNotNone(uploaded_spec)
            assert uploaded_spec is not None
            self.assertEqual(
                uploaded_spec["output_path"],
                "/data/historical_outputs/coinbase_demo/samples.csv",
            )

            ssh_commands = [command[-1] for command in commands if command[0] == "ssh"]
            self.assertTrue(any("mkdir -p /data/historical_outputs/coinbase_demo" in command for command in ssh_commands))
            prefetch_run = next(
                command
                for command in ssh_commands
                if "scripts/signal_sampling/historical_research.py prefetch" in command
            )
            # A tok job fetches tok's prefixes into tok's trees.
            self.assertIn("--market-data-root /data/market_data/tok", prefetch_run)
            self.assertIn("--catalog-root /data/monte-catalog/tok", prefetch_run)
            self.assertIn("--remote hetzner:your-bucket-name --colo tok", prefetch_run)
            self.assertIn("RCLONE_CONFIG=/etc/monte/rclone.conf", prefetch_run)
            self.assertIn("--instrument COINBASE.MONUSD", prefetch_run)
            remote_run = next(command for command in ssh_commands if "target/release/signal_sampling" in command)
            self.assertNotIn("scripts/signal_sampling/historical_research.py prefetch", remote_run)
            self.assertIn(
                "MARKET_DATA_ROOT=/data/market_data/tok target/release/signal_sampling --spec /data/historical_outputs/coinbase_demo/spec.json",
                remote_run,
            )

    def test_remote_sampling_can_skip_prefetch(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            output_path = root / "samples.csv"
            instrument = "COINBASE.MONUSD"
            mid = Midpoint(instrument)
            spec = SignalSamplingSpec(
                name="coinbase_demo",
                signals=[mid],
                output_signals=[mid],
                samplers=[BookSampler(instrument, bbo_price_only=True)],
                start_ts="2026-06-21T05:45:00Z",
                end_ts="2026-06-21T05:49:00Z",
            )
            client = RemoteHistoricalResearchClient(
                RemoteHistoricalResearchConfig(
                    host="hetzner",
                    user="monte",
                    repo_path="/srv/monte",
                    colo="fal",
                    remote="hetzner:your-bucket-name",
                    remote_rclone_config_path="/etc/monte/rclone.conf",
                    remote_output_root="/data/historical_outputs",
                )
            )
            commands: list[list[str]] = []

            def fake_runner(argv: list[str]) -> subprocess.CompletedProcess[str]:
                commands.append(argv)
                if argv[0] == "scp" and not str(argv[-1]).startswith("monte@"):
                    Path(argv[-1]).write_text("timestamp,mid\n1,2\n", encoding="utf-8")
                return subprocess.CompletedProcess(argv, 0, "", "")

            stdout = io.StringIO()
            with contextlib.redirect_stdout(stdout):
                result = client.sample_signals(
                    spec,
                    output_path=output_path,
                    prefetch=False,
                    runner=fake_runner,
                )

            self.assertEqual(result.returncode, 0)
            self.assertIn("remote sampling completed at ", stdout.getvalue())
            self.assertIn("remote sampling copied back to ", stdout.getvalue())
            ssh_commands = [command[-1] for command in commands if command[0] == "ssh"]
            self.assertFalse(
                any("scripts/signal_sampling/historical_research.py prefetch" in c for c in ssh_commands),
                "no prefetch runs on the host",
            )
            remote_run = next(command for command in ssh_commands if "target/release/signal_sampling" in command)
            self.assertIn(
                "MARKET_DATA_ROOT=/data/market_data/fal target/release/signal_sampling --spec /data/historical_outputs/coinbase_demo/spec.json",
                remote_run,
            )

    def test_remote_sampling_sharded_trims_overlaps_and_concatenates_csv(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            output_path = root / "samples.csv"
            instrument = "COINBASE.MONUSD"
            mid = Midpoint(instrument)
            spec = SignalSamplingSpec(
                name="coinbase_demo",
                signals=[mid],
                output_signals=[mid],
                samplers=[BookSampler(instrument, bbo_price_only=True)],
                start_ts=0,
                end_ts=10_000_000_000,
            )
            client = RemoteHistoricalResearchClient(
                RemoteHistoricalResearchConfig(
                    host="hetzner",
                    user="monte",
                    repo_path="/srv/monte",
                    colo="fal",
                    remote_output_root="/data/historical_outputs",
                )
            )
            uploaded_specs: list[dict[str, object]] = []

            def fake_runner(argv: list[str]) -> subprocess.CompletedProcess[str]:
                if argv[0] == "scp" and str(argv[-1]).startswith("monte@"):
                    uploaded_specs.append(
                        json.loads(Path(argv[-2]).read_text(encoding="utf-8"))
                    )
                if argv[0] == "scp" and not str(argv[-1]).startswith("monte@"):
                    shard_name = Path(argv[-1]).name
                    rows_by_shard = {
                        "shard-0000.csv": "timestamp,mid\n0,10\n3000000000,13\n4000000000,14\n",
                        "shard-0001.csv": "timestamp,mid\n4000000000,24\n7000000000,27\n8000000000,28\n",
                        "shard-0002.csv": "timestamp,mid\n8000000000,38\n9000000000,39\n10000000000,40\n",
                    }
                    Path(argv[-1]).write_text(rows_by_shard[shard_name], encoding="utf-8")
                return subprocess.CompletedProcess(argv, 0, "", "")

            stdout = io.StringIO()
            with contextlib.redirect_stdout(stdout):
                result = client.sample_signals_sharded(
                    spec,
                    output_path=output_path,
                    shard_duration_seconds=4,
                    lookahead_padding_seconds=1,
                    init_lookback_seconds=2,
                    prefetch=False,
                    runner=fake_runner,
                )

            self.assertEqual(result.returncode, 0)
            self.assertEqual(
                output_path.read_text(encoding="utf-8"),
                "timestamp,mid\n"
                "0,10\n"
                "3000000000,13\n"
                "4000000000,24\n"
                "7000000000,27\n"
                "8000000000,38\n"
                "9000000000,39\n",
            )
            self.assertIn("remote sharded sampling wrote 6 rows", stdout.getvalue())
            self.assertEqual(
                [
                    (
                        spec_payload["name"],
                        spec_payload["init_ts"],
                        spec_payload["start_ts"],
                        spec_payload["end_ts"],
                    )
                    for spec_payload in uploaded_specs
                ],
                [
                    ("coinbase_demo_shard_0000", 0, 0, 5_000_000_000),
                    (
                        "coinbase_demo_shard_0001",
                        2_000_000_000,
                        4_000_000_000,
                        9_000_000_000,
                    ),
                    (
                        "coinbase_demo_shard_0002",
                        6_000_000_000,
                        8_000_000_000,
                        10_000_000_000,
                    ),
                ],
            )

    def test_remote_simulation_runs_on_host_and_copies_archive_back(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            output = SimulationOutput(root, {"fills", "states"})
            valuation = Midpoint("COINBASE.MONUSD")
            quoter = Quoter(
                valuation=valuation,
                instrument="KURU1.MONUSDC",
                quantity=1000,
                iterations_widen=3,
                iterations_max=3,
                baseline_edge_bps=0.5,
                prop_skew_entry=0,
                prop_skew_exit=0,
                prop_maintain=0,
            )
            simulation = StrategySimulation(
                strategy=Strategy(
                    actors=[quoter],
                    pnl_mark_signal=valuation,
                    pnl_monitor_params={
                        "drawdown_reduce": 500,
                        "drawdown_shutdown": 1000,
                    },
                ),
                market_data_root=Path("/local/market_data"),
                start_ns=1782018000000000000,
                end_ns=1782018300000000000,
                output=output,
                simulator=SimulatorConfig("KURU1.MONUSDC"),
                instruments=["KURU1.MONUSDC", "COINBASE.MONUSD"],
                tick_sizes={"KURU1.MONUSDC": 0.000001},
            )
            client = RemoteHistoricalResearchClient(
                RemoteHistoricalResearchConfig(
                    host="hetzner",
                    user="monte",
                    repo_path="/srv/monte",
                    colo="fal",
                    remote="hetzner:your-bucket-name",
                    remote_rclone_config_path="/etc/monte/rclone.conf",
                    remote_output_root="/data/historical_outputs",
                )
            )
            commands: list[list[str]] = []
            uploaded_files: dict[str, dict[str, object]] = {}

            def write_result_archive(path: Path) -> None:
                with tarfile.open(path, "w:gz") as archive:
                    for name, text in {
                        "fills.csv": "timestamp,response_type,response_detail\n1,fill,\n",
                        "states.csv": "timestamp,state\n1,normal\n",
                        "summary.json": json.dumps(
                            {
                                "pnl": 0.0,
                                "closed_usd": 0.0,
                                "instr_stats": {
                                    "KURU1.MONUSDC": {
                                        "ending_position": 0.0,
                                        "num_fills": 0,
                                        "num_submit_attempts": 1,
                                        "num_submit_rejects": 0,
                                        "num_submit_successes": 1,
                                        "num_cancel_attempts": 0,
                                        "num_cancel_rejects": 0,
                                        "num_cancel_successes": 0,
                                        "min_position": 0.0,
                                        "max_position": 0.0,
                                        "ending_mark_price": 0.0,
                                    }
                                },
                            }
                        ),
                    }.items():
                        data = text.encode("utf-8")
                        info = tarfile.TarInfo(name)
                        info.size = len(data)
                        archive.addfile(info, io.BytesIO(data))

            def fake_runner(argv: list[str]) -> subprocess.CompletedProcess[str]:
                commands.append(argv)
                if argv[0] == "scp" and not str(argv[-1]).startswith("monte@"):
                    write_result_archive(Path(argv[-1]))
                if argv[0] == "scp" and str(argv[-1]).startswith("monte@"):
                    remote_path = str(argv[-1]).split(":", 1)[1]
                    uploaded_files[Path(remote_path).name] = json.loads(
                        Path(argv[-2]).read_text(encoding="utf-8")
                    )
                return subprocess.CompletedProcess(argv, 0, "", "")

            stdout = io.StringIO()
            # CSVs an earlier run left that this one does not ask for.
            for name in ("actions.csv", "responses.csv"):
                (root / name).write_text("stale\n", encoding="utf-8")
            with contextlib.redirect_stdout(stdout):
                review = SimulationResearch(root / "review", "Test export", "Remote replay")
                result = client.run_simulation(simulation, runner=fake_runner, research=review)

            self.assertEqual(json.loads((review.directory / "summary.json").read_text()), result.summary)
            self.assertTrue((review.directory / "research.json").is_file())
            self.assertNotIn("strategy_path", (review.directory / "simulation.json").read_text())

            self.assertEqual(
                result.summary["instr_stats"]["KURU1.MONUSDC"]["num_submit_attempts"],
                1,
            )
            self.assertEqual(
                output.fills_csv.read_text(),
                "timestamp,response_type,response_detail\n1,fill,\n",
            )
            self.assertEqual(
                output.states_csv.read_text(),
                "timestamp,state\n1,normal\n",
            )
            self.assertFalse((root / "actions.csv").exists())
            self.assertFalse((root / "responses.csv").exists())
            self.assertEqual(
                (root / "summary.json").read_text(),
                json.dumps(
                    {
                        "pnl": 0.0,
                        "closed_usd": 0.0,
                        "instr_stats": {
                            "KURU1.MONUSDC": {
                                "ending_position": 0.0,
                                "num_fills": 0,
                                "num_submit_attempts": 1,
                                "num_submit_rejects": 0,
                                "num_submit_successes": 1,
                                "num_cancel_attempts": 0,
                                "num_cancel_rejects": 0,
                                "num_cancel_successes": 0,
                                "min_position": 0.0,
                                "max_position": 0.0,
                                "ending_mark_price": 0.0,
                            }
                        },
                    }
                ),
            )
            progress = stdout.getvalue()
            self.assertIn("remote simulation completed at ", progress)
            self.assertIn("remote simulation copied back to ", progress)
            self.assertIn("simulation.json", uploaded_files)
            self.assertIn("strategy.json", uploaded_files)
            uploaded_spec = uploaded_files["simulation.json"]
            uploaded_strategy = uploaded_files["strategy.json"]
            self.assertNotIn("strategy", uploaded_spec)
            self.assertEqual(uploaded_strategy["actors"][0]["type"], "Quoter")
            self.assertEqual(uploaded_spec["market_data_root"], "/data/market_data/fal")
            self.assertEqual(
                uploaded_spec["strategy_path"],
                (
                    "/data/historical_outputs/"
                    "simulation_KURU1.MONUSDC_1782018000000000000_1782018300000000000/"
                    "strategy.json"
                ),
            )
            self.assertEqual(
                uploaded_spec["output"],
                {
                    "fills_csv": (
                        "/data/historical_outputs/"
                        "simulation_KURU1.MONUSDC_1782018000000000000_1782018300000000000/"
                        "fills.csv"
                    ),
                    "states_csv": (
                        "/data/historical_outputs/"
                        "simulation_KURU1.MONUSDC_1782018000000000000_1782018300000000000/"
                        "states.csv"
                    ),
                },
            )

            ssh_commands = [command[-1] for command in commands if command[0] == "ssh"]
            prefetch_run = next(
                command
                for command in ssh_commands
                if "scripts/signal_sampling/historical_research.py prefetch" in command
            )
            self.assertIn("--instrument KURU1.MONUSDC", prefetch_run)
            self.assertIn("--instrument COINBASE.MONUSD", prefetch_run)
            remote_run = next(
                command
                for command in ssh_commands
                if "strategy_simulation" in command
            )
            self.assertIn(
                "MARKET_DATA_ROOT=/data/market_data/fal "
                "target/release/strategy_simulation "
                "--config /data/historical_outputs/"
                "simulation_KURU1.MONUSDC_1782018000000000000_1782018300000000000/"
                "simulation.json",
                remote_run,
            )
            self.assertIn("summary.json", remote_run)
            self.assertIn("fills.csv states.csv summary.json", remote_run)
            self.assertIn("tar -czf", remote_run)

    def test_remote_simulation_batch_runs_on_host_and_copies_archive_back(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            valuation = Midpoint("COINBASE.MONUSD")

            def strategy(edge_bps: float) -> Strategy:
                return Strategy(
                    actors=[
                        Quoter(
                            valuation=valuation,
                            instrument="KURU1.MONUSDC",
                            quantity=1000,
                            iterations_widen=3,
                            iterations_max=3,
                            baseline_edge_bps=edge_bps,
                            prop_skew_entry=0,
                            prop_skew_exit=0,
                            prop_maintain=0,
                        )
                    ],
                    pnl_mark_signal=valuation,
                    pnl_monitor_params={
                        "drawdown_reduce": 500,
                        "drawdown_shutdown": 1000,
                    },
                )

            batch = StrategySimulationBatch(
                cases=[
                    SimulationCase(
                        "edge_1",
                        strategy(1),
                        SimulationOutput(root / "edge_1", SIMULATION_CSVS),
                    ),
                    SimulationCase(
                        "edge_2",
                        strategy(2),
                        SimulationOutput(root / "edge_2"),
                    ),
                ],
                market_data_root=Path("/local/market_data"),
                start_ns=1782018000000000000,
                end_ns=1782018300000000000,
                simulator=SimulatorConfig("KURU1.MONUSDC"),
                instruments=["KURU1.MONUSDC", "COINBASE.MONUSD"],
                tick_sizes={"KURU1.MONUSDC": 0.000001},
                config_json=root / "simulation.json",
            )
            client = RemoteHistoricalResearchClient(
                RemoteHistoricalResearchConfig(
                    host="hetzner",
                    user="monte",
                    repo_path="/srv/monte",
                    colo="fal",
                    remote="hetzner:your-bucket-name",
                    remote_rclone_config_path="/etc/monte/rclone.conf",
                    remote_output_root="/data/historical_outputs",
                )
            )
            commands: list[list[str]] = []
            uploaded_files: dict[str, dict[str, object]] = {}

            summary = {
                "strategies": {
                    "edge_1": {
                        "pnl": 0.0,
                        "closed_usd": 0.0,
                        "instr_stats": {
                            "KURU1.MONUSDC": {
                                "ending_position": 0.0,
                                "num_fills": 0,
                                "num_submit_attempts": 1,
                                "num_submit_rejects": 0,
                                "num_submit_successes": 1,
                                "num_cancel_attempts": 0,
                                "num_cancel_rejects": 0,
                                "num_cancel_successes": 0,
                                "min_position": 0.0,
                                "max_position": 0.0,
                                "ending_mark_price": 0.0,
                            }
                        },
                    },
                    "edge_2": {
                        "pnl": 1.0,
                        "closed_usd": 1.0,
                        "instr_stats": {
                            "KURU1.MONUSDC": {
                                "ending_position": 1000.0,
                                "num_fills": 1,
                                "num_submit_attempts": 2,
                                "num_submit_rejects": 0,
                                "num_submit_successes": 2,
                                "num_cancel_attempts": 1,
                                "num_cancel_rejects": 0,
                                "num_cancel_successes": 1,
                                "min_position": 0.0,
                                "max_position": 1000.0,
                                "ending_mark_price": 0.0,
                            }
                        },
                    },
                }
            }

            def write_result_archive(path: Path) -> None:
                with tarfile.open(path, "w:gz") as archive:
                    files = {
                        "edge_1/actions.csv": "timestamp,action_type\n1,submit\n",
                        "edge_1/responses.csv": (
                            "timestamp,response_type,response_detail\n1,accepted,\n"
                        ),
                        "edge_1/fills.csv": (
                            "timestamp,response_type,response_detail\n1,fill,\n"
                        ),
                        "edge_1/states.csv": "timestamp,state\n1,normal\n",
                        "summary.json": json.dumps(summary),
                    }
                    for name, text in files.items():
                        data = text.encode("utf-8")
                        info = tarfile.TarInfo(name)
                        info.size = len(data)
                        archive.addfile(info, io.BytesIO(data))

            def fake_runner(argv: list[str]) -> subprocess.CompletedProcess[str]:
                commands.append(argv)
                if argv[0] == "scp" and not str(argv[-1]).startswith("monte@"):
                    write_result_archive(Path(argv[-1]))
                if argv[0] == "scp" and str(argv[-1]).startswith("monte@"):
                    remote_path = str(argv[-1]).split(":", 1)[1]
                    uploaded_files[remote_path] = json.loads(
                        Path(argv[-2]).read_text(encoding="utf-8")
                    )
                return subprocess.CompletedProcess(argv, 0, "", "")

            # CSVs an earlier run of edge_2 left, which this one does not ask for.
            (root / "edge_2").mkdir()
            for name in ("actions.csv", "responses.csv", "fills.csv", "states.csv"):
                (root / "edge_2" / name).write_text("stale\n", encoding="utf-8")
            stdout = io.StringIO()
            with contextlib.redirect_stdout(stdout):
                review = SimulationResearch(root / "review", "Test export", "Remote replay", baseline="edge_1")
                result = client.run_simulation_batch(batch, runner=fake_runner, research=review)

            self.assertEqual(json.loads((review.directory / "summary.json").read_text()), result.summary)
            self.assertTrue((review.directory / "research.json").is_file())
            self.assertNotIn("strategy_path", (review.directory / "simulation.json").read_text())

            self.assertEqual(result.summary, summary)
            self.assertEqual(
                (root / "edge_1" / "actions.csv").read_text(),
                "timestamp,action_type\n1,submit\n",
            )
            self.assertEqual(
                (root / "edge_1" / "fills.csv").read_text(),
                "timestamp,response_type,response_detail\n1,fill,\n",
            )
            # edge_2 did not ask for its CSVs.
            for name in ("actions.csv", "responses.csv", "fills.csv", "states.csv"):
                self.assertFalse((root / "edge_2" / name).exists(), name)
            self.assertEqual((root / "summary.json").read_text(), json.dumps(summary))
            # Each case also gets its own summary, as a local batch writes it.
            for name in ("edge_1", "edge_2"):
                self.assertEqual(
                    json.loads((root / name / "summary.json").read_text()),
                    summary["strategies"][name],
                )
            progress = stdout.getvalue()
            self.assertIn("remote simulation batch completed at ", progress)
            self.assertIn("remote simulation batch copied back to ", progress)

            uploaded_spec_path = next(
                path for path in uploaded_files if path.endswith("/simulation.json")
            )
            uploaded_spec = uploaded_files[uploaded_spec_path]
            self.assertNotIn("output", uploaded_spec)
            self.assertEqual(
                [case["name"] for case in uploaded_spec["strategy_cases"]],
                ["edge_1", "edge_2"],
            )
            self.assertTrue(
                uploaded_spec["strategy_cases"][0]["strategy_path"].endswith(
                    "/edge_1/strategy.json"
                )
            )
            self.assertTrue(
                uploaded_spec["strategy_cases"][0]["output"]["fills_csv"].endswith(
                    "/edge_1/fills.csv"
                )
            )
            self.assertEqual(uploaded_spec["strategy_cases"][1]["output"], {})
            strategy_uploads = [
                path for path in uploaded_files if path.endswith("/strategy.json")
            ]
            self.assertEqual(len(strategy_uploads), 2)
            ssh_commands = [command[-1] for command in commands if command[0] == "ssh"]
            remote_run = next(
                command
                for command in ssh_commands
                if "strategy_simulation" in command
            )
            self.assertIn("edge_1", remote_run)
            self.assertIn("edge_2", remote_run)
            self.assertIn("summary.json", remote_run)


class ColoResearchConfigTests(unittest.TestCase):
    def test_a_config_defaults_to_its_colos_trees_and_prefixes(self) -> None:
        config = HistoricalResearchConfig(colo="tok", remote="hetzner:your-bucket-name")

        self.assertEqual(config.market_data_root, Path("/data/market_data/tok"))
        self.assertEqual(config.catalog_root, Path("/data/monte-catalog/tok"))
        self.assertEqual(config.object_store.data_prefix, "tok/market-data/v1")
        self.assertEqual(config.object_store.catalog_prefix, "tok/catalog/v1")

    def test_a_config_requires_a_valid_colo_name(self) -> None:
        with self.assertRaisesRegex(ValueError, "colo must be"):
            HistoricalResearchConfig(colo="NYC")

    def test_a_config_file_gives_bases_and_names_its_colo(self) -> None:
        config = HistoricalResearchConfig.from_dict(
            {"colo": "tok", "market_data_root": "/mnt/md", "catalog_root": "/mnt/cat"}
        )
        self.assertEqual(config.market_data_root, Path("/mnt/md/tok"))
        self.assertEqual(config.catalog_root, Path("/mnt/cat/tok"))
        with self.assertRaisesRegex(ValueError, "data_prefix is derived from colo"):
            HistoricalResearchConfig.from_dict(
                {"colo": "fal", "market_data_root": "/a", "catalog_root": "/b", "data_prefix": "x"}
            )

    def test_a_remote_config_reads_the_services_bases_for_the_chosen_colo(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "host.json").write_text(json.dumps({"host": "fal.example"}))
            (root / "services.json").write_text(
                json.dumps({"colo": "fal", "market_data_root": "/mnt/md", "rclone_remote": "h:b"})
            )
            config = RemoteHistoricalResearchConfig.from_deployment_files(
                root / "host.json", root / "services.json", colo="tok"
            )
        self.assertEqual(config.colo, "tok")
        self.assertEqual(str(config.market_data_root), "/mnt/md/tok")
        self.assertEqual(str(config.catalog_root), "/data/monte-catalog/tok")


if __name__ == "__main__":
    unittest.main()
