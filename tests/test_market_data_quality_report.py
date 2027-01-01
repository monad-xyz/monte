from __future__ import annotations

import contextlib
import io
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from monte.market_data.quality_report import main, scan_market_data


class MarketDataQualityReportTests(unittest.TestCase):
    def test_clean_segment_and_legacy_sidecar_are_reported_valid(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp) / "archive"
            segment = root / "coinbase/events/MON-USD/2026/06/03/100_200.avro"
            self._write_avro(segment, {"avro.schema": b'{}'})
            (segment.parents[3] / "legacy-market.json").write_text(
                json.dumps({
                    "schema_version": 1,
                    "venue": "coinbase",
                    "instrument": "COINBASE.MONUSD",
                    "market": {},
                    "venue_config": {},
                }),
                encoding="utf-8",
            )

            report = scan_market_data(root)

            self.assertEqual(report.scanned_segments, 1)
            self.assertEqual(report.valid_segments, 1)
            self.assertEqual(report.finding_count, 0)
            self.assertEqual(report.to_dict()["segments"][0]["path"], segment.relative_to(root).as_posix())

    def test_bad_segments_are_reported_and_scan_continues(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp) / "archive"
            good = root / "coinbase/events/MON-USD/2026/06/03/100_200.avro"
            self._write_avro(good, {"avro.schema": b'{}'})
            (good.parents[3] / "legacy-market.json").write_text(
                json.dumps({
                    "schema_version": 1,
                    "venue": "coinbase",
                    "instrument": "COINBASE.MONUSD",
                    "market": {},
                    "venue_config": {},
                }),
                encoding="utf-8",
            )
            corrupt = root / "kraken/events/BTC-USD/2026/06/03/300_400.avro"
            corrupt.parent.mkdir(parents=True)
            corrupt.write_bytes(b"not avro")
            unresolved = root / "hellotrade/events/DOGE/2026/06/03/500_600.avro"
            self._write_avro(unresolved, {"avro.schema": b'{}'})

            report = scan_market_data(root)

            self.assertEqual(report.scanned_segments, 3)
            self.assertEqual(report.valid_segments, 1)
            by_path = {segment.path: [finding.code for finding in segment.findings] for segment in report.segments}
            self.assertIn("invalid_avro_header", by_path[corrupt.relative_to(root).as_posix()])
            self.assertIn("unresolved_market", by_path[unresolved.relative_to(root).as_posix()])

    def test_invalid_date_and_layout_are_findings(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp) / "archive"
            bad_date = root / "coinbase/events/MON-USD/2026/02/30/100_200.avro"
            self._write_avro(bad_date, {"avro.schema": b'{}'})
            bad_layout = root / "unexpected/file.avro"
            self._write_avro(bad_layout, {"avro.schema": b'{}'})

            report = scan_market_data(root)

            by_path = {segment.path: [finding.code for finding in segment.findings] for segment in report.segments}
            self.assertIn("invalid_date", by_path[bad_date.relative_to(root).as_posix()])
            self.assertIn("invalid_layout", by_path[bad_layout.relative_to(root).as_posix()])

    def test_json_cli_returns_nonzero_when_findings_exist(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp) / "archive"
            self._write_avro(root / "coinbase/events/MON-USD/2026/06/03/100_200.avro", {"avro.schema": b'{}'})
            stdout = io.StringIO()
            with contextlib.redirect_stdout(stdout):
                code = main(["--market-data-root", str(root), "--format", "json"])

            payload = json.loads(stdout.getvalue())
            self.assertEqual(code, 1)
            self.assertEqual(payload["finding_count"], 1)
            self.assertIn("record payloads are not decoded", payload["scope"])

    @staticmethod
    def _write_avro(path: Path, metadata: dict[str, bytes]) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(_avro_header(metadata))


def _zigzag(value: int) -> bytes:
    value = (value << 1) ^ (value >> 63)
    result = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            result.append(byte | 0x80)
        else:
            result.append(byte)
            return bytes(result)


def _avro_header(metadata: dict[str, bytes]) -> bytes:
    body = bytearray(b"Obj\x01")
    body += _zigzag(len(metadata))
    for key, value in metadata.items():
        encoded_key = key.encode("utf-8")
        body += _zigzag(len(encoded_key)) + encoded_key + _zigzag(len(value)) + value
    body += _zigzag(0)
    return bytes(body) + bytes(16)


if __name__ == "__main__":
    unittest.main()
