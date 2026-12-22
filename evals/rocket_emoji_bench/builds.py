"""Builds of an agent's own Signals for the venue to run.

The agent writes Signals in its workspace's `signals/` crate. With a
deployment it sends that crate's `src/`, less `src/bin/`; the venue compiles
those files with its own `Cargo.toml`, `Cargo.lock` and `src/bin/` against its
own copy of Monte, so an agent changes neither the dependencies nor the
simulator. Each distinct set of sources is built once and kept, sources and
binaries, under the run's `builds/<id>/`.

The agent's code then runs inside the venue, which holds the whole recording.
`FORBIDDEN` refuses the plain ways to read a file, start a process or reach
the network. It is a tripwire and not a sandbox: Monte's own crates read files
too. The kept sources are what a reviewer reads.
"""

from __future__ import annotations

import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import threading

BINARIES = ("strategy_simulation", "signal_sampling")
MAX_FILES = 100
MAX_BYTES = 1_000_000
BUILD_TIMEOUT_SECONDS = 900
SOURCE_PATH = re.compile(r"(?:[A-Za-z0-9_]+/)*[A-Za-z0-9_]+\.rs")
FORBIDDEN = re.compile(
    r"\b(fs|File|OpenOptions|Path|PathBuf|read_dir|read_link|metadata|net|process|Command|os|env"
    r"|unsafe|extern|include|include_str|include_bytes|libc)\b|#\s*\[\s*path\b"
)


class BuildError(Exception):
    """The agent's sources were refused or did not compile."""


def check(sources: object) -> dict[str, str]:
    """The sources an agent sent, or a `BuildError` saying what is wrong with them."""
    if not isinstance(sources, dict) or "lib.rs" not in sources:
        raise BuildError("signals must be a map of the files under signals/src, lib.rs among them")
    if len(sources) > MAX_FILES:
        raise BuildError(f"signals has more than {MAX_FILES} files")
    size = 0
    for path, text in sources.items():
        if not isinstance(path, str) or not SOURCE_PATH.fullmatch(path) or path.startswith("bin/"):
            raise BuildError(f"signals: {path!r} is not a .rs file under src/ outside src/bin/")
        if not isinstance(text, str):
            raise BuildError(f"signals: {path} is not text")
        size += len(text.encode())
        word = FORBIDDEN.search(text)
        if word:
            line = text.count("\n", 0, word.start()) + 1
            raise BuildError(
                f"signals: src/{path}:{line} uses `{word.group()}`. A Signal computes from the market data"
                " Monte hands it; the venue does not build code that names the file system, the network,"
                " processes, the environment, `unsafe` or `include`. Rename it if it is only an identifier"
            )
    if size > MAX_BYTES:
        raise BuildError(f"signals is larger than {MAX_BYTES} bytes")
    return sources


def write(sources: dict[str, str], src: Path) -> None:
    for name, text in sources.items():
        path = src / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")


class Builds:
    def __init__(self, crate: Path, stock: Path, store: Path) -> None:
        """`crate` is the venue's Signals crate; `stock` holds Monte's own binaries; `store` keeps the builds."""
        self.crate = crate
        self.stock = stock
        self.store = store
        self.lock = threading.Lock()

    def directory(self, build: str | None) -> Path:
        """Where a build's binaries are; None is Monte without any Signal of the agent's."""
        return self.stock if build is None else self.store / build

    def build(self, sources: object) -> str | None:
        """The id of the build of these sources, compiling them if they are new."""
        if sources is None:
            return None
        sources = check(sources)
        build = hashlib.sha256(json.dumps(sources, sort_keys=True).encode()).hexdigest()[:12]
        directory = self.store / build
        with self.lock:
            if directory.exists():
                return build
            src = self.crate / "src"
            for path in src.iterdir():
                if path.name != "bin":
                    shutil.rmtree(path) if path.is_dir() else path.unlink()
            write(sources, src)
            try:
                done = subprocess.run(
                    ["cargo", "build", "--release", "--offline", "--color", "never", "--bins"],
                    cwd=self.crate,
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=BUILD_TIMEOUT_SECONDS,
                )
            except subprocess.TimeoutExpired as error:
                raise BuildError(f"signals did not build in {BUILD_TIMEOUT_SECONDS} seconds") from error
            if done.returncode != 0:
                raise BuildError("signals did not build:\n" + done.stderr.strip()[-6000:])
            staging = self.store / f"{build}.part"
            shutil.rmtree(staging, ignore_errors=True)
            write(sources, staging / "src")
            for name in BINARIES:
                shutil.copy2(self.crate / "target/release" / name, staging / name)
            staging.rename(directory)
        return build
