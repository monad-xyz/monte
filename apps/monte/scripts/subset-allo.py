"""Cuts the Allo faces down to what the console sets.

The package ships the variable face with every script it covers and its
roundness axis, which monte never moves: 950 KB. This keeps Latin,
punctuation, arrows and symbols, pins roundness at its default and keeps
every OpenType feature (ss01, ss03, tnum...), for about 250 KB.

    pip install fonttools brotli
    python3 scripts/subset-allo.py
"""

from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "node_modules/allo-font/fonts/webfonts"
OUT = ROOT / "src/ds/fonts"

UNICODES = [
    *range(0x20, 0x7F),  # Basic Latin
    *range(0xA0, 0x180),  # Latin-1 and Latin Extended-A
    0x394, 0x3BC,  # Δ, μ
    *range(0x2000, 0x2070),  # General punctuation
    *range(0x20A0, 0x20C1),  # Currency
    *range(0x2190, 0x2400),  # Arrows, maths, technical
    *range(0x25A0, 0x2600),  # Geometric shapes
]


def cut(source: str, target: str, pin_roundness: bool) -> None:
    options = subset.Options()
    options.layout_features = ["*"]
    options.name_IDs = ["*"]
    options.name_languages = ["*"]
    options.notdef_outline = True
    font = TTFont(SOURCE / source, lazy=False)
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=UNICODES)
    subsetter.subset(font)
    if pin_roundness:
        font = instancer.instantiateVariableFont(font, {"ROND": 50})
    font.flavor = "woff2"
    font.save(OUT / target)


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    cut("AlloVariable.woff2", "AlloVariable-latin.woff2", pin_roundness=True)
    cut("Allo-Oblique.woff2", "Allo-Oblique-latin.woff2", pin_roundness=False)
