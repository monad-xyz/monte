from __future__ import annotations

import hashlib
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from monte.market_data.catalog import PartitionKey
from monte.market_data.fetch_batch import (
    SegmentBatch,
    download_segment_batch,
    segment_batches,
)
from monte.market_data.metadata_db import _relative_path_from_row
from monte.market_data.segment_paths import (
    resolve_contained_path,
    segment_market_dir_relative,
    validate_local_segment_file,
    validate_path_component,
    validate_relative_segment_path,
)
from monte.market_data.sync import (
    ObjectStore,
    SyncAction,
    build_fetch_partition_plan,
    build_upload_plan,
)


class SegmentPathContainmentTests(unittest.TestCase):
    def test_validate_relative_segment_path_rejects_unsafe_inputs(self) -> None:
        for bad in (
            "",
            "/etc/passwd",
            "coinbase/events/",
            "coinbase//events/1.avro",
            "./coinbase/1.avro",
            "coinbase/./1.avro",
            "coinbase/../1.avro",
            "coinbase\\events\\1.avro",
            "coinbase/events/1.avro\x00",
            "coinbase/events/MON-USD/2026/06/20/1.avro\n../evil",
            "coinbase/events/MON-USD/2026/06/20/1.avro\r../evil",
            "coinbase/events/1.avro\x7f",
        ):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    validate_relative_segment_path(bad)

        self.assertEqual(
            validate_relative_segment_path("coinbase/events/MON-USD/2026/06/20/100_200.avro"),
            "coinbase/events/MON-USD/2026/06/20/100_200.avro",
        )

    def test_validate_path_component_and_partition_key_catalog_dir(self) -> None:
        for bad in ("", ".", "..", "a/b", "a\\b", "a\nb", "a\x00b"):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    validate_path_component(bad)

        with TemporaryDirectory() as tmp:
            catalog_root = Path(tmp) / "catalog"
            catalog_root.mkdir()
            good = PartitionKey("COINBASE", "MONUSD", "default", "2026-06-20")
            self.assertEqual(
                good.catalog_dir(catalog_root),
                (catalog_root / "COINBASE" / "MONUSD" / "default" / "2026-06-20").resolve(),
            )
            for bad_key in (
                PartitionKey("..", "MONUSD", "default", "2026-06-20"),
                PartitionKey("COINBASE", "/tmp/pwn", "default", "2026-06-20"),
                PartitionKey("COINBASE", "MONUSD", "default", "../../etc"),
            ):
                with self.subTest(bad_key=bad_key):
                    with self.assertRaises(ValueError):
                        bad_key.catalog_dir(catalog_root)

    def test_resolve_contained_path_rejects_symlinked_parent_dir(self) -> None:
        with TemporaryDirectory() as tmp:
            base = Path(tmp)
            root = base / "market_data"
            outside = base / "outside"
            root.mkdir()
            outside.mkdir()
            (root / "escape").symlink_to(outside)

            with self.assertRaises(ValueError):
                resolve_contained_path(root, "escape/secret.avro")

    def test_validate_local_segment_file_edge_cases(self) -> None:
        with TemporaryDirectory() as tmp:
            base = Path(tmp)
            root = base / "market_data"
            root.mkdir()
            subdir = root / "coinbase" / "events" / "MON-USD" / "2026" / "06" / "20"
            subdir.mkdir(parents=True)

            # Empty local_path must fail with ValueError (never resolve to CWD).
            with self.assertRaises(ValueError):
                validate_local_segment_file(
                    local_path="",
                    market_data_root=root,
                    data_prefix="fal/market-data/v1",
                    object_key="fal/market-data/v1/x.avro",
                )

            # Missing file outside root must fail with ValueError, not FileNotFoundError.
            with self.assertRaises(ValueError):
                validate_local_segment_file(
                    local_path=base / "nonexistent.env",
                    market_data_root=root,
                    data_prefix="fal/market-data/v1",
                    object_key="fal/market-data/v1/nonexistent.env",
                )

            # Directory (non-regular file) inside root must fail with ValueError.
            with self.assertRaises(ValueError):
                validate_local_segment_file(
                    local_path=subdir,
                    market_data_root=root,
                    data_prefix="fal/market-data/v1",
                    object_key="fal/market-data/v1/coinbase/events/MON-USD/2026/06/20",
                )

    def test_segment_market_dir_relative_rejects_shallow_paths(self) -> None:
        with self.assertRaisesRegex(ValueError, "too shallow"):
            segment_market_dir_relative("2026/06/20/100_200.avro")
        self.assertEqual(
            segment_market_dir_relative("coinbase/events/MON-USD/2026/06/20/100_200.avro"),
            "coinbase/events/MON-USD",
        )

    def test_build_upload_plan_rejects_escaped_and_symlink_segments(self) -> None:
        with TemporaryDirectory() as tmp:
            base = Path(tmp)
            market_data_root = base / "market_data"
            catalog_root = base / "catalog"
            market_data_root.mkdir()
            secrets = base / "secrets.env"
            secrets.write_bytes(b"SECRET=1")
            manifest = (
                catalog_root / "COINBASE" / "MONUSD" / "default" / "2026-06-20" / "manifest.json"
            )
            manifest.parent.mkdir(parents=True, exist_ok=True)
            store = ObjectStore.for_colo("hetzner:team-bucket", "fal")

            # Traversal path in manifest.
            manifest.write_text(
                json.dumps({"segments": [{"path": "../secrets.env", "closed": True}]}),
                encoding="utf-8",
            )
            with self.assertRaises(ValueError):
                build_upload_plan(
                    market_data_root=market_data_root,
                    catalog_root=catalog_root,
                    store=store,
                )

            # Symlink inside market_data_root pointing to secrets.env.
            rel = "coinbase/events/MON-USD/2026/06/20/100_200.avro"
            link = market_data_root / rel
            link.parent.mkdir(parents=True, exist_ok=True)
            link.symlink_to(secrets)
            manifest.write_text(
                json.dumps({"segments": [{"path": rel, "closed": True}]}),
                encoding="utf-8",
            )
            with self.assertRaises(ValueError):
                build_upload_plan(
                    market_data_root=market_data_root,
                    catalog_root=catalog_root,
                    store=store,
                )

    def test_fetch_partition_traversal_newline_and_batch_guards(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            market_data_root = root / "market_data"
            catalog_root = root / "catalog"
            store = ObjectStore.for_colo("hetzner:team-bucket", "fal")

            # Partition traversal.
            with self.assertRaises(ValueError):
                build_fetch_partition_plan(
                    market_data_root=market_data_root,
                    catalog_root=catalog_root,
                    store=store,
                    partition="COINBASE/../MONUSD/2026-06-20",
                )

            # Newline injection in manifest segment path.
            manifest = (
                catalog_root / "COINBASE" / "MONUSD" / "default" / "2026-06-20" / "manifest.json"
            )
            manifest.parent.mkdir(parents=True, exist_ok=True)
            manifest.write_text(
                json.dumps(
                    {
                        "segments": [
                            {
                                "path": "coinbase/events/MON-USD/2026/06/20/1.avro\n../evil",
                                "closed": True,
                                "sha256": hashlib.sha256(b"x").hexdigest(),
                            }
                        ]
                    }
                ),
                encoding="utf-8",
            )
            with self.assertRaises(ValueError):
                build_fetch_partition_plan(
                    market_data_root=market_data_root,
                    catalog_root=catalog_root,
                    store=store,
                    partition="COINBASE/MONUSD/default/2026-06-20",
                )

            # segment_batches skips empty local_root (e.g., local_path == f"/{relative}").
            batches = segment_batches(
                [
                    SyncAction(
                        kind="download_segment",
                        local_path="/a/b.avro",
                        remote_path="hetzner:bucket/a/b.avro",
                        source_path="a/b.avro",
                    ),
                    SyncAction(
                        kind="download_segment",
                        local_path="/a/c.avro",
                        remote_path="hetzner:bucket/a/c.avro",
                        source_path="a/c.avro",
                    ),
                ]
            )
            self.assertEqual(batches, [])

            # download_segment_batch validates before creating batch.local_root.
            nonexistent_root = root / "must_not_be_created"
            bad_batch = SegmentBatch(
                remote_root="hetzner:bucket/fal/market-data/v1",
                local_root=nonexistent_root,
                actions=(
                    SyncAction(
                        kind="download_segment",
                        local_path=str(nonexistent_root / "../evil.avro"),
                        remote_path="hetzner:bucket/fal/market-data/v1/../evil.avro",
                        source_path="../evil.avro",
                    ),
                ),
            )
            with self.assertRaises(ValueError):
                download_segment_batch(
                    bad_batch,
                    rclone_bin="rclone",
                    runner=lambda _argv: self.fail("runner should not be called"),
                )
            self.assertFalse(nonexistent_root.exists())

    def test_relative_path_from_row_rejects_empty_local_path(self) -> None:
        with TemporaryDirectory() as tmp:
            market_data_root = Path(tmp)
            with self.assertRaises(ValueError):
                _relative_path_from_row(
                    {"object_key": "other/key.avro", "local_path": ""},
                    market_data_root=market_data_root,
                    colo="fal",
                )

    def test_parse_avro_window(self) -> None:
        from monte.market_data.segment_paths import parse_avro_window

        self.assertEqual(parse_avro_window("100.avro"), (100, None))
        self.assertEqual(parse_avro_window(Path("dir/100_200.avro")), (100, 200))
        self.assertIsNone(parse_avro_window("100_200.json"))
        self.assertIsNone(parse_avro_window("-100.avro"))
        self.assertIsNone(parse_avro_window("100_200_300.avro"))
        self.assertIsNone(parse_avro_window("abc.avro"))
        self.assertIsNone(parse_avro_window("١٢٣.avro"))


if __name__ == "__main__":
    unittest.main()
