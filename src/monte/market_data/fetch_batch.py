"""Fetch many segments with one rclone process.

A fetch plan lists one download per segment, and a day of one instrument is
96 to 192 of them. Starting an rclone process for each costs far more than
the transfer: a day across every instrument took over an hour. Segments that
share a remote and local root go in one `rclone copy --files-from-raw`, which
transfers them in parallel.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import subprocess
import tempfile
from typing import TYPE_CHECKING, Callable, Sequence

from monte._hashing import file_sha256
from monte.market_data.segment_paths import (
    resolve_contained_path,
    validate_relative_segment_path,
)

if TYPE_CHECKING:
    from monte.market_data.sync import SyncAction

Runner = Callable[[list[str]], subprocess.CompletedProcess[str]]
TRANSFERS = 16


@dataclass(frozen=True)
class SegmentBatch:
    remote_root: str
    local_root: Path
    actions: tuple[SyncAction, ...]


def segment_batches(actions: Sequence[SyncAction]) -> list[SegmentBatch]:
    """Group segment downloads by the roots their `source_path` sits under.

    A download whose paths do not both end in its `source_path` stays out of
    every batch, as does a lone one: those keep their own `copyto`.
    """
    groups: dict[tuple[str, str], list[SyncAction]] = {}
    for action in actions:
        relative = action.source_path
        if action.kind != "download_segment" or not relative:
            continue
        relative = validate_relative_segment_path(relative)
        local = Path(action.local_path).as_posix()
        if not action.remote_path.endswith(f"/{relative}") or not local.endswith(
            f"/{relative}"
        ):
            continue
        remote_root = action.remote_path[: -len(relative) - 1]
        local_root = local[: -len(relative) - 1]
        if not remote_root or not local_root:
            continue
        resolve_contained_path(local_root, relative)
        groups.setdefault((remote_root, local_root), []).append(action)
    return [
        SegmentBatch(remote_root, Path(local_root), tuple(group))
        for (remote_root, local_root), group in groups.items()
        if len(group) > 1
    ]


def download_segment_batch(
    batch: SegmentBatch,
    *,
    rclone_bin: str,
    runner: Runner,
) -> subprocess.CompletedProcess[str]:
    """Copy every segment in `batch`, then check each one's sha256."""
    validated_paths = [
        validate_relative_segment_path(action.source_path or "")
        for action in batch.actions
    ]
    for relative in validated_paths:
        resolve_contained_path(batch.local_root, relative)
    batch.local_root.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="monte-fetch-") as tmp:
        list_path = Path(tmp) / "segments.txt"
        list_path.write_text(
            "".join(f"{relative}\n" for relative in validated_paths),
            encoding="utf-8",
        )
        result = runner(
            [
                rclone_bin,
                "copy",
                "--files-from-raw",
                str(list_path),
                "--no-traverse",
                "--transfers",
                str(TRANSFERS),
                batch.remote_root,
                str(batch.local_root),
            ]
        )
    for action in batch.actions:
        local_path = Path(action.local_path)
        if not local_path.exists():
            raise ValueError(f"fetched segment missing: {local_path}")
        if action.sha256:
            actual = file_sha256(local_path)
            if actual != action.sha256:
                raise ValueError(
                    f"downloaded checksum mismatch for {local_path}: "
                    f"expected {action.sha256}, got {actual}"
                )
    return result
