"""The ``npy`` output of signal sampling: a directory of NumPy arrays."""

from __future__ import annotations

from collections.abc import Iterator
from dataclasses import dataclass
import json
from pathlib import Path
from typing import Any

# Rust's NpyOutput documents each file's layout. It puts columns.json in place
# last, so that file marks a complete set.
COLUMNS_FILENAME = "columns.json"
_ALWAYS = ("ts.npy", "columns.npy")
_FOR_INTEGERS = ("integers.npy",)
_FOR_TEXT = ("text.npy", "text_offsets.npy", "text_bytes.npy")


@dataclass(frozen=True)
class NpySamples:
    """One sampling run's arrays."""

    #: ``uint64`` nanoseconds since the Unix epoch, one per row.
    ts: Any
    #: ``float64`` matrix of the number and integer columns, one row per sample,
    #: ``NaN`` where blank. Integers above 2**53 are rounded; :meth:`column` has
    #: them exact.
    values: Any
    #: The name of each column of ``values``.
    columns: list[str]
    #: Every column's ``(name, type)`` in the CSV's order. A type is
    #: ``"number"``, ``"integer"`` or ``"text"``.
    schema: list[tuple[str, str]]
    _integers: Any
    _text: Any
    _strings: tuple[Any, Any] | None

    def column(self, name: str) -> Any:
        """One column's exact values.

        A number column is ``float64`` with ``NaN`` where blank. An integer
        column is a masked ``int64`` array, masked where blank. A text column is
        an object array of ``str``, ``None`` where blank.
        """
        matches = [i for i, (other, _) in enumerate(self.schema) if other == name]
        if len(matches) != 1:
            problem = "no column is" if not matches else f"{len(matches)} columns are"
            raise KeyError(f"{problem} named {name!r}")
        return next(array for i, array in enumerate(self.arrays()) if i == matches[0])

    def arrays(self) -> Iterator[Any]:
        """Every column in ``schema`` order, each as :meth:`column` returns it."""
        import numpy as np

        strings = self._decode_strings()
        used = {"values": 0, "integer": 0, "text": 0}
        for _, kind in self.schema:
            if kind == "text":
                # Index -1, a blank, picks the None at the end.
                yield strings[self._text[:, used["text"]]]
                used["text"] += 1
                continue
            values = self.values[:, used["values"]]
            used["values"] += 1
            if kind == "integer":
                yield np.ma.masked_array(self._integers[:, used["integer"]], mask=np.isnan(values))
                used["integer"] += 1
            else:
                yield values

    def _decode_strings(self) -> Any:
        import numpy as np

        if self._strings is None:
            return None
        offsets, encoded = self._strings
        data, ends = encoded.tobytes(), offsets.tolist()
        strings = np.empty(len(ends), dtype=object)
        strings[:-1] = [data[start:end].decode("utf-8") for start, end in zip(ends, ends[1:])]
        return strings


def load_npy_samples(output_path: str | Path, *, mmap: bool = False) -> NpySamples:
    """Load a run sampled with ``output_format="npy"``.

    ``mmap=True`` maps the arrays read-only instead of reading them into memory.
    """
    import numpy as np

    path = Path(output_path)
    # Read first: without it the arrays are missing or half replaced.
    schema = _read_schema(path)

    def load(name: str) -> Any:
        return np.load(path / name, mmap_mode="r" if mmap else None)

    names = [name for name, kind in schema if kind != "text"]
    kinds = [kind for _, kind in schema]
    ts, values = map(load, _ALWAYS)
    integers = load(*_FOR_INTEGERS) if "integer" in kinds else None
    text, strings = None, None
    if "text" in kinds:
        text, offsets, encoded = map(load, _FOR_TEXT)
        strings = (offsets, encoded)
    for array, width in (
        (values, len(names)),
        (integers, kinds.count("integer")),
        (text, kinds.count("text")),
    ):
        if array is not None and array.shape != (len(ts), width):
            raise ValueError(
                f"{path} does not hold one sampling run: {len(ts)} timestamps and "
                f"{width} columns for an array of shape {array.shape}"
            )
    return NpySamples(ts, values, names, schema, integers, text, strings)


def _read_schema(path: Path) -> list[tuple[str, str]]:
    columns = json.loads((path / COLUMNS_FILENAME).read_text(encoding="utf-8"))
    return [(column["name"], column["type"]) for column in columns]


def is_complete_npy_output(path: Path) -> bool:
    try:
        kinds = {kind for _, kind in _read_schema(path)}
    except (OSError, ValueError, KeyError, TypeError):
        return False
    names = [*_ALWAYS]
    names += _FOR_INTEGERS if "integer" in kinds else ()
    names += _FOR_TEXT if "text" in kinds else ()
    return all((path / name).is_file() for name in names)


def publish_npy_output(staged: Path, output_path: Path) -> None:
    """Move a finished run's files into ``output_path``, replacing an older run's.

    A directory cannot replace a non-empty one, so the files move one by one,
    with columns.json gone until the arrays it describes are in place.
    """
    output_path.mkdir(exist_ok=True)
    for name in (COLUMNS_FILENAME, *_ALWAYS, *_FOR_INTEGERS, *_FOR_TEXT):
        (output_path / name).unlink(missing_ok=True)
    for file in sorted(staged.iterdir(), key=lambda file: file.name == COLUMNS_FILENAME):
        file.replace(output_path / file.name)
