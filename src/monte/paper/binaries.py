"""Find the Rust and NATS binaries `monte paper` runs."""

from __future__ import annotations

from collections.abc import Iterable
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile

from monte._cargo import cargo_profile, cargo_profile_dir
from monte._release_binaries import (
    ReleaseBinariesUnavailable,
    _curl,
    default_cache_dir,
    install_release_binaries,
    release_version,
    source_build_reason,
    unpack_verified,
)

NATS_VERSION = "2.15.4"
# From that release's SHA256SUMS.
NATS_SHA256 = {
    "darwin-amd64": "1242c2f024a838cc4fe3f36150cf02322df8142e718e5e6b801941d0285fd6c4",
    "darwin-arm64": "d66e8400b8451259f3908b7098e3df59942de32266503c71ae04132b381de783",
    "linux-amd64": "f18e89a0646174fef4eae3ba9f6e8bec96f277657f089f1c2e6b51d3f37b9d85",
    "linux-arm64": "8ce448e40add804c5ed7be3fffe6d0e821d62afe4206c3241dad5c1266434d93",
}


def monte_binaries(repo_root: Path, names: Iterable[str], *, build: bool = False) -> dict[str, Path]:
    """The named binaries, from a release if it suits the checkout, else from Cargo."""
    names = tuple(names)
    reason = "--build was passed" if build else source_build_reason(repo_root, names=names)
    if reason is None:
        try:
            return install_release_binaries(release_version(repo_root), names)
        except ReleaseBinariesUnavailable as error:
            reason = str(error)
    if shutil.which("cargo") is None:
        raise SystemExit(
            f"The Rust binaries must be built with Cargo ({reason}), but `cargo` is not on PATH.\n"
            "Install Rust from https://rustup.rs, open a new shell, and re-run."
        )
    print(f"Building the Rust binaries with Cargo: {reason}.")
    print("The first build can take several minutes.", flush=True)
    command = ["cargo", "build", "--locked", "--profile", cargo_profile()]
    for name in names:
        command += ["--bin", name]
    if subprocess.run(command, cwd=repo_root).returncode != 0:
        raise SystemExit("Building the Rust binaries failed.")
    target = repo_root / (os.environ.get("CARGO_TARGET_DIR", "").strip() or "target")
    return {name: target / cargo_profile_dir() / name for name in names}


def nats_server() -> Path:
    """The pinned NATS server, which carries prices between the local processes."""
    machine = {"x86_64": "amd64", "arm64": "arm64", "aarch64": "arm64"}.get(platform.machine(), "")
    key = f"{platform.system().lower()}-{machine}"
    if key not in NATS_SHA256:
        raise SystemExit(f"monte paper does not support {platform.system()} {platform.machine()}.")
    stage = f"nats-server-v{NATS_VERSION}-{key}"
    installed = default_cache_dir().parent / "nats" / stage
    if not installed.is_file():
        installed.parent.mkdir(parents=True, exist_ok=True)
        url = f"https://github.com/nats-io/nats-server/releases/download/v{NATS_VERSION}/{stage}.tar.gz"
        print(f"Downloading NATS server v{NATS_VERSION}...", flush=True)
        try:
            with tempfile.TemporaryDirectory(dir=installed.parent) as tmp:
                archive = Path(tmp) / f"{stage}.tar.gz"
                _curl(url, archive)
                binary = Path(tmp) / "nats-server"
                unpack_verified(archive, NATS_SHA256[key], {f"{stage}/nats-server": binary})
                binary.replace(installed)
        except ReleaseBinariesUnavailable as error:
            raise SystemExit(f"Could not install the NATS server: {error}") from error
    return installed
