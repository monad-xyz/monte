from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
from pathlib import Path

from monte.signal_sampling.historical_dispatch import parse_timestamp_ns
from monte.market_data.backfill import (
    BackfillPlan,
    BackfillRequest,
    BackfillResult,
    build_backfill_plan,
    execute_backfill_plan,
)

NS_PER_SECOND = 1_000_000_000
MINUTE_NS = 60 * NS_PER_SECOND
DEFAULT_REPLAY_LOOKBACK_SECONDS = 3 * 60 * 60
DEFAULT_START_PADDING_SECONDS = 10
DEFAULT_END_PADDING_SECONDS = 60
DEFAULT_SEGMENT_SECONDS = 15 * 60


@dataclass(frozen=True)
class FixtureRequest:
    exchange: str
    start_ns: int
    end_ns: int
    market_data_root: Path
    staging_root: Path
    repo_root: Path
    binary_dir: Path | None = None
    replay_start_block: int | None = None
    end_block: int | None = None
    seed_checkpoint_path: Path | None = None
    avro_codec: str | None = None
    segment_seconds: int = DEFAULT_SEGMENT_SECONDS
    replay_lookback_seconds: int = DEFAULT_REPLAY_LOOKBACK_SECONDS
    start_padding_seconds: int = DEFAULT_START_PADDING_SECONDS
    end_padding_seconds: int = DEFAULT_END_PADDING_SECONDS
    rpc_url: str | None = None
    rpc_timeout_secs: int = 30
    overwrite: bool = False
    skip_finalize: bool = False
    skip_promote: bool = False
    catalog_root: Path | None = None
    remote: str | None = None
    colo: str | None = None
    rclone_bin: str = "rclone"
    skip_catalog: bool = False
    skip_upload: bool = False

    def validate(self) -> None:
        if self.start_ns >= self.end_ns:
            raise ValueError("start must be before end")
        if self.replay_lookback_seconds < 0:
            raise ValueError("replay_lookback_seconds must be non-negative")
        if self.start_padding_seconds < 0:
            raise ValueError("start_padding_seconds must be non-negative")
        if self.end_padding_seconds < 0:
            raise ValueError("end_padding_seconds must be non-negative")
        if self.segment_seconds <= 0:
            raise ValueError("segment_seconds must be positive")

    @property
    def seed_snapshot_ns(self) -> int:
        if self.start_ns == 0:
            return 0
        return ((self.start_ns - 1) // MINUTE_NS) * MINUTE_NS

    @property
    def write_start_ns(self) -> int:
        padding_ns = self.start_padding_seconds * NS_PER_SECOND
        return max(0, self.seed_snapshot_ns - padding_ns)

    @property
    def write_end_ns(self) -> int:
        return self.end_ns + self.end_padding_seconds * NS_PER_SECOND

    def to_backfill_request(self) -> BackfillRequest:
        self.validate()
        return BackfillRequest(
            exchange=self.exchange,
            write_start_ns=self.write_start_ns,
            write_end_ns=self.write_end_ns,
            market_data_root=self.market_data_root,
            staging_root=self.staging_root,
            repo_root=self.repo_root,
            binary_dir=self.binary_dir,
            replay_start_block=self.replay_start_block,
            end_block=self.end_block,
            seed_checkpoint_path=self.seed_checkpoint_path,
            avro_codec=self.avro_codec,
            segment_seconds=self.segment_seconds,
            rpc_url=self.rpc_url,
            rpc_timeout_secs=self.rpc_timeout_secs,
            no_warmup=False,
            overwrite=self.overwrite,
            skip_finalize=self.skip_finalize,
            skip_promote=self.skip_promote,
            catalog_root=self.catalog_root,
            remote=self.remote,
            colo=self.colo,
            rclone_bin=self.rclone_bin,
            skip_catalog=self.skip_catalog,
            skip_upload=self.skip_upload,
        )


@dataclass(frozen=True)
class FixturePlan:
    request: FixtureRequest
    backfill_plan: BackfillPlan

    def to_dict(self) -> dict[str, object]:
        payload = self.backfill_plan.to_dict()
        payload.update(
            {
                "recipe": "fixture",
                "requested_start_ns": self.request.start_ns,
                "requested_end_ns": self.request.end_ns,
                "seed_snapshot_ns": self.request.seed_snapshot_ns,
                "replay_lookback_seconds": self.request.replay_lookback_seconds,
                "start_padding_seconds": self.request.start_padding_seconds,
                "end_padding_seconds": self.request.end_padding_seconds,
                "segment_seconds": self.request.segment_seconds,
            }
        )
        return payload


@dataclass(frozen=True)
class FixtureResult:
    plan: FixturePlan
    backfill_result: BackfillResult

    def to_dict(self) -> dict[str, object]:
        payload = self.backfill_result.to_dict()
        payload["fixture_plan"] = self.plan.to_dict()
        return payload


def build_fixture_plan(request: FixtureRequest) -> FixturePlan:
    backfill_plan = build_backfill_plan(request.to_backfill_request())
    return FixturePlan(request=request, backfill_plan=backfill_plan)


def execute_fixture_plan(plan: FixturePlan) -> FixtureResult:
    return FixtureResult(
        plan=plan,
        backfill_result=execute_backfill_plan(plan.backfill_plan),
    )


def request_from_args(args: argparse.Namespace) -> FixtureRequest:
    start_ns = parse_timestamp_ns(args.start)
    end_ns = parse_timestamp_ns(args.end)
    market_data_root = Path(args.market_data_root)
    staging_root = (
        Path(args.staging_root)
        if args.staging_root
        else market_data_root.parent / "fixture-staging"
    )
    return FixtureRequest(
        exchange=args.exchange,
        start_ns=start_ns,
        end_ns=end_ns,
        market_data_root=market_data_root,
        staging_root=staging_root,
        repo_root=Path(args.repo_root),
        binary_dir=Path(args.binary_dir) if args.binary_dir else None,
        replay_start_block=args.replay_start_block,
        end_block=args.end_block,
        seed_checkpoint_path=Path(args.seed_checkpoint) if args.seed_checkpoint else None,
        avro_codec=args.avro_codec,
        segment_seconds=args.segment_seconds,
        replay_lookback_seconds=args.replay_lookback_seconds,
        start_padding_seconds=args.start_padding_seconds,
        end_padding_seconds=args.end_padding_seconds,
        rpc_url=args.rpc_url,
        rpc_timeout_secs=args.rpc_timeout_secs,
        overwrite=args.overwrite,
        skip_finalize=args.skip_finalize,
        skip_promote=args.skip_promote,
        catalog_root=Path(args.catalog_root) if args.catalog_root else None,
        remote=args.remote,
        colo=args.colo,
        rclone_bin=args.rclone_bin,
        skip_catalog=args.skip_catalog,
        skip_upload=args.skip_upload,
    )


def main(argv: list[str] | None = None) -> int:
    parser = _arg_parser()
    args = parser.parse_args(argv)
    if args.command == "plan":
        plan = build_fixture_plan(request_from_args(args))
        print(json.dumps(plan.to_dict(), indent=2))
        return 0
    if args.command == "run":
        plan = build_fixture_plan(request_from_args(args))
        result = execute_fixture_plan(plan)
        print(json.dumps(result.to_dict(), indent=2))
        return 0
    parser.error("a command is required")
    return 2


def _arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="market-data-fixture",
        description="Create on-chain fixture market-data windows with replay warmup.",
    )
    subparsers = parser.add_subparsers(dest="command")
    for name in ("plan", "run"):
        subparser = subparsers.add_parser(name)
        _add_common_args(subparser)
    return parser


def _add_common_args(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--exchange", choices=("kuru",), required=True)
    parser.add_argument("--start", required=True, help="requested fixture start, RFC3339 or ns")
    parser.add_argument("--end", required=True, help="requested fixture end, RFC3339 or ns")
    parser.add_argument("--market-data-root", required=True)
    parser.add_argument("--staging-root")
    parser.add_argument("--repo-root", default=".")
    parser.add_argument("--binary-dir")
    parser.add_argument("--replay-start-block", type=int)
    parser.add_argument("--end-block", type=int)
    parser.add_argument("--seed-checkpoint")
    parser.add_argument("--overwrite", action="store_true")
    parser.add_argument("--skip-finalize", action="store_true")
    parser.add_argument("--skip-promote", action="store_true")
    parser.add_argument("--avro-codec")
    parser.add_argument("--segment-seconds", type=int, default=DEFAULT_SEGMENT_SECONDS)
    parser.add_argument(
        "--replay-lookback-seconds",
        type=int,
        default=DEFAULT_REPLAY_LOOKBACK_SECONDS,
        help=(
            "warmup horizon metadata; persisted fixtures start at the seed snapshot "
            "before --start minus --start-padding-seconds"
        ),
    )
    parser.add_argument(
        "--start-padding-seconds",
        type=int,
        default=DEFAULT_START_PADDING_SECONDS,
        help="extra persisted seconds before the seed snapshot",
    )
    parser.add_argument(
        "--end-padding-seconds",
        type=int,
        default=DEFAULT_END_PADDING_SECONDS,
        help="extra persisted seconds after --end",
    )
    parser.add_argument("--rpc-url")
    parser.add_argument("--rpc-timeout-secs", type=int, default=30)
    parser.add_argument("--catalog-root")
    parser.add_argument("--remote")
    parser.add_argument(
        "--colo", help="the colo whose tree --market-data-root is; required with --remote"
    )
    parser.add_argument("--rclone-bin", default="rclone")
    parser.add_argument("--skip-catalog", action="store_true")
    parser.add_argument("--skip-upload", action="store_true")


if __name__ == "__main__":
    raise SystemExit(main())
