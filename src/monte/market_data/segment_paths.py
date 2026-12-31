"""Containment validation for market-data segment paths and object keys."""

from __future__ import annotations

from pathlib import Path, PurePosixPath
import stat


def _has_control_char(value: str) -> bool:
    return any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in value)


def validate_path_component(raw: str, *, label: str = "path component") -> str:
    """Validate a single POSIX path component (no slashes, traversal, or control chars)."""
    if not isinstance(raw, str) or not raw:
        raise ValueError(f"{label} must be a non-empty string")
    if "/" in raw or "\\" in raw or _has_control_char(raw):
        raise ValueError(f"invalid {label}: {raw!r}")
    if raw in (".", ".."):
        raise ValueError(f"{label} contains unsafe component: {raw!r}")
    return raw


def validate_relative_segment_path(raw: str) -> str:
    """Validate a relative POSIX segment path (no absolute paths, traversal,
    empty components, backslashes, or ASCII control characters)."""
    if not isinstance(raw, str) or not raw:
        raise ValueError("segment relative path must be a non-empty string")
    if "\\" in raw or _has_control_char(raw):
        raise ValueError(f"invalid segment relative path: {raw!r}")
    if raw.startswith("/") or raw.endswith("/"):
        raise ValueError(
            f"segment relative path must be relative with no leading or trailing slash: {raw!r}"
        )
    parts = raw.split("/")
    if any(part in ("", ".", "..") for part in parts):
        raise ValueError(f"segment relative path contains unsafe component: {raw!r}")
    pure = PurePosixPath(raw)
    if pure.is_absolute():
        raise ValueError(f"segment relative path must be relative: {raw!r}")
    return pure.as_posix()


def resolve_contained_path(root: str | Path, relative_path: str) -> Path:
    """Resolve `root / relative_path` and verify it stays strictly inside `root`."""
    validated = validate_relative_segment_path(relative_path)
    resolved_root = Path(root).resolve()
    target = (resolved_root / validated).resolve()
    if resolved_root not in target.parents:
        raise ValueError(f"path escapes root {resolved_root}: {relative_path!r}")
    return target


def validate_local_segment_file(
    *,
    local_path: str | Path,
    market_data_root: str | Path,
    data_prefix: str,
    object_key: str,
) -> tuple[Path, str, int]:
    """Validate that an upload candidate's local file is a regular (non-symlink)
    file contained under `market_data_root`, and that `object_key` equals
    `<data_prefix>/<relative_path>`.

    Returns `(resolved_local_path, relative_path, byte_size)`.
    Raises `ValueError` on any containment, object-key, symlink, or file-type
    violation, and `FileNotFoundError` when a contained path is absent on disk.
    """
    if not str(local_path):
        raise ValueError("segment local_path must be non-empty")
    raw_path = Path(local_path)
    resolved_root = Path(market_data_root).resolve()
    resolved_file = raw_path.resolve()
    if resolved_root not in resolved_file.parents:
        raise ValueError(
            f"segment local_path escapes market_data_root {resolved_root}: {local_path}"
        )

    relative = validate_relative_segment_path(
        resolved_file.relative_to(resolved_root).as_posix()
    )
    expected_key = f"{data_prefix.strip('/')}/{relative}"
    if object_key != expected_key:
        raise ValueError(
            f"segment object_key {object_key!r} does not match expected {expected_key!r}"
        )

    st = raw_path.lstat()
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise ValueError(
            f"segment local_path must be a regular file (not a symlink): {local_path}"
        )
    return resolved_file, relative, st.st_size


def validate_relative_local_segment(
    *,
    market_data_root: str | Path,
    relative_path: str,
    data_prefix: str,
) -> tuple[Path, str, int]:
    """Validate a manifest segment's relative path and its backing local file
    under `market_data_root`."""
    validated = validate_relative_segment_path(relative_path)
    raw_path = Path(market_data_root) / validated
    return validate_local_segment_file(
        local_path=raw_path,
        market_data_root=market_data_root,
        data_prefix=data_prefix,
        object_key=f"{data_prefix.strip('/')}/{validated}",
    )


def segment_market_dir_relative(relative_path: str) -> str:
    """Return the validated market directory relative path (`<venue>/.../<market>`)
    for a segment path `<market_dir>/<YYYY>/<MM>/<DD>/<file>`."""
    validated = validate_relative_segment_path(relative_path)
    parents = PurePosixPath(validated).parents
    if len(parents) < 5:
        raise ValueError(
            f"segment relative path too shallow for market directory: {relative_path!r}"
        )
    return validate_relative_segment_path(parents[3].as_posix())


def parse_avro_window(path: str | Path) -> tuple[int, int | None] | None:
    """Parse `<start_ns>.avro` or `<start_ns>_<end_ns>.avro` into `(start_ns, end_ns)`."""
    candidate = Path(path)
    if candidate.suffix != ".avro":
        return None
    stem = candidate.stem
    if "_" in stem:
        start_raw, end_raw = stem.split("_", 1)
        if start_raw.isascii() and start_raw.isdigit() and end_raw.isascii() and end_raw.isdigit():
            return int(start_raw), int(end_raw)
        return None
    if stem.isascii() and stem.isdigit():
        return int(stem), None
    return None
