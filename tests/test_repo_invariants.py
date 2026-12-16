"""Unit tests for scripts/check_repo_invariants.py."""
from __future__ import annotations

import importlib.util
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

_SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "check_repo_invariants.py"
_SPEC = importlib.util.spec_from_file_location("check_repo_invariants", _SCRIPT)
assert _SPEC is not None and _SPEC.loader is not None
inv = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(inv)


class RepoInvariantsTests(unittest.TestCase):
    def test_current_repo_passes(self) -> None:
        self.assertEqual(inv.run_all(inv.REPO), [])

    def test_catches_unexpected_market_data_config_file(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = root / "crates/market_data/config"
            cfg.mkdir(parents=True)
            (cfg / "instrument-metadata.json").write_text("{}")
            (cfg / "extra.json").write_text("{}")
            errors = inv.check_market_data_config_dir(root)
            self.assertEqual(len(errors), 1)
            self.assertIn("extra.json", errors[0])

    def test_catches_debug_struct_with_secret_field(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            src = root / "crates/demo/src"
            src.mkdir(parents=True)
            (src / "lib.rs").write_text(
                "#[derive(Clone, Debug)]\npub struct BadConfig {\n    pub private_key: String,\n}\n"
            )
            errors = inv.check_debug_secret_structs(root)
            self.assertEqual(len(errors), 1)
            self.assertIn("private_key", errors[0])

    def test_catches_markout_using_midpoint_or_missing_exclude_own_orders(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            src = root / "src/monte"
            src.mkdir(parents=True)
            (src / "demo.py").write_text(
                "def compute_markout():\n"
                "    a = Midpoint('BINANCE.BTCUSDT')\n"
                "    b = Microprice('BINANCE.BTCUSDT')\n"
                "    c = Microprice('BINANCE.BTCUSDT', exclude_own_orders=True)\n"
                "    return a, b, c\n"
            )
            errors = inv.check_markout_microprice(root)
            self.assertEqual(len(errors), 2)
            self.assertTrue(any("Midpoint" in e for e in errors))
            self.assertTrue(any("exclude_own_orders=True" in e for e in errors))


if __name__ == "__main__":
    unittest.main()
