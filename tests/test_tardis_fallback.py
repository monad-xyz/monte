from __future__ import annotations

import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest

from monte.market_data.fallback import (
    allows_tardis_fallback,
    find_catalog_gaps,
    get_latency_between,
    get_latency_between_ns,
    get_tardis_colo_for_exchange,
    get_tardis_shift_ns,
    missing_tardis_backfill_message,
    validate_fallback_colos,
)
from monte.signal_sampling.historical_research import HistoricalResearchConfig


class TardisFallbackTests(unittest.TestCase):
    def test_tardis_colo_and_latency_matrix(self) -> None:
        self.assertEqual(get_tardis_colo_for_exchange("coinbase"), "nova")
        self.assertEqual(get_tardis_colo_for_exchange("COINBASE"), "nova")
        self.assertEqual(get_tardis_colo_for_exchange("kraken"), "lon")
        self.assertEqual(get_tardis_colo_for_exchange("polymarket"), "lon")
        self.assertEqual(get_tardis_colo_for_exchange("binance-futures"), "tok")
        self.assertEqual(get_tardis_colo_for_exchange("upbit"), "tok")
        self.assertIsNone(get_tardis_colo_for_exchange("unknown-exchange"))

        self.assertEqual(get_latency_between("tok", "nova"), 106)
        self.assertEqual(get_latency_between("nova", "tok"), 106)
        self.assertEqual(get_latency_between("tok", "lon"), 112)
        self.assertEqual(get_latency_between("tok", "fal"), 118)
        self.assertEqual(get_latency_between("tok", "tok"), 0)
        self.assertIsNone(get_latency_between("tok", "mars"))

        self.assertEqual(
            get_tardis_shift_ns("COINBASE.BTCUSD", "tok"),
            get_latency_between_ns("nova", "tok"),
        )
        self.assertEqual(get_tardis_shift_ns("BINANCE.BTCUSDT", "tok"), 0)
        self.assertEqual(
            get_tardis_shift_ns("BINANCE.BTCUSDT", "fal"),
            get_latency_between_ns("tok", "fal"),
        )
        self.assertIsNone(get_tardis_shift_ns("KURU2.MONUSDC", "tok"))

    def test_validate_fallback_colos_accepts_known_colos_and_rejects_unknown(self) -> None:
        self.assertEqual(validate_fallback_colos("tok", ["trds"]), ("trds",))
        self.assertEqual(validate_fallback_colos("fal", ["trds"]), ("trds",))
        self.assertEqual(validate_fallback_colos("tok", ["trds", "trds"]), ("trds",))
        self.assertEqual(validate_fallback_colos("fal", []), ())
        with self.assertRaises(ValueError):
            validate_fallback_colos("mars", ["trds"])
        with self.assertRaises(ValueError):
            validate_fallback_colos("tok", ["fal"])

    def test_allows_tardis_fallback_zero_shift_and_cross_colo(self) -> None:
        for inst in (
            "BINANCE.BTCUSDT",
            "BITGET.BTCUSDTP",
            "BYBIT.BTCUSDTP",
            "GATE.BTCUSDTP",
            "HYPERLIQUID.BTCUSDCP",
            "LIGHTER.BTCUSDCP",
            "OKX.BTCUSDTP",
            "UPBIT.BTCKRW",
        ):
            self.assertTrue(allows_tardis_fallback(inst), inst)
            self.assertTrue(allows_tardis_fallback(inst, target_colo="tok"), inst)
            self.assertTrue(allows_tardis_fallback(inst, target_colo="fal"), inst)

        # Cross-region venues are excluded from zero-shift mode, but enabled
        # when target_colo is specified (shifted by get_latency_between).
        self.assertFalse(allows_tardis_fallback("COINBASE.BTCUSD"))
        self.assertTrue(allows_tardis_fallback("COINBASE.BTCUSD", target_colo="tok"))
        self.assertFalse(allows_tardis_fallback("KRAKEN.BTCUSD"))
        self.assertTrue(allows_tardis_fallback("KRAKEN.BTCUSD", target_colo="tok"))
        self.assertFalse(allows_tardis_fallback("KURU2.MONUSDC", target_colo="tok"))

    def test_find_catalog_gaps_detects_missing_segment_and_bridges_rotation(self) -> None:
        day_start = 1_796_083_200_000_000_000
        seg = 900 * 1_000_000_000  # 15 min
        with TemporaryDirectory() as tmp:
            cat = Path(tmp)
            manifest_path = cat / "BINANCE" / "BTCUSDTP" / "default" / "2026-12-01" / "manifest.json"
            manifest_path.parent.mkdir(parents=True, exist_ok=True)
            manifest = {
                "instrument_id": "BINANCE.BTCUSDTP",
                "segments": [
                    {"start_ns": day_start, "end_ns": day_start + seg},
                    {"start_ns": day_start + seg + 2_000_000_000, "end_ns": day_start + 2 * seg},
                    {"start_ns": day_start + 3 * seg, "end_ns": day_start + 4 * seg},
                ],
            }
            manifest_path.write_text(json.dumps(manifest), encoding="utf-8")

            gaps = find_catalog_gaps(
                cat,
                "BINANCE.BTCUSDTP",
                day_start,
                day_start + 4 * seg,
            )
            self.assertEqual(gaps, [(day_start + 2 * seg, day_start + 3 * seg)])

    def test_missing_tardis_backfill_message_has_command(self) -> None:
        day_start = 1_796_083_200_000_000_000
        msg = missing_tardis_backfill_message(
            "OKX.BTCUSDTP",
            day_start,
            day_start + 900_000_000_000,
            "/data/market_data/trds",
        )
        self.assertIn("scripts/market_data/backfill.py run", msg)
        self.assertIn("--exchange tardis", msg)
        self.assertIn("2026-12-01T00:00:00Z", msg)
        self.assertIn("2026-12-01T00:15:00Z", msg)
        self.assertIn("/data/market_data/trds", msg)

    def test_historical_research_config_from_dict_with_trds_fallback(self) -> None:
        with TemporaryDirectory() as tmp:
            for primary_colo in ("tok", "fal"):
                cfg = HistoricalResearchConfig.from_dict(
                    {
                        "colo": primary_colo,
                        "fallback_colos": ["trds"],
                        "market_data_root": f"{tmp}/md",
                        "catalog_root": f"{tmp}/cat",
                        "remote": "hetzner:algo-trading",
                    }
                )
                self.assertEqual(cfg.fallback_colos, ("trds",))
                self.assertEqual(cfg.fallback_market_data_root, Path(f"{tmp}/md/trds"))
                self.assertEqual(cfg.fallback_catalog_root, Path(f"{tmp}/cat/trds"))
                self.assertIsNotNone(cfg.tardis_fallback_object_store)

            with self.assertRaises(ValueError):
                HistoricalResearchConfig.from_dict(
                    {
                        "colo": "mars",
                        "fallback_colos": ["trds"],
                        "market_data_root": f"{tmp}/md",
                        "catalog_root": f"{tmp}/cat",
                    }
                )

    def test_prefetch_falls_back_on_missing_primary_manifest_and_errors_with_backfill_cmd(
        self,
    ) -> None:
        import subprocess
        from monte.signal_sampling.historical_research import HistoricalResearchClient

        day_start = 1_796_083_200_000_000_000  # 2026-12-01T00:00:00Z
        day_end = day_start + 900_000_000_000
        with TemporaryDirectory() as tmp:
            cfg = HistoricalResearchConfig(
                colo="tok",
                fallback_colos=("trds",),
                market_data_root=Path(tmp) / "md" / "tok",
                catalog_root=Path(tmp) / "cat" / "tok",
                fallback_market_data_root=Path(tmp) / "md" / "trds",
                fallback_catalog_root=Path(tmp) / "cat" / "trds",
                remote="hetzner:bucket",
            )
            client = HistoricalResearchClient(cfg)

            def missing_remote_runner(argv: list[str]) -> subprocess.CompletedProcess[str]:
                raise subprocess.CalledProcessError(1, argv, stderr="object not found")

            # Both primary and trds remote manifests are missing -> must NOT crash
            # with raw CalledProcessError; must raise FileNotFoundError with
            # actionable tardis_backfill instructions.
            with self.assertRaises(FileNotFoundError) as ctx:
                client.prefetch(
                    ["BINANCE.BTCUSDT"],
                    start=day_start,
                    end=day_end,
                    execute=True,
                    runner=missing_remote_runner,
                )
            msg = str(ctx.exception)
            self.assertIn("scripts/market_data/backfill.py run", msg)
            self.assertIn("--exchange tardis", msg)

    def test_remote_research_client_forwards_fallback_and_provenance(self) -> None:
        from monte.signal_sampling.historical_research import (
            RemoteHistoricalResearchClient,
            RemoteHistoricalResearchConfig,
        )

        cfg = RemoteHistoricalResearchConfig(
            host="research.example",
            colo="tok",
            fallback_colos=("trds",),
            market_data_root="/data/market_data/tok",
            catalog_root="/data/monte-catalog/tok",
            fallback_market_data_root="/data/market_data/trds",
            fallback_catalog_root="/data/monte-catalog/trds",
        )
        client = RemoteHistoricalResearchClient(cfg)
        prefetch_cmd = client._remote_prefetch_command(
            instruments=["COINBASE.BTCUSD"],
            start="2026-12-01T00:00:00Z",
            end="2026-12-01T01:00:00Z",
            channel="default",
            refresh_manifest=False,
        )
        self.assertIn("--fallback-colo trds", prefetch_cmd)
        self.assertIn("--fallback-market-data-root /data/market_data/trds", prefetch_cmd)

        sampling_cmd = client._remote_signal_sampling_command(
            "/tmp/spec.json", "/tmp/out.csv"
        )
        self.assertIn("MARKET_DATA_COLO=tok", sampling_cmd)
        self.assertIn("MARKET_DATA_FALLBACK_ROOT=/data/market_data/trds", sampling_cmd)
        self.assertIn("MARKET_DATA_PROVENANCE_PATH=/tmp/out.csv.source_manifest.json", sampling_cmd)

        sim_cmd = client._remote_simulation_command(
            "/tmp/run/simulation.json", "/tmp/run/summary.json"
        )
        self.assertIn("MARKET_DATA_COLO=tok", sim_cmd)
        self.assertIn("MARKET_DATA_FALLBACK_ROOT=/data/market_data/trds", sim_cmd)
        self.assertIn("MARKET_DATA_PROVENANCE_PATH=/tmp/run/source_manifest.json", sim_cmd)

    def test_is_missing_remote_manifest_error_specificity(self) -> None:
        from monte.signal_sampling.cloud_prefetch import _is_missing_remote_manifest_error

        # CalledProcessError exit codes 3/4 -> missing
        self.assertTrue(
            _is_missing_remote_manifest_error(
                subprocess.CalledProcessError(3, ["rclone", "copyto"], stderr="")
            )
        )
        self.assertTrue(
            _is_missing_remote_manifest_error(
                subprocess.CalledProcessError(4, ["rclone", "copyto"], stderr="")
            )
        )
        # run_labelled RuntimeError with returncode 3 or 4 -> missing
        self.assertTrue(
            _is_missing_remote_manifest_error(
                RuntimeError(
                    "rclone failed\nreturncode: 3\ncommand: rclone copyto a b\nstdout:\n\nstderr:\n"
                )
            )
        )
        # Path containing "404" in command line on a 403/auth error -> NOT missing
        self.assertFalse(
            _is_missing_remote_manifest_error(
                RuntimeError(
                    "rclone failed\nreturncode: 1\n"
                    "command: rclone copyto http://127.0.0.1:4040/bucket/manifest.json /tmp/404/m.json\n"
                    "stdout:\n\nstderr:\n403 Forbidden: AccessDenied"
                )
            )
        )
        # Config error -> NOT missing
        self.assertFalse(
            _is_missing_remote_manifest_error(
                RuntimeError(
                    "rclone failed\nreturncode: 1\ncommand: rclone copyto a b\n"
                    "stdout:\n\nstderr:\ndidn't find section in config file"
                )
            )
        )

    def test_prefetch_refresh_manifest_keeps_local_manifest_on_missing_remote(self) -> None:
        from monte.signal_sampling.cloud_prefetch import prefetch_market_data

        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            catalog_root = root / "catalog"
            market_root = root / "market"
            manifest_path = (
                catalog_root
                / "BINANCE"
                / "BTCUSDT"
                / "default"
                / "2026-12-01"
                / "manifest.json"
            )
            manifest_path.parent.mkdir(parents=True, exist_ok=True)
            manifest_path.write_text(
                json.dumps(
                    {
                        "segments": [
                            {
                                "path": "binance/spot/events/BTCUSDT/2026/12/01/1796083200000000000_1796084100000000000.avro",
                                "size_bytes": 123,
                            }
                        ]
                    }
                ),
                encoding="utf-8",
            )

            seen_cmds: list[list[str]] = []

            def fake_runner(argv: list[str]) -> subprocess.CompletedProcess[str]:
                seen_cmds.append(list(argv))
                if any("manifest.json" in part for part in argv):
                    raise subprocess.CalledProcessError(
                        3, argv, stderr="ERROR : object not found"
                    )
                return subprocess.CompletedProcess(argv, 0, stdout="", stderr="")

            from monte.market_data.sync import ObjectStore

            prefetch_market_data(
                instruments=["BINANCE.BTCUSDT"],
                start="2026-12-01T00:00:00Z",
                end="2026-12-01T00:15:00Z",
                market_data_root=market_root,
                catalog_root=catalog_root,
                store=ObjectStore.for_colo("hetzner:bucket", "tok"),
                refresh_manifest=True,
                execute=True,
                ignore_missing_manifest=True,
                runner=fake_runner,
            )
            # Must have attempted manifest refresh AND still proceeded to download the segment.
            self.assertTrue(any("manifest.json" in " ".join(c) for c in seen_cmds))
            self.assertTrue(any(".avro" in " ".join(c) for c in seen_cmds))

    def test_merge_provenance_manifests_and_extract_optional_archive_file(self) -> None:
        import tarfile
        from monte.signal_sampling.historical_research import (
            _extract_optional_archive_file,
            _merge_provenance_manifests,
        )

        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            m1 = root / "shard-0000.csv.source_manifest.json"
            m2 = root / "shard-0001.csv.source_manifest.json"
            m1.write_text(
                json.dumps(
                    {
                        "BINANCE.BTCUSDT": [
                            {
                                "source": "primary",
                                "colo": "tok",
                                "recording_colo": "tok",
                                "start_ns": 100,
                                "end_ns": 200,
                                "shift_ns": 0,
                            }
                        ]
                    }
                ),
                encoding="utf-8",
            )
            m2.write_text(
                json.dumps(
                    {
                        "BINANCE.BTCUSDT": [
                            {
                                "source": "primary",
                                "colo": "tok",
                                "recording_colo": "tok",
                                "start_ns": 200,
                                "end_ns": 300,
                                "shift_ns": 0,
                            },
                            {
                                "source": "tardis_fallback",
                                "colo": "trds",
                                "recording_colo": "tok",
                                "start_ns": 300,
                                "end_ns": 400,
                                "shift_ns": 0,
                            },
                        ]
                    }
                ),
                encoding="utf-8",
            )
            merged_path = root / "out.csv.source_manifest.json"
            self.assertTrue(_merge_provenance_manifests([m1, m2], output_path=merged_path))
            merged = json.loads(merged_path.read_text(encoding="utf-8"))
            self.assertEqual(
                merged["BINANCE.BTCUSDT"],
                [
                    {
                        "source": "primary",
                        "colo": "tok",
                        "recording_colo": "tok",
                        "start_ns": 100,
                        "end_ns": 300,
                        "shift_ns": 0,
                    },
                    {
                        "source": "tardis_fallback",
                        "colo": "trds",
                        "recording_colo": "tok",
                        "start_ns": 300,
                        "end_ns": 400,
                        "shift_ns": 0,
                    },
                ],
            )

            # Optional archive extraction succeeds whether source_manifest.json is present or absent.
            src_manifest = root / "source_manifest.json"
            src_manifest.write_text('{"BINANCE.BTCUSDT": []}', encoding="utf-8")
            tar_with = root / "with.tar.gz"
            with tarfile.open(tar_with, "w:gz") as tf:
                tf.add(src_manifest, arcname="source_manifest.json")
            out_with = root / "extracted_manifest.json"
            with tarfile.open(tar_with, "r:gz") as tf:
                _extract_optional_archive_file(tf, "source_manifest.json", out_with)
            self.assertEqual(out_with.read_text(encoding="utf-8"), '{"BINANCE.BTCUSDT": []}')

            tar_without = root / "without.tar.gz"
            with tarfile.open(tar_without, "w:gz") as tf:
                pass
            out_without = root / "missing_manifest.json"
            with tarfile.open(tar_without, "r:gz") as tf:
                _extract_optional_archive_file(tf, "source_manifest.json", out_without)
            self.assertFalse(out_without.exists())

    def test_tardis_backfill_defaults_segment_spool_to_none(self) -> None:
        import os
        from unittest.mock import patch
        from monte.market_data.backfill import BackfillRequest, build_backfill_plan

        with TemporaryDirectory() as tmp:
            req = BackfillRequest(
                exchange="tardis",
                write_start_ns=1_796_940_000_000_000_000,
                write_end_ns=1_796_941_312_000_000_000,
                market_data_root=Path(tmp) / "trds",
                staging_root=Path(tmp) / "staging",
                repo_root=Path(tmp),
            )
            with patch.dict(os.environ, {}, clear=False):
                os.environ.pop("MARKET_DATA_SEGMENT_SPOOL", None)
                plan = build_backfill_plan(req)
                self.assertEqual(plan.writer_env.get("MARKET_DATA_SEGMENT_SPOOL"), "none")
            with patch.dict(os.environ, {"MARKET_DATA_SEGMENT_SPOOL": "/data/spool"}, clear=False):
                plan = build_backfill_plan(req)
                self.assertNotIn("MARKET_DATA_SEGMENT_SPOOL", plan.writer_env)

    def test_sampling_prefetch_start_accounts_for_default_warmup_and_explicit_init_ts(self) -> None:
        from monte.signal_sampling.historical_research import _sampling_prefetch_start

        start_ns = 1_796_940_000_000_000_000
        self.assertEqual(
            _sampling_prefetch_start({"start_ts": start_ns}),
            start_ns - 10_000_000_000,
        )
        self.assertEqual(
            _sampling_prefetch_start({"start_ts": "2026-12-10T22:00:00Z"}),
            start_ns - 10_000_000_000,
        )
        self.assertEqual(
            _sampling_prefetch_start({"start_ts": start_ns, "init_ts": start_ns - 60_000_000_000}),
            start_ns - 60_000_000_000,
        )
        self.assertEqual(
            _sampling_prefetch_start({"start_ts": 5_000_000_000}),
            0,
        )

        from monte.signal_sampling.historical_research import _simulation_prefetch_start

        self.assertEqual(
            _simulation_prefetch_start({"start_ns": start_ns}),
            start_ns - 10_000_000_000,
        )
        self.assertEqual(
            _simulation_prefetch_start({"start_ns": start_ns, "init_ns": start_ns - 60_000_000_000}),
            start_ns - 60_000_000_000,
        )
        self.assertEqual(
            _simulation_prefetch_start({"start_ns": 5_000_000_000}),
            0,
        )


if __name__ == "__main__":
    unittest.main()
