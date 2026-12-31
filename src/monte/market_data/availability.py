from __future__ import annotations

from dataclasses import dataclass
import hashlib
import json
import posixpath
from pathlib import Path
import shlex
import shutil
import tarfile
from typing import Any, Sequence

from monte.signal_sampling.cloud_prefetch import partitions_for_range
from monte.market_data.sync import ObjectStore
from monte._subprocess import (
    DEFAULT_SERVICE_USER,
    as_service_user,
    run_labelled,
    scp_from_argv,
    ssh_argv,
)
from monte._config import read_json as _read_json

JsonObject = dict[str, Any]


@dataclass(frozen=True)
class InstrumentAvailability:
    instrument: str
    intervals: tuple[tuple[int, int], ...]

    @property
    def first_available_ns(self) -> int | None:
        return self.intervals[0][0] if self.intervals else None

    @property
    def last_available_ns(self) -> int | None:
        return self.intervals[-1][1] if self.intervals else None

    def to_dict(self) -> JsonObject:
        return {
            "instrument": self.instrument,
            "first_available_ns": self.first_available_ns,
            "last_available_ns": self.last_available_ns,
            "intervals": [
                {"start_ns": start_ns, "end_ns": end_ns}
                for start_ns, end_ns in self.intervals
            ],
        }


@dataclass(frozen=True)
class AvailabilityWindow:
    requested_start_ns: int
    requested_end_ns: int
    start_ns: int
    end_ns: int
    common_intervals: tuple[tuple[int, int], ...]
    instruments: tuple[InstrumentAvailability, ...]

    @property
    def adjusted(self) -> bool:
        return (
            self.start_ns != self.requested_start_ns
            or self.end_ns != self.requested_end_ns
        )

    def to_dict(self) -> JsonObject:
        return {
            "requested_start_ns": self.requested_start_ns,
            "requested_end_ns": self.requested_end_ns,
            "start_ns": self.start_ns,
            "end_ns": self.end_ns,
            "adjusted": self.adjusted,
            "common_intervals": [
                {"start_ns": start_ns, "end_ns": end_ns}
                for start_ns, end_ns in self.common_intervals
            ],
            "instruments": [instrument.to_dict() for instrument in self.instruments],
        }


class MarketDataAvailabilityError(RuntimeError):
    pass


def select_available_window(
    *,
    catalog_root: str | Path,
    instruments: list[str] | tuple[str, ...],
    start_ns: int,
    end_ns: int,
    channel: str = "default",
    min_duration_ns: int = 0,
) -> AvailabilityWindow:
    """Select the shared data-availability envelope for required instruments."""
    if start_ns >= end_ns:
        raise ValueError("start_ns must be before end_ns")
    if min_duration_ns < 0:
        raise ValueError("min_duration_ns must be non-negative")
    if not instruments:
        raise ValueError("instruments must not be empty")

    catalog_root = Path(catalog_root)
    instrument_availability = tuple(
        InstrumentAvailability(
            instrument=instrument,
            intervals=_instrument_intervals(
                catalog_root=catalog_root,
                instrument=instrument,
                start_ns=start_ns,
                end_ns=end_ns,
                channel=channel,
            ),
        )
        for instrument in instruments
    )

    missing = [
        availability.instrument
        for availability in instrument_availability
        if not availability.intervals
    ]
    if missing:
        raise MarketDataAvailabilityError(
            "no catalog coverage for required instrument(s): " + ", ".join(missing)
        )

    selected_start_ns = max(
        availability.first_available_ns
        for availability in instrument_availability
        if availability.first_available_ns is not None
    )
    selected_end_ns = min(
        availability.last_available_ns
        for availability in instrument_availability
        if availability.last_available_ns is not None
    )
    if selected_start_ns >= selected_end_ns:
        raise MarketDataAvailabilityError(
            "no shared catalog availability envelope across required instruments"
        )
    if selected_end_ns - selected_start_ns < min_duration_ns:
        raise MarketDataAvailabilityError(
            "shared catalog availability envelope is shorter than required: "
            f"{selected_end_ns - selected_start_ns}ns < {min_duration_ns}ns"
        )

    common_intervals = _common_intervals(instrument_availability, start_ns, end_ns)

    return AvailabilityWindow(
        requested_start_ns=start_ns,
        requested_end_ns=end_ns,
        start_ns=selected_start_ns,
        end_ns=selected_end_ns,
        common_intervals=common_intervals,
        instruments=instrument_availability,
    )


def _common_intervals(
    instrument_availability: tuple[InstrumentAvailability, ...],
    start_ns: int,
    end_ns: int,
) -> tuple[tuple[int, int], ...]:
    common_intervals = ((start_ns, end_ns),)
    for availability in instrument_availability:
        common_intervals = _intersect_intervals(
            common_intervals,
            availability.intervals,
        )
        if not common_intervals:
            return ()
    return common_intervals


def manifest_relative_paths(
    instruments: list[str] | tuple[str, ...],
    *,
    start: str | int,
    end: str | int,
    channel: str = "default",
) -> list[str]:
    return [
        f"{partition}/manifest.json"
        for partition in partitions_for_range(
            instruments,
            start=start,
            end=end,
            channel=channel,
        )
    ]


def copy_remote_manifests_to_local_catalog(
    *,
    remote_config: Any,
    instruments: Sequence[str],
    start: str,
    end: str,
    output_dir: str | Path,
    refresh_manifests: bool,
    channel: str = "default",
) -> Path:
    rel_paths = manifest_relative_paths(instruments, start=start, end=end, channel=channel)
    output_dir = Path(output_dir)
    local_catalog_root = output_dir / "availability_catalog"
    local_catalog_root.mkdir(parents=True, exist_ok=True)
    for rel_path in rel_paths:
        (local_catalog_root / rel_path).unlink(missing_ok=True)

    if refresh_manifests:
        _refresh_remote_catalog_manifests(remote_config, rel_paths)

    archive_name = _remote_availability_archive_name(rel_paths)
    remote_dir = posixpath.join(str(remote_config.remote_output_root), archive_name)
    remote_archive_path = posixpath.join(remote_dir, "manifests.tar.gz")
    local_archive_path = output_dir / f"{archive_name}.tar.gz"
    _create_remote_manifest_archive(
        remote_config,
        rel_paths,
        remote_dir,
        remote_archive_path,
    )
    run_labelled(
        _remote_scp_from_argv(remote_config, remote_archive_path, local_archive_path),
        label="copy availability manifests",
    )
    _extract_manifest_archive(local_archive_path, local_catalog_root, rel_paths)
    return local_catalog_root


def _remote_availability_archive_name(rel_paths: Sequence[str]) -> str:
    digest = hashlib.sha256("\n".join(rel_paths).encode("utf-8")).hexdigest()[:16]
    return f"market-data-availability-{digest}"


def _refresh_remote_catalog_manifests(
    remote_config: Any,
    rel_paths: Sequence[str],
) -> None:
    store = ObjectStore.for_colo(remote_config.remote, remote_config.colo)
    commands = []
    for rel_path in rel_paths:
        partition = rel_path.removesuffix("/manifest.json")
        remote_path = store.catalog_path(partition)
        local_path = posixpath.join(str(remote_config.catalog_root), rel_path)
        commands.append(
            "mkdir -p "
            f"{shlex.quote(posixpath.dirname(local_path))} && "
            f"RCLONE_CONFIG={shlex.quote(str(remote_config.remote_rclone_config_path))} "
            f"{shlex.quote(getattr(remote_config, 'rclone_bin', 'rclone'))} copyto "
            f"{shlex.quote(remote_path)} {shlex.quote(local_path)} "
            ">/dev/null 2>&1 || true"
        )
    if commands:
        run_labelled(
            _remote_ssh_argv(remote_config, " && ".join(commands)),
            label="refresh availability manifests",
        )


def _create_remote_manifest_archive(
    remote_config: Any,
    rel_paths: Sequence[str],
    remote_dir: str,
    remote_archive_path: str,
) -> None:
    rel_paths_json = json.dumps(list(rel_paths), separators=(",", ":"))
    python = (
        "import json,pathlib,sys,tarfile;"
        "root=pathlib.Path(sys.argv[1]);"
        "archive=sys.argv[2];"
        "rels=json.loads(sys.argv[3]);"
        "pathlib.Path(archive).parent.mkdir(parents=True,exist_ok=True);"
        "tf=tarfile.open(archive,'w:gz');"
        "\nfor rel in rels:\n"
        "    path=root/rel\n"
        "    if path.is_file():\n"
        "        tf.add(path, arcname=rel)\n"
        "tf.close()\n"
    )
    command = (
        f"mkdir -p {shlex.quote(remote_dir)} && "
        f"{shlex.quote(remote_config.python_bin)} -c "
        f"{shlex.quote(python)} "
        f"{shlex.quote(str(remote_config.catalog_root))} "
        f"{shlex.quote(remote_archive_path)} "
        f"{shlex.quote(rel_paths_json)}"
    )
    run_labelled(
        _remote_ssh_argv(remote_config, command),
        label="archive availability manifests",
    )


def _remote_ssh_argv(remote_config: Any, command: str) -> list[str]:
    service_user = getattr(remote_config, "service_user", None)
    if service_user is None:
        service_user = DEFAULT_SERVICE_USER
    return ssh_argv(
        remote_config.ssh_target,
        as_service_user(command, user=service_user),
        ssh_args=remote_config.ssh_args,
        ssh_port=remote_config.ssh_port,
    )


def _remote_scp_from_argv(
    remote_config: Any,
    remote_path: str,
    local_path: str | Path,
) -> list[str]:
    return scp_from_argv(
        remote_config.ssh_target,
        remote_path,
        local_path,
        ssh_args=remote_config.ssh_args,
        ssh_port=remote_config.ssh_port,
    )


def _extract_manifest_archive(
    archive_path: Path,
    destination: Path,
    rel_paths: Sequence[str],
) -> None:
    destination = destination.resolve()
    with tarfile.open(archive_path, "r:gz") as archive:
        for rel in rel_paths:
            target = (destination / rel).resolve()
            if target == destination or destination not in target.parents:
                raise ValueError(f"manifest path escapes destination: {rel}")
            try:
                member = archive.getmember(rel)
            except KeyError:
                continue
            if not member.isreg() or member.name != rel:
                raise ValueError(
                    f"archive member is not a regular file matching {rel}: {member.name}"
                )
            source = archive.extractfile(member)
            if source is None:
                raise ValueError(f"archive member has no readable file data: {rel}")
            target.parent.mkdir(parents=True, exist_ok=True)
            with source, target.open("wb") as output:
                shutil.copyfileobj(source, output)


def _instrument_intervals(
    *,
    catalog_root: Path,
    instrument: str,
    start_ns: int,
    end_ns: int,
    channel: str,
) -> tuple[tuple[int, int], ...]:
    intervals = []
    for rel_path in manifest_relative_paths(
        (instrument,),
        start=start_ns,
        end=end_ns,
        channel=channel,
    ):
        manifest_path = catalog_root / rel_path
        if not manifest_path.exists():
            continue
        manifest = _read_json(manifest_path)
        for segment in manifest.get("segments", []):
            if not isinstance(segment, dict):
                continue
            segment_start = segment.get("start_ns")
            if not isinstance(segment_start, int):
                continue
            raw_end = segment.get("end_ns")
            segment_end = end_ns if raw_end is None else raw_end
            if not isinstance(segment_end, int):
                continue
            interval_start = max(start_ns, segment_start)
            interval_end = min(end_ns, segment_end)
            if interval_start < interval_end:
                intervals.append((interval_start, interval_end))
    return _merge_intervals(intervals)


def _merge_intervals(
    intervals: list[tuple[int, int]],
) -> tuple[tuple[int, int], ...]:
    merged: list[tuple[int, int]] = []
    for start_ns, end_ns in sorted(intervals):
        if start_ns >= end_ns:
            continue
        if not merged or start_ns > merged[-1][1]:
            merged.append((start_ns, end_ns))
        else:
            previous_start, previous_end = merged[-1]
            merged[-1] = (previous_start, max(previous_end, end_ns))
    return tuple(merged)


def _intersect_intervals(
    left: tuple[tuple[int, int], ...],
    right: tuple[tuple[int, int], ...],
) -> tuple[tuple[int, int], ...]:
    intersections: list[tuple[int, int]] = []
    left_index = 0
    right_index = 0
    while left_index < len(left) and right_index < len(right):
        left_start, left_end = left[left_index]
        right_start, right_end = right[right_index]
        start_ns = max(left_start, right_start)
        end_ns = min(left_end, right_end)
        if start_ns < end_ns:
            intersections.append((start_ns, end_ns))
        if left_end <= right_end:
            left_index += 1
        else:
            right_index += 1
    return tuple(intersections)


__all__ = [
    "AvailabilityWindow",
    "InstrumentAvailability",
    "MarketDataAvailabilityError",
    "copy_remote_manifests_to_local_catalog",
    "manifest_relative_paths",
    "select_available_window",
]
