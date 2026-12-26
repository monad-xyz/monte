from __future__ import annotations

from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from monte.market_data.funding import prefetch_range
from monte.market_data.sync import ObjectStore


class FundingPrefetchTests(unittest.TestCase):
    def test_missing_remote_snapshot_does_not_leave_stale_cache(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            cache = root / ".funding-open"
            cache.mkdir()
            stale = cache / "BINANCE.BTCUSDTP.avro"
            stale.write_bytes(b"old snapshot")
            unrelated = cache / "BYBIT.BTCUSDTP.avro"
            unrelated.write_bytes(b"keep")

            with patch("monte.market_data.funding.time.time_ns", return_value=0):
                prefetch_range(
                    instruments=["BINANCE.BTCUSDTP"], start=0, end=1,
                    market_data_root=root, catalog_root=root / "catalog",
                    store=ObjectStore.for_colo("remote:", "univ"),
                    runner=lambda command: subprocess.CompletedProcess(command, 0),
                )

            self.assertFalse(stale.exists())
            self.assertEqual(unrelated.read_bytes(), b"keep")

    def test_refresh_updates_present_snapshot_and_clears_only_missing_selection(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            cache = root / ".funding-open"
            cache.mkdir()
            present = cache / "BINANCE.BTCUSDTP.avro"
            present.write_bytes(b"old")
            missing = cache / "BYBIT.BTCUSDTP.avro"
            missing.write_bytes(b"obsolete")

            def fetch(command: list[str]) -> subprocess.CompletedProcess[str]:
                self.assertEqual(command[1], "copy")
                self.assertEqual(
                    (Path(command[3]) / "files").read_text().splitlines(),
                    ["BINANCE.BTCUSDTP.avro", "BYBIT.BTCUSDTP.avro"],
                )
                (Path(command[3]) / "BINANCE.BTCUSDTP.avro").write_bytes(b"fresh")
                return subprocess.CompletedProcess(command, 0)

            with patch("monte.market_data.funding.time.time_ns", return_value=0):
                prefetch_range(
                    instruments=["BINANCE.BTCUSDTP", "BYBIT.BTCUSDTP"], start=0, end=1,
                    market_data_root=root, catalog_root=root / "catalog",
                    store=ObjectStore.for_colo("remote:", "univ"), runner=fetch,
                )

            self.assertEqual(present.read_bytes(), b"fresh")
            self.assertFalse(missing.exists())

    def test_repeated_instrument_keeps_its_downloaded_snapshot(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)

            def fetch(command: list[str]) -> subprocess.CompletedProcess[str]:
                (Path(command[3]) / "BINANCE.BTCUSDTP.avro").write_bytes(b"fresh")
                return subprocess.CompletedProcess(command, 0)

            with patch("monte.market_data.funding.time.time_ns", return_value=0):
                prefetch_range(
                    instruments=["BINANCE.BTCUSDTP", "BINANCE.BTCUSDTP"], start=0, end=1,
                    market_data_root=root, catalog_root=root / "catalog",
                    store=ObjectStore.for_colo("remote:", "univ"), runner=fetch,
                )

            snapshot = root / ".funding-open" / "BINANCE.BTCUSDTP.avro"
            self.assertEqual(snapshot.read_bytes(), b"fresh")

    def test_failed_or_planned_prefetch_does_not_change_existing_cache(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            cache = root / ".funding-open"
            cache.mkdir()
            snapshot = cache / "BINANCE.BTCUSDTP.avro"
            snapshot.write_bytes(b"keep")
            options = dict(
                instruments=["BINANCE.BTCUSDTP"], start=0, end=1,
                market_data_root=root, catalog_root=root / "catalog",
                store=ObjectStore.for_colo("remote:", "univ"),
            )
            with patch("monte.market_data.funding.time.time_ns", return_value=0):
                prefetch_range(**options, execute=False)
                self.assertEqual(snapshot.read_bytes(), b"keep")
                with self.assertRaises(subprocess.CalledProcessError):
                    prefetch_range(
                        **options,
                        runner=lambda command: (_ for _ in ()).throw(
                            subprocess.CalledProcessError(1, command)
                        ),
                    )
                self.assertEqual(snapshot.read_bytes(), b"keep")
                prefetch_range(**{**options, "instruments": []})
                self.assertEqual(snapshot.read_bytes(), b"keep")


if __name__ == "__main__":
    unittest.main()
