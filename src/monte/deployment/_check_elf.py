"""Standalone target-side compatibility check embedded in the release install command."""

from __future__ import annotations

from collections import defaultdict
from functools import lru_cache
import os
from pathlib import Path
import re
import subprocess
import sys


def output(*args: str) -> str:
    return subprocess.check_output(args, text=True, env={**os.environ, "LC_ALL": "C"})


def architecture(metadata: str) -> tuple[str, ...]:
    fields = re.findall(r"^\s*(?:Class|Data|Machine):\s*(.+)$", metadata, re.MULTILINE)
    if len(fields) != 3:
        raise SystemExit("ship-release: cannot determine ELF architecture")
    return tuple(fields)


def requirements(metadata: str) -> dict[str, set[str]]:
    """Group version needs by SONAME, retaining unversioned dependencies."""
    needed = {name: set() for name in re.findall(r"\(NEEDED\).*?\[(.+?)\]", metadata)}
    groups = re.split(r"Version: \d+\s+File: (\S+)\s+Cnt: (\d+)", metadata)
    count = re.search(r"\(VERNEEDNUM\)\s+(\d+)", metadata)
    if len(groups) // 3 != (int(count[1]) if count else 0):
        raise SystemExit("ship-release: cannot read ELF version requirements")
    for i in range(1, len(groups), 3):
        name, size, entries = groups[i:i + 3]
        versions = re.findall(r"Name: (\S+)\s+Flags:", entries)
        if len(versions) != int(size):
            raise SystemExit(f"ship-release: incomplete version requirements for {name}")
        needed.setdefault(name, set()).update(versions)
    return needed


@lru_cache(maxsize=None)
def library_info(path: str) -> tuple[tuple[str, ...], set[str]]:
    metadata = output("readelf", "-WhV", path)
    # Only version definitions count. A library's own imports can have
    # matching names but provide no versions to the executable.
    return architecture(metadata), set(re.findall(r"Rev: .*?Name: (\S+)", metadata))


def check_binaries(binaries: list[str]) -> None:
    libraries = defaultdict(list)
    for line in output("/sbin/ldconfig", "-p").splitlines():
        if " => " in line:
            name, path = line.split(" => ", 1)
            libraries[name.split()[0]].append(path)
    for binary in binaries:
        metadata = output("readelf", "-WhdV", binary)
        arch = architecture(metadata)
        error = f"ship-release: {Path(binary).name} cannot run on this host"
        for name, required in requirements(metadata).items():
            # Preserve cache priority among libraries for the same architecture.
            for path in libraries[name]:
                lib_arch, exported = library_info(path)
                if arch == lib_arch:
                    break
            else:
                raise SystemExit(f"{error}: missing {name}")
            if missing := required - exported:
                raise SystemExit(f"{error}: {name} lacks {', '.join(sorted(missing))}")


if __name__ == "__main__":
    check_binaries(sys.argv[1:])
