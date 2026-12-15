"""Read a market directory's sidecar, `legacy-market.json`.

A market directory holds one market's segments for one stream, such as
`crystal/incremental/0x.../`, each under `YYYY/MM/DD/`. Segments recorded before
their venue wrote a `market_definition` into each segment's header say
nothing about their market. A one-time migration, since removed, wrote what
the venue's old checked-in config said about each such market into a sidecar
beside its segments. Readers use a segment's header first and its market directory's
sidecar second, never a checked-in config. See
docs/architecture/market-definitions.md.
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

LEGACY_MARKET_FILE = "legacy-market.json"
LEGACY_MARKET_SCHEMA_VERSION = 1
SIDECAR_FIELDS = frozenset({"schema_version", "venue", "instrument", "market", "venue_config"})


class InvalidSidecarError(ValueError):
    """A sidecar exists but does not parse as this schema."""


def sidecar_payload(
    *, venue: str, instrument: str, market: dict[str, Any], venue_config: dict[str, Any]
) -> dict[str, Any]:
    """The sidecar for `instrument` (`CRYSTAL.MONUSDC`), recorded under the
    archive's top-level directory `venue` (`crystal`): its entry in the retired
    config, and the config's venue-level keys."""
    return {
        "schema_version": LEGACY_MARKET_SCHEMA_VERSION,
        "venue": venue,
        "instrument": instrument,
        "market": market,
        "venue_config": venue_config,
    }


def render_sidecar(payload: dict[str, Any]) -> str:
    """The sidecar as written: stable, so a rerun can compare bytes."""
    return json.dumps(payload, indent=2, sort_keys=True) + "\n"


def read_sidecar(market_dir: Path) -> dict[str, Any] | None:
    """The sidecar in `market_dir`, or None if it has none."""
    path = market_dir / LEGACY_MARKET_FILE
    try:
        raw = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return None
    try:
        payload = json.loads(raw)
    except ValueError as error:
        raise InvalidSidecarError(f"{path}: {error}") from error
    if not isinstance(payload, dict) or set(payload) != SIDECAR_FIELDS:
        raise InvalidSidecarError(f"{path}: expected exactly the fields {sorted(SIDECAR_FIELDS)}")
    if payload["schema_version"] != LEGACY_MARKET_SCHEMA_VERSION:
        raise InvalidSidecarError(
            f"{path}: schema_version {payload['schema_version']!r}; "
            f"this reader reads {LEGACY_MARKET_SCHEMA_VERSION}"
        )
    instrument = payload["instrument"]
    if not isinstance(instrument, str) or "." not in instrument:
        raise InvalidSidecarError(f"{path}: instrument must be a full instrument ID")
    return payload


def sidecar_instrument(market_dir: Path) -> str | None:
    """The instrument ID `market_dir`'s sidecar names, or None."""
    payload = read_sidecar(market_dir)
    return None if payload is None else payload["instrument"]


def segment_market_dir(segment_path: Path) -> Path:
    """The market directory a segment at `.../YYYY/MM/DD/<window>.avro` is in."""
    return segment_path.parents[3]
