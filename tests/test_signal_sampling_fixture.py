"""Verify that signal_sampling_fixture never mutates fixtures unless requested."""
from __future__ import annotations

import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from tests.signal_sampling_fixture import assert_matches_fixture


class SignalSamplingFixtureTests(unittest.TestCase):
    def test_mismatch_fails_without_rewriting_fixture(self) -> None:
        with TemporaryDirectory() as tmp:
            fixture = Path(tmp) / "sample.csv"
            fixture.write_text("ts,val\n1,10\n")
            with patch.dict(os.environ, {}, clear=False):
                os.environ.pop("REGENERATE_SIGNAL_FIXTURES", None)
                with self.assertRaises(AssertionError) as ctx:
                    assert_matches_fixture(self, "ts,val\n1,99\n", fixture)
            self.assertIn("REGENERATE_SIGNAL_FIXTURES=1", str(ctx.exception))
            self.assertEqual(fixture.read_text(), "ts,val\n1,10\n")

    def test_missing_fixture_fails_without_creating_file(self) -> None:
        with TemporaryDirectory() as tmp:
            fixture = Path(tmp) / "missing.csv"
            with patch.dict(os.environ, {}, clear=False):
                os.environ.pop("REGENERATE_SIGNAL_FIXTURES", None)
                with self.assertRaises(AssertionError):
                    assert_matches_fixture(self, "ts,val\n1,10\n", fixture)
            self.assertFalse(fixture.exists())

    def test_regenerate_flag_rewrites_fixture(self) -> None:
        with TemporaryDirectory() as tmp:
            fixture = Path(tmp) / "sample.csv"
            fixture.write_text("ts,val\n1,10\n")
            with patch.dict(os.environ, {"REGENERATE_SIGNAL_FIXTURES": "1"}):
                assert_matches_fixture(self, "ts,val\n1,99\n", fixture)
            self.assertEqual(fixture.read_text(), "ts,val\n1,99\n")

    def test_min_rows_enforced(self) -> None:
        with TemporaryDirectory() as tmp:
            fixture = Path(tmp) / "sample.csv"
            fixture.write_text("ts,val\n1,10\n")
            with self.assertRaises(AssertionError):
                assert_matches_fixture(self, "ts,val\n1,10\n", fixture, min_rows=2)


if __name__ == "__main__":
    unittest.main()
