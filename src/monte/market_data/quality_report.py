"""Read-only checks for local market-data segment paths and Avro headers.

This report checks archive layout and market identity metadata only. It does
not decode Avro records or validate their market-data contents.
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
from datetime import date
import json
from pathlib import Path
import sys

from monte.market_data.avro_header import read_avro_metadata
from monte.market_data.catalog import (
    UnresolvedMarketError,
    classify_partition,
)
from monte.market_data.legacy_market import InvalidSidecarError
from monte.market_data.segment_paths import parse_avro_window, validate_relative_segment_path


@dataclass(frozen=True)
class Finding:
    code: str
    detail: str

    def to_dict(self) -> dict[str, str]:
        return {"code": self.code, "detail": self.detail}


@dataclass(frozen=True)
class SegmentResult:
    path: str
    findings: tuple[Finding, ...]

    @property
    def ok(self) -> bool:
        return not self.findings

    def to_dict(self) -> dict[str, object]:
        return {
            "path": self.path,
            "status": "ok" if self.ok else "error",
            "findings": [finding.to_dict() for finding in self.findings],
        }


@dataclass(frozen=True)
class QualityReport:
    market_data_root: str
    scanned_segments: int
    valid_segments: int
    segments: tuple[SegmentResult, ...]

    @property
    def finding_count(self) -> int:
        return sum(len(segment.findings) for segment in self.segments)

    def to_dict(self) -> dict[str, object]:
        return {
            "scope": "segment paths, Avro headers, and market identity metadata; record payloads are not decoded",
            "market_data_root": self.market_data_root,
            "scanned_segments": self.scanned_segments,
            "valid_segments": self.valid_segments,
            "segments_with_findings": self.scanned_segments - self.valid_segments,
            "finding_count": self.finding_count,
            "segments": [segment.to_dict() for segment in self.segments],
        }


def scan_market_data(market_data_root: str | Path) -> QualityReport:
    """Scan every `.avro` file below `market_data_root` without modifying it."""
    root = Path(market_data_root).expanduser().resolve(strict=True)
    if not root.is_dir():
        raise NotADirectoryError(f"market-data root is not a directory: {root}")

    results: list[SegmentResult] = []
    for path in sorted(root.rglob("*.avro")):
        relative = path.relative_to(root).as_posix()
        findings = _check_segment(root, path, relative)
        results.append(SegmentResult(path=relative, findings=tuple(findings)))

    valid = sum(segment.ok for segment in results)
    return QualityReport(
        market_data_root=str(root),
        scanned_segments=len(results),
        valid_segments=valid,
        segments=tuple(results),
    )


def _check_segment(root: Path, path: Path, relative: str) -> list[Finding]:
    findings: list[Finding] = []
    try:
        validate_relative_segment_path(relative)
        resolved = path.resolve(strict=True)
        if root not in resolved.parents:
            raise ValueError("segment resolves outside the market-data root")
        if path.is_symlink():
            raise ValueError("segment must not be a symlink")
        if not path.is_file():
            raise ValueError("segment is not a regular file")
    except (OSError, ValueError) as error:
        return [Finding("invalid_path", str(error))]

    parts = Path(relative).parts
    window = parse_avro_window(path)
    if len(parts) < 6 or window is None:
        findings.append(Finding("invalid_layout", "expected known venue layout ending in YYYY/MM/DD/<window>.avro"))
    else:
        year, month, day = parts[-4:-1]
        try:
            date(int(year), int(month), int(day))
        except ValueError:
            findings.append(Finding("invalid_date", f"invalid UTC date components: {year}/{month}/{day}"))

    try:
        read_avro_metadata(path)
    except (OSError, ValueError) as error:
        findings.append(Finding("invalid_avro_header", str(error)))
        return findings

    if not any(finding.code in {"invalid_layout", "invalid_date"} for finding in findings):
        try:
            classified = classify_partition(tuple(parts[:-4]), segment_path=path)
            if classified is None:
                findings.append(Finding("unknown_partition", "path does not match a known market-data venue layout"))
        except UnresolvedMarketError as error:
            findings.append(Finding("unresolved_market", str(error)))
        except (InvalidSidecarError, OSError, ValueError) as error:
            findings.append(Finding("invalid_market_metadata", str(error)))
    return findings


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--market-data-root", required=True, type=Path, help="local archive root to scan")
    parser.add_argument("--format", choices=("text", "json"), default="text", help="report output format")
    args = parser.parse_args(argv)

    try:
        report = scan_market_data(args.market_data_root)
    except (OSError, ValueError) as error:
        print(f"market-data-quality-report: {error}", file=sys.stderr)
        return 2

    if args.format == "json":
        print(json.dumps(report.to_dict(), indent=2, sort_keys=True))
    else:
        _print_text(report)
    return 1 if report.finding_count else 0


def _print_text(report: QualityReport) -> None:
    print(f"Market data quality report: {report.market_data_root}")
    print("Scope: segment paths, Avro headers, and market identity metadata (not record payloads)")
    print(
        f"Scanned {report.scanned_segments} segment(s): {report.valid_segments} valid, "
        f"{report.scanned_segments - report.valid_segments} with findings, {report.finding_count} finding(s)."
    )
    for segment in report.segments:
        for finding in segment.findings:
            print(f"{finding.code}: {segment.path}: {finding.detail}")


if __name__ == "__main__":
    raise SystemExit(main())
