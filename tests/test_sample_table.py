from __future__ import annotations

import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

import numpy as np

from monte.fitting import read_labeled_sample_table, read_sample_table


class ReadSampleTableTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def test_csv_numbers_keep_every_digit(self) -> None:
        # The first is a value pandas' default parser truncates.
        cells = ["-0.000000118675316066744", "0.1", "1582.26", "", "123456789.012345"]
        now = ["1792421221000000123", "", "1792421221000000125", "7", "8"]
        path = self.root / "samples.csv"
        rows = [f"{1792421221000000001 + i},{a},{b},0xab" for i, (a, b) in enumerate(zip(cells, now))]
        path.write_text("\n".join(["timestamp,ret,now,hash", *rows]) + "\n", encoding="utf-8")

        df = read_sample_table(path)
        for cell, value in zip(cells, df["ret"], strict=True):
            if cell:
                self.assertEqual(value, float(cell))
            else:
                self.assertTrue(np.isnan(value))
        self.assertEqual(df["timestamp"].tolist(), [1792421221000000001 + i for i in range(5)])
        self.assertEqual(df["now"].dropna().tolist(), [int(cell) for cell in now if cell])
        self.assertTrue(df["now"].isna()[1])
        self.assertEqual(df["hash"][0], "0xab")

        labeled = read_labeled_sample_table(path, {"ret": "return", "now": "clock"})
        self.assertEqual(labeled["return"][0], float(cells[0]))
        self.assertEqual(labeled["clock"][0], int(now[0]))

    def test_large_floats_with_blanks_stay_floats(self) -> None:
        path = self.root / "samples.csv"
        path.write_text("timestamp,v\n1,20000000000000000\n2,\n3,0.5\n", encoding="utf-8")
        df = read_sample_table(path)
        self.assertEqual(df["v"].dtype, "float64")
        self.assertEqual(df["v"].dropna().tolist(), [2e16, 0.5])

    def test_repeated_column_names_are_numbered_alike(self) -> None:
        now = 1792421221000000123
        path = self.root / "samples.csv"
        path.write_text(f"timestamp,p,p,now,now\n5,1.5,2.5,7,{now}\n6,,3.5,8,\n", encoding="utf-8")
        np.save(self.root / "ts.npy", np.array([5, 6], dtype="<u8"))
        np.save(self.root / "columns.npy", np.array([[1.5, 2.5, 7, now], [np.nan, 3.5, 8, np.nan]]))
        np.save(self.root / "integers.npy", np.array([[7, now], [8, 0]]))
        columns = [("p", "number"), ("p", "number"), ("now", "integer"), ("now", "integer")]
        (self.root / "columns.json").write_text(
            json.dumps([{"name": name, "type": kind} for name, kind in columns]), encoding="utf-8"
        )
        for df in (read_sample_table(path), read_sample_table(self.root)):
            self.assertEqual(list(df.columns), ["timestamp", "p", "p.1", "now", "now.1"])
            self.assertEqual(df["p.1"].tolist(), [2.5, 3.5])
            self.assertEqual(df["now"].tolist(), [7, 8])
            self.assertEqual(df["now.1"][0], now)
            self.assertTrue(df["now.1"].isna()[1])

    def test_npy_directory_reads_like_a_csv(self) -> None:
        values = np.array([[1.0, 1582.2599999999998], [0.0, np.nan]])
        np.save(self.root / "ts.npy", np.array([5, 6], dtype="<u8"))
        np.save(self.root / "columns.npy", values)
        (self.root / "columns.json").write_text(json.dumps([{"name": name, "type": "number"} for name in ("fired", "mid")]), encoding="utf-8")
        df = read_labeled_sample_table(self.root, {"mid": "price"})
        self.assertEqual(list(df.columns), ["timestamp", "datetime_utc", "fired", "price"])
        self.assertEqual(df["timestamp"].tolist(), [5, 6])
        self.assertEqual(df["price"][0], 1582.2599999999998)
        self.assertTrue(np.isnan(df["price"][1]))


if __name__ == "__main__":
    unittest.main()
