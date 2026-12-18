"""Prefetch funding independently of the simulation's order book colo."""

from pathlib import Path
from typing import Any


FUNDING_VENUES = frozenset(
    {
        "AFPERPS",
        "BINANCE",
        "BYBIT",
        "HYPERLIQUID",
        "ATLAS",
        "BASED",
        "BITGET",
        "CDC",
        "EXTENDED",
        "GATE",
        "KALSHI",
        "KUCOIN",
        "LIGHTER",
        "OKX",
        "QFEX",
        "TRAVIX",
    }
)


def funding_instruments(payload: dict[str, Any]) -> list[str]:
    if not payload.get("include_funding"):
        return []
    simulators = payload.get("simulators") or [payload.get("simulator", {})]
    ids = {item["instrument"] for item in simulators if "instrument" in item}
    return sorted(
        name
        for name in ids
        if name.partition(".")[0] in FUNDING_VENUES
        and (not name.startswith("KALSHI.") or name.startswith("KALSHI.PERP."))
        and name.endswith("P")
        and not name.endswith("GBP")
        and not name.startswith("HYPERLIQUID.OUTCOME.")
    )


def prefetch_funding(payload: dict[str, Any], env: dict[str, str], repo_root: Path) -> bool:
    instruments = funding_instruments(payload)
    if not instruments or not any(
        env.get(key) for key in ("MARKET_DATA_RCLONE_REMOTE", "MONTE_RCLONE_REMOTE", "MARKET_DATA_S3_BUCKET")
    ):
        return False
    from monte.signal_sampling.cloud_prefetch import (
        object_store_from_env,
        prefetch_market_data,
        runner_with_env,
    )

    root = repo_root / payload.get("funding_root", Path(payload["market_data_root"]).parent / "univ")
    catalog = Path(env.get("MONTE_CATALOG_ROOT", root.parent / "catalog" / "univ"))
    store, fetch_env, temp = object_store_from_env(env=env, colo="univ")
    try:
        prefetch_market_data(
            instruments=instruments,
            start=payload["start_ns"],
            end=payload["end_ns"],
            market_data_root=root,
            catalog_root=catalog.parent / "univ",
            store=store,
            runner=runner_with_env(fetch_env),
            ignore_missing_manifest=True,
        )
        return True
    finally:
        if temp is not None:
            temp.cleanup()
