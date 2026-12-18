"""Generate one universal funding collector from the host recorder lists."""

from __future__ import annotations

import json
from pathlib import Path
from typing import TYPE_CHECKING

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
            binary = recorder["binary"]
            if binary not in {"hyperliquid_recorder", "binance_recorder", "bybit_recorder"}:
                continue
            for item in recorder["instruments"]:
                if binary == "hyperliquid_recorder":
                    coin = item["coin"]
                    if not coin.startswith(("@", "#")) and "/" not in coin:
                        markets.add(("HYPERLIQUID", coin))
                elif item["category"] == ("perp" if binary == "binance_recorder" else "linear"):
                    markets.add((binary.removesuffix("_recorder").upper(), item["symbol"]))
    return tuple({"venue": venue, "native": native} for venue, native in sorted(markets))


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
