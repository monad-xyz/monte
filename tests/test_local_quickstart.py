from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import shutil
from tempfile import TemporaryDirectory
import unittest
from unittest import mock

from monte.fitting import load_signal

REPO_ROOT = Path(__file__).resolve().parents[1]
QUICKSTART_PATH = REPO_ROOT / "examples" / "local_quickstart.py"


def _load_quickstart_module():
    spec = importlib.util.spec_from_file_location("local_quickstart", QUICKSTART_PATH)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class LocalQuickstartTests(unittest.TestCase):
    def test_missing_cargo_message(self) -> None:
        quickstart = _load_quickstart_module()
        both = {
            "MONTE_SIGNAL_SAMPLING_BINARY": "/opt/signal_sampling",
            "MONTE_STRATEGY_SIMULATION_BINARY": "/opt/strategy_simulation",
        }
        one = {"MONTE_SIGNAL_SAMPLING_BINARY": "/opt/signal_sampling"}
        blank = {key: "  " for key in both}

        with mock.patch.object(quickstart.shutil, "which", return_value=None):
            for env in ({}, one, blank):
                with self.subTest(env=env):
                    message = quickstart.missing_cargo_message(env)
                    self.assertIsNotNone(message)
                    self.assertIn("rustup", message)
            self.assertIsNone(quickstart.missing_cargo_message(both))

        with mock.patch.object(quickstart.shutil, "which", return_value="/usr/bin/cargo"):
            self.assertIsNone(quickstart.missing_cargo_message({}))

    def test_main_exits_without_cargo(self) -> None:
        quickstart = _load_quickstart_module()
        with (
            mock.patch.object(quickstart, "missing_cargo_message", return_value="no cargo"),
            mock.patch.object(quickstart, "run_quickstart") as run_quickstart,
            mock.patch.object(quickstart.sys, "stderr") as stderr,
        ):
            self.assertEqual(quickstart.main([]), 1)
        run_quickstart.assert_not_called()
        stderr.write.assert_any_call("no cargo")

    def test_local_quickstart_runs_end_to_end(self) -> None:
        if shutil.which("cargo") is None:
            self.skipTest("cargo is required to run the Rust sampling and simulation binaries")

        quickstart = _load_quickstart_module()
        with TemporaryDirectory(prefix="monte-local-quickstart-test-") as tmp:
            out_dir = Path(tmp)
            result = quickstart.run_quickstart(out_dir)

            self.assertGreater(result["train_rows"], 1_000)
            self.assertGreater(result["train_r2"], 0.3)
            self.assertTrue(result["learned_weights"])

            valuation_path = Path(result["valuation_path"])
            strategy_path = Path(result["strategy_path"])
            self.assertTrue(valuation_path.is_file())
            self.assertTrue(strategy_path.is_file())

            # Verify exported artifacts round-trip cleanly.
            loaded_valuation = load_signal(valuation_path)
            self.assertTrue(loaded_valuation.id)
            strategy_payload = json.loads(strategy_path.read_text(encoding="utf-8"))
            self.assertIn("actors", strategy_payload)
            self.assertIn("signals", strategy_payload)

            strategies = result["summary"]["strategies"]
            for case_name in ("baseline_midpoint", "fitted_nnls"):
                self.assertIn(case_name, strategies)
                stats = strategies[case_name]["instr_stats"][quickstart.TRADED_INSTRUMENT]
                self.assertGreater(stats["num_fills"], 0)


if __name__ == "__main__":
    unittest.main()
