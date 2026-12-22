"""Fetch the recorded segments one rocket-emoji-bench task needs.

Reads the `MARKET_DATA_S3_*` variables from the environment and mirrors every
segment overlapping the window into `--root`, in the layout
`MARKET_DATA_ROOT` uses (`<venue>/<product>/events/<market>/YYYY/MM/DD/`).
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone
import os
from pathlib import Path
from urllib.parse import urlparse

import boto3
from botocore.config import Config

NS = 1_000_000_000
DATA_PREFIX = "tok/market-data/v1/"  # the `tok` colo's recordings


def client():
    endpoint = urlparse(os.environ["MARKET_DATA_S3_ENDPOINT"])
    bucket = os.environ["MARKET_DATA_S3_BUCKET"]
    host = endpoint.netloc.removeprefix(f"{bucket}.")
    return bucket, boto3.client(
        "s3",
        endpoint_url=f"{endpoint.scheme}://{host}",
        aws_access_key_id=os.environ["MARKET_DATA_S3_ACCESS_KEY_ID"],
        aws_secret_access_key=os.environ["MARKET_DATA_S3_SECRET_ACCESS_KEY"],
        region_name=os.environ.get("MARKET_DATA_S3_REGION", "us-east-1"),
        config=Config(s3={"addressing_style": "path"}, max_pool_connections=16),
    )


def list_keys(s3, bucket: str, prefix: str) -> list[tuple[str, int]]:
    keys: list[tuple[str, int]] = []
    for page in s3.get_paginator("list_objects_v2").paginate(Bucket=bucket, Prefix=prefix):
        keys += [(obj["Key"], obj["Size"]) for obj in page.get("Contents", [])]
    return keys


def segment_window(key: str) -> tuple[int, int] | None:
    stem = key.rsplit("/", 1)[-1].removesuffix(".avro")
    start, _, end = stem.partition("_")
    return (int(start), int(end)) if start.isdigit() and end.isdigit() else None


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--start-ns", type=int, required=True)
    parser.add_argument("--end-ns", type=int, required=True)
    parser.add_argument(
        "--market",
        action="append",
        required=True,
        help="market directory under DATA_PREFIX, e.g. hyperliquid/events/BTC",
    )
    args = parser.parse_args()

    bucket, s3 = client()
    wanted: list[tuple[str, int]] = []
    for market in args.market:
        base = f"{DATA_PREFIX}{market}/"
        day = datetime.fromtimestamp(args.start_ns // NS, timezone.utc).date()
        last = datetime.fromtimestamp(args.end_ns // NS, timezone.utc).date()
        # Sidecars sit beside the year directories.
        top = s3.list_objects_v2(Bucket=bucket, Prefix=base, Delimiter="/")
        wanted += [(obj["Key"], obj["Size"]) for obj in top.get("Contents", [])]
        while day <= last:
            for key, size in list_keys(s3, bucket, f"{base}{day:%Y/%m/%d}/"):
                window = segment_window(key)
                if window and window[1] > args.start_ns and window[0] < args.end_ns:
                    wanted.append((key, size))
            day += timedelta(days=1)

    def fetch(item: tuple[str, int]) -> int:
        key, size = item
        target = args.root / key.removeprefix(DATA_PREFIX)
        if target.exists() and target.stat().st_size == size:
            return 0
        target.parent.mkdir(parents=True, exist_ok=True)
        partial = target.with_suffix(target.suffix + ".part")
        s3.download_file(bucket, key, str(partial))
        partial.rename(target)
        return size

    total = sum(size for _, size in wanted)
    print(f"{len(wanted)} objects, {total / 1e6:.0f} MB")
    with ThreadPoolExecutor(8) as pool:
        fetched = sum(pool.map(fetch, wanted))
    print(f"fetched {fetched / 1e6:.0f} MB into {args.root}")


if __name__ == "__main__":
    main()
