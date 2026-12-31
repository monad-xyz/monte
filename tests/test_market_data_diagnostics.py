import json, subprocess, tempfile, unittest
from pathlib import Path
from monte.market_data.metadata_db import (
    DIAGNOSTIC_COLUMNS, build_diagnostics_upsert_script,
    ingest_diagnostic_spool, write_spool_diagnostics_csv,
)

def event(exchange="CRYSTAL", first_block=10, keys=None):
    return {
        "schema_version": 1, "exchange": exchange, "kind": "unconfigured_market",
        "elapsed_seconds": 62, "total_count": 300,
        "first_block": first_block, "first_log_index": 1,
        "last_block": first_block + 10, "last_log_index": 9,
        "observed_at": "2026-09-21T18:00:00.000Z",
        "keys": keys or [
            {"detail_key": "31", "count": 200, "first_block": first_block,
             "first_log_index": 1, "last_block": first_block + 10, "last_log_index": 9},
            {"detail_key": "50", "count": 100, "first_block": first_block,
             "first_log_index": 2, "last_block": first_block + 10, "last_log_index": 8},
        ],
    }

class DiagnosticSpoolTests(unittest.TestCase):
    def test_each_reported_key_becomes_a_row(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "spool"; root.mkdir()
            (root / "diagnostic-a.json").write_text(json.dumps(event()))
            out = Path(tmp) / "d.csv"
            batch = write_spool_diagnostics_csv(spool_root=root, output_path=out)
            self.assertEqual(batch.row_count, 2)
            rows = out.read_text().splitlines()
            self.assertEqual(rows[0], ",".join(DIAGNOSTIC_COLUMNS))
            self.assertIn("CRYSTAL,unconfigured_market,31,200,10,1,20,9,62", rows[1])

    def test_malformed_event_is_left_pending_not_dropped(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "spool"; root.mkdir()
            (root / "diagnostic-bad.json").write_text("{not json")
            (root / "diagnostic-ok.json").write_text(json.dumps(event()))
            out = Path(tmp) / "d.csv"
            batch = write_spool_diagnostics_csv(spool_root=root, output_path=out)
            self.assertEqual(batch.row_count, 2)
            # Only the good event is acknowledged; the bad one stays for a human.
            self.assertEqual([p.name for p in batch.event_paths], ["diagnostic-ok.json"])

    def test_missing_spool_root_is_not_an_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "d.csv"
            batch = write_spool_diagnostics_csv(spool_root=Path(tmp) / "nope", output_path=out)
            self.assertEqual(batch.row_count, 0)

    def test_ingest_acknowledges_events_and_upserts(self):
        calls = []
        def runner(argv, env=None):
            calls.append(argv)
            return subprocess.CompletedProcess(argv, 0, "", "")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "spool"; root.mkdir()
            (root / "diagnostic-a.json").write_text(json.dumps(event()))
            result = ingest_diagnostic_spool(
                spool_root=root, database_url="postgresql://u@h/db", runner=runner)
            self.assertEqual(result.diagnostic_rows, 2)
            self.assertEqual(result.event_rows, 1)
            self.assertEqual(list(root.glob("*.json")), [])
            self.assertEqual(len(calls), 1)

    def test_no_events_skips_psql_entirely(self):
        def runner(argv, env=None):
            raise AssertionError("psql should not run with an empty spool")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "spool"; root.mkdir()
            result = ingest_diagnostic_spool(
                spool_root=root, database_url="postgresql://u@h/db", runner=runner)
            self.assertEqual(result.diagnostic_rows, 0)

    def test_upsert_is_idempotent_on_the_same_summary(self):
        sql = build_diagnostics_upsert_script(csv_path="/tmp/x.csv")
        self.assertIn("ON CONFLICT (exchange, kind, detail_key, first_block, first_log_index)", sql)
        self.assertIn("CREATE TABLE IF NOT EXISTS", sql)

if __name__ == "__main__":
    unittest.main()
