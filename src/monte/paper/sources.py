"""Local market data credentials. Only the selected recorder receives keys entered in Paper."""

from __future__ import annotations

import json
import os
from pathlib import Path
import stat
import subprocess
import tempfile

FIELDS = {
    "kalshi": ("KALSHI_API_KEY_ID", "KALSHI_PRIVATE_KEY_PEM"),
    "pyth": ("PYTH_PRO_API_KEY",),
    "databento": ("DATABENTO_API_KEY",),
}
SECRET_NAMES = {k for keys in FIELDS.values() for k in keys} | {
    "KALSHI_API_KEY", "KALSHI_PRIVATE_KEY", "KALSHI_PRIVATE_KEY_PATH",
}


def configured_sources(recorder: Path) -> set[str]:
    """Use the recorder's own .env lookup. Never copy key material into the response."""
    try:
        result = subprocess.run([str(recorder), "--configured-sources"], stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, timeout=4, check=True, text=True)
        return set(result.stdout.splitlines()) & FIELDS.keys()
    except (OSError, subprocess.SubprocessError):
        # Older binaries can still use exported credentials.
        sources = {v for v, keys in FIELDS.items() if all(os.getenv(k) for k in keys)}
        if (os.getenv("KALSHI_API_KEY_ID") or os.getenv("KALSHI_API_KEY")) and (
                os.getenv("KALSHI_PRIVATE_KEY_PATH") or os.getenv("KALSHI_PRIVATE_KEY_PEM") or os.getenv("KALSHI_PRIVATE_KEY")):
            sources.add("kalshi")
        return sources


def _credentials(venue: str, fields: dict) -> dict[str, str]:
    if not isinstance(fields, dict) or set(fields) != set(FIELDS[venue]):
        raise ValueError("Complete all credential fields.")
    result = {}
    for key, value in fields.items():
        if not isinstance(value, str) or not value.strip() or "\0" in value or len(value) > 16384:
            raise ValueError("Enter a valid credential.")
        value = value.strip()
        if key == "KALSHI_PRIVATE_KEY_PEM":
            if not value.startswith("-----BEGIN ") or not value.endswith("PRIVATE KEY-----"):
                raise ValueError("Select a Kalshi private key in PEM format.")
        elif not value.isascii() or not value.isprintable() or " " in value:
            raise ValueError("The API key cannot contain spaces or control characters.")
        result[key] = value
    return result


class DataSources:
    def __init__(self, root: Path, external: set[str]) -> None:
        self.path = root / "data-sources.json"
        self.external = external
        self.session: dict[str, dict] = {}
        self.saved: dict[str, dict] = {}
        self.disabled: set[str] = set()
        if self.path.exists():
            info = self.path.lstat()
            if not stat.S_ISREG(info.st_mode) or info.st_mode & 0o077 or info.st_uid != os.getuid():
                raise ValueError("Paper requires an owner-only data-sources.json file (mode 600).")
            data = json.loads(self.path.read_text(encoding="utf-8"))
            self.saved = {v: _credentials(v, fields) for v, fields in data["saved"].items() if v in FIELDS}
            self.disabled = set(data["disabled"]) & FIELDS.keys()

    def origin(self, venue: str) -> str:
        if venue in self.session:
            return "Session"
        if venue in self.saved:
            return "Saved locally"
        return "Environment" if venue in self.external else ""

    @property
    def enabled(self) -> set[str]:
        return {v for v in FIELDS if self.origin(v) and v not in self.disabled}

    def status(self) -> dict:
        return {v: {"origin": self.origin(v), "enabled": v in self.enabled} for v in FIELDS}

    def environment(self, venue: str, fields: dict | None = None) -> dict:
        # Retain other recorder settings, but do not forward credentials across venues.
        env = {k: v for k, v in os.environ.items() if k not in SECRET_NAMES}
        if venue not in FIELDS:
            return env
        keys = fields or self.session.get(venue) or self.saved.get(venue)
        if keys:
            env.update(keys)
            # Do not let endpoint overrides in a local .env redirect UI credentials.
            if venue == "pyth":
                env["PYTH_PRO_WS_URLS"] = ",".join(f"wss://pyth-lazer-{i}.dourolabs.app/v1/stream" for i in range(3))
                env["PYTH_PRO_REST_URL"] = "https://pyth.dourolabs.app/v1"
            elif venue == "kalshi":
                env["KALSHI_ENV"] = "prod"
                env["KALSHI_REST_URL"] = "https://external-api.kalshi.com/trade-api/v2"
                env["KALSHI_WS_URL"] = "wss://external-api-ws.kalshi.com/trade-api/ws/v2"
        else:
            for key in SECRET_NAMES:
                if key.startswith(venue.upper() + "_") and key in os.environ:
                    env[key] = os.environ[key]
        return env

    def test(self, recorder: Path, venue: str, fields: dict) -> None:
        if not fields and not self.origin(venue):
            raise ValueError("Enter credentials first.")
        env = self.environment(venue, _credentials(venue, fields) if fields else None)
        try:
            subprocess.run([str(recorder), "--check-connection", venue], env=env, check=True,
                           stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=15)
        except subprocess.TimeoutExpired:
            raise ValueError("Connection timed out. Check your network.") from None
        except (OSError, subprocess.CalledProcessError):
            raise ValueError("Connection failed. Check your credentials and network access.") from None

    def update(self, venue: str, action: str, fields: dict, remember: bool) -> None:
        saved, session, disabled = self.saved.copy(), self.session.copy(), self.disabled.copy()
        if action == "save":
            keys = _credentials(venue, fields)
            saved.pop(venue, None)
            session.pop(venue, None)
            (saved if remember else session)[venue] = keys
            disabled.discard(venue)
        elif action == "forget":
            saved.pop(venue, None)
            session.pop(venue, None)
            disabled.add(venue)
        elif action == "disable":
            disabled.add(venue)
        elif action == "enable" and self.origin(venue):
            disabled.discard(venue)
        else:
            raise ValueError("Configure this source first.")
        if saved != self.saved or disabled != self.disabled:
            # NamedTemporaryFile creates a private 0600 file before the first write.
            with tempfile.NamedTemporaryFile("w", dir=self.path.parent, prefix=".data-sources-",
                                             suffix=".tmp", delete=False) as tmp:
                path = Path(tmp.name)
                try:
                    json.dump({"saved": saved, "disabled": sorted(disabled)}, tmp)
                    tmp.flush()
                    path.replace(self.path)
                except BaseException:
                    path.unlink(missing_ok=True)
                    raise
        self.saved, self.session, self.disabled = saved, session, disabled
