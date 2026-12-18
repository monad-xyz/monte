"""Generate one universal funding collector from the host recorder lists."""

from __future__ import annotations

import json
from pathlib import Path
from typing import TYPE_CHECKING

from monte.market_data.funding import FUNDING_VENUES

from . import recorded_instruments

if TYPE_CHECKING:
    from .services import DeploymentConfig


def registered_markets(hosts: Path) -> tuple[dict[str, str], ...]:
    markets = set()
    files = sorted(hosts.glob("*/production-services.json"))
    if not files:
        raise ValueError(f"funding_sync found no host service configs under {hosts}")
    for path in files:
        data = json.loads(path.read_text(encoding="utf-8"))
        for recorder in data.get("recorders", []):
            venue = recorder["binary"].removesuffix("_recorder").upper()
            if venue == "AFTERMATH_PERPS":
                venue = "AFPERPS"
            if venue not in FUNDING_VENUES:
                continue
            for item in recorder["instruments"]:
                native = _perp_native(venue, item)
                if native is not None:
                    markets.add((venue, native))
    return tuple({"venue": venue, "native": native} for venue, native in sorted(markets))


def _perp_native(venue: str, item: dict) -> str | None:
    if venue == "AFPERPS":
        return item["clearing_house_id"].lower()
    if venue == "HYPERLIQUID":
        coin = item["coin"]
        return coin if not coin.startswith(("@", "#")) and "/" not in coin else None
    if venue == "LIGHTER":
        # Perpetual and spot IDs overlap in range. The collector resolves
        # the type from orderBooks before requesting funding history.
        return str(item["market_index"])
    if venue == "ATLAS":
        return str(item["market_id"]) if item["market_id"] >= 1 << 32 else None
    if venue == "OKX":
        return item["inst_id"] if item["inst_id"].endswith("-SWAP") else None
    if venue == "CDC":
        return item["instrument_name"] if item["instrument_name"].endswith("-PERP") else None
    if venue == "EXTENDED":
        return item["market"] if not item["market"].endswith("SPOT-USD") else None
    if venue in {"QFEX", "TRAVIX"}:
        return item["symbol"]
    if venue == "KALSHI":
        return item["ticker"] if item["category"] == "perp" else None
    category = "linear" if venue == "BYBIT" else "perp"
    return item["symbol"] if item["category"] == category else None


def generate(config: DeploymentConfig, output: Path) -> list[Path]:
    if config.funding_markets is None:
        return []
    if config.colo != "univ":
        raise ValueError("funding_sync requires colo univ")
    directory = output / recorded_instruments.BUNDLE_DIR
    directory.mkdir(parents=True, exist_ok=True)
    markets = directory / "funding-sync.json"
    markets.write_text(recorded_instruments.file_contents(config.funding_markets), encoding="utf-8")
    service = output / "systemd/monte-funding-sync.service"
    timer = service.with_suffix(".timer")
    service.write_text(
        f"""[Unit]
Description=Collect settled perpetual funding rates
Wants=network-online.target
After=network-online.target

[Service]
Type=oneshot
User={config.user}
Group={config.group}
WorkingDirectory={config.repo_path}
Environment=MARKET_DATA_ROOT={config.market_data_root}
Environment=MARKET_DATA_RECORDED_INSTRUMENTS={config.recorded_instruments_dir}/{markets.name}
Environment=MARKET_DATA_SEGMENT_SPOOL={config.segment_spool_root}
ExecStart={config.repo_path}/target/release/funding_sync
TimeoutStartSec=12h
""",
        encoding="utf-8",
    )
    timer.write_text(
        """[Unit]
Description=Sync funding five minutes after each UTC hour

[Timer]
OnCalendar=*-*-* *:05:00 UTC
Persistent=true

[Install]
WantedBy=timers.target
""",
        encoding="utf-8",
    )
    return [markets, service, timer]
