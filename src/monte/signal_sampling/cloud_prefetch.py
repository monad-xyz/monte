from __future__ import annotations

from collections.abc import Sequence
import os
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory
from typing import Any, Callable
from urllib.parse import urlparse

from monte.signal_sampling.historical_dispatch import (
    DEFAULT_CHANNEL,
    parse_timestamp_ns,
    split_by_utc_day,
    split_instrument,
    utc_date,
)
from monte._subprocess import run_labelled
from monte.market_data.segment_paths import parse_avro_window
from monte.market_data.sync import (
    FetchPlan,
    ObjectStore,
    build_fetch_partition_plan,
    execute_fetch_plan,
)

JsonObject = dict[str, Any]
Runner = Callable[[list[str]], subprocess.CompletedProcess[str]]


def instruments_from_spec(spec: JsonObject) -> list[str]:
    feeds = spec.get("feeds")
    instruments: list[str] = []
    if not isinstance(feeds, list):
        raise ValueError("spec must include feeds")
    for feed in feeds:
        if not isinstance(feed, dict) or not isinstance(feed.get("instrument"), str):
            raise ValueError("each feed must include an instrument")
        instruments.append(feed["instrument"])
    return instruments


def partitions_for_range(
    instruments: Sequence[str],
    *,
    start: str | int,
    end: str | int,
    channel: str = DEFAULT_CHANNEL,
) -> list[str]:
    start_ns = parse_timestamp_ns(start)
    end_ns = parse_timestamp_ns(end)
    partitions: list[str] = []
    seen: set[str] = set()
    for instrument in instruments:
        exchange, market_instrument = split_instrument(instrument)
        for shard_start, _ in split_by_utc_day(start_ns, end_ns):
            partition = (
                f"{exchange}/{market_instrument}/{channel}/{utc_date(shard_start)}"
            )
            if partition not in seen:
                seen.add(partition)
                partitions.append(partition)
    return partitions


def prefetch_market_data(
    *,
    instruments: Sequence[str],
    start: str | int,
    end: str | int,
    market_data_root: str | Path,
    catalog_root: str | Path,
    store: ObjectStore,
    channel: str = DEFAULT_CHANNEL,
    execute: bool = True,
    refresh_manifest: bool = False,
    rclone_bin: str = "rclone",
    runner: Runner | None = None,
    segment_window_start: str | int | None = None,
    segment_window_end: str | int | None = None,
    ignore_missing_manifest: bool = False,
) -> list[FetchPlan]:
    window_start_ns = (
        parse_timestamp_ns(segment_window_start)
        if segment_window_start is not None
        else None
    )
    window_end_ns = (
        parse_timestamp_ns(segment_window_end)
        if segment_window_end is not None
        else None
    )
    plans: list[FetchPlan] = []
    for partition in partitions_for_range(
        instruments,
        start=start,
        end=end,
        channel=channel,
    ):
        plan = build_fetch_partition_plan(
            market_data_root=market_data_root,
            catalog_root=catalog_root,
            store=store,
            partition=partition,
            refresh_manifest=refresh_manifest,
        )
        plans.append(plan)
        if not execute:
            continue

        if plan.needs_remote_manifest or refresh_manifest:
            manifest_plan = FetchPlan(
                actions=tuple(
                    action
                    for action in plan.actions
                    if action.kind == "download_manifest"
                ),
                needs_remote_manifest=plan.needs_remote_manifest,
            )
            if manifest_plan.actions:
                try:
                    execute_fetch_plan(
                        manifest_plan,
                        rclone_bin=rclone_bin,
                        runner=runner,
                    )
                except (subprocess.CalledProcessError, RuntimeError) as exc:
                    if ignore_missing_manifest and _is_missing_remote_manifest_error(exc):
                        if plan.needs_remote_manifest:
                            continue
                    else:
                        raise
            followup = build_fetch_partition_plan(
                market_data_root=market_data_root,
                catalog_root=catalog_root,
                store=store,
                partition=partition,
            )
            plans.append(followup)
            execute_fetch_plan(
                _filter_plan_to_window(
                    followup,
                    start_ns=window_start_ns,
                    end_ns=window_end_ns,
                ),
                rclone_bin=rclone_bin,
                runner=runner,
            )
        else:
            execute_fetch_plan(
                _filter_plan_to_window(
                    plan,
                    start_ns=window_start_ns,
                    end_ns=window_end_ns,
                ),
                rclone_bin=rclone_bin,
                runner=runner,
            )
    return plans


def object_store_from_env(
    *,
    env: dict[str, str],
    colo: str,
    remote: str | None = None,
    rclone_config_path: str | Path | None = None,
    temp_root: str | Path | None = None,
) -> tuple[ObjectStore, dict[str, str], TemporaryDirectory[str] | None]:
    """``colo``'s object store, from ``remote`` or the environment's
    rclone remote or S3 credentials."""
    fetch_env = dict(env)
    if rclone_config_path is not None:
        fetch_env["RCLONE_CONFIG"] = str(rclone_config_path)

    resolved_remote = (
        remote
        or env.get("MARKET_DATA_RCLONE_REMOTE")
        or env.get("MONTE_RCLONE_REMOTE")
    )
    if resolved_remote:
        return (
            ObjectStore.for_colo(resolved_remote, colo),
            fetch_env,
            None,
        )

    bucket = env.get("MARKET_DATA_S3_BUCKET")
    endpoint = env.get("MARKET_DATA_S3_ENDPOINT")
    region = env.get("MARKET_DATA_S3_REGION") or "auto"
    access_key = env.get("MARKET_DATA_S3_ACCESS_KEY_ID")
    secret_key = env.get("MARKET_DATA_S3_SECRET_ACCESS_KEY")
    if not all([bucket, endpoint, access_key, secret_key]):
        raise ValueError(
            "cloud prefetch requires remote, MARKET_DATA_RCLONE_REMOTE, "
            "or MARKET_DATA_S3_ENDPOINT/MARKET_DATA_S3_BUCKET credentials"
        )

    temp_dir: TemporaryDirectory[str] | None = None
    config_root = Path(temp_root) if temp_root is not None else None
    if config_root is None:
        temp_dir = TemporaryDirectory(prefix="monte-rclone-")
        config_root = Path(temp_dir.name)
    config_path = config_root / "rclone.conf"
    config_path.write_text(
        "\n".join(
            [
                "[market-data-s3]",
                "type = s3",
                "provider = Other",
                f"access_key_id = {access_key}",
                f"secret_access_key = {secret_key}",
                f"endpoint = {endpoint}",
                f"region = {region}",
                "",
            ]
        ),
        encoding="utf-8",
    )
    os.chmod(config_path, 0o600)
    fetch_env["RCLONE_CONFIG"] = str(config_path)
    remote_name = (
        "market-data-s3:"
        if _endpoint_includes_bucket(endpoint, bucket)
        else f"market-data-s3:{bucket}"
    )
    return ObjectStore.for_colo(remote_name, colo), fetch_env, temp_dir


def runner_with_env(env: dict[str, str], *, error_label: str = "cloud fetch") -> Runner:
    def run(argv: list[str]) -> subprocess.CompletedProcess[str]:
        return run_labelled(argv, label=error_label, env=env)

    return run


def _filter_plan_to_window(
    plan: FetchPlan,
    *,
    start_ns: int | None,
    end_ns: int | None,
) -> FetchPlan:
    if start_ns is None or end_ns is None:
        return plan
    return FetchPlan(
        actions=tuple(
            action
            for action in plan.actions
            if action.kind != "download_segment"
            or _segment_action_overlaps_window(
                action.source_path or action.local_path,
                start_ns=start_ns,
                end_ns=end_ns,
            )
        ),
        needs_remote_manifest=plan.needs_remote_manifest,
    )


def _segment_action_overlaps_window(
    path: str,
    *,
    start_ns: int,
    end_ns: int,
) -> bool:
    window = parse_avro_window(path)
    if window is None:
        return True
    segment_start, segment_end = window
    if segment_end is None:
        return segment_start < end_ns
    return segment_start < end_ns and segment_end > start_ns


def _is_missing_remote_manifest_error(exc: Exception) -> bool:
    if isinstance(exc, subprocess.CalledProcessError):
        if exc.returncode in (3, 4):
            return True
        parts = [
            part
            for part in (getattr(exc, "stderr", None), getattr(exc, "stdout", None))
            if isinstance(part, str) and part
        ]
        text = " ".join(parts).lower()
    else:
        message = str(exc)
        rc_match = re.search(r"(?m)^returncode:\s*(\d+)\s*$", message)
        if rc_match is not None and int(rc_match.group(1)) in (3, 4):
            return True
        # For run_labelled RuntimeError, exclude the `command:` line so paths or
        # ports containing "404" never mask auth/network failures.
        if "\nstdout:\n" in message:
            text = message.split("\nstdout:\n", 1)[1].lower()
        elif "\nstderr:\n" in message:
            text = message.split("\nstderr:\n", 1)[1].lower()
        else:
            text = message.lower()

    if "didn't find section" in text or "failed to create file system" in text:
        return False
    return any(
        needle in text
        for needle in (
            "object not found",
            "directory not found",
            "doesn't exist",
            "nosuchkey",
            "status code: 404",
            "404 not found",
            "http 404",
        )
    )


def _endpoint_includes_bucket(endpoint: str, bucket: str) -> bool:
    host = urlparse(endpoint).netloc or endpoint
    return host == bucket or host.startswith(f"{bucket}.")
