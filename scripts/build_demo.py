"""Build the static interactive Signal Viewer demo in `demo/signal-viewer/`.

Generates `demo/signal-viewer/index.html` and `demo/signal-viewer/trace.json` directly from this
repository's Rust `signal_sampling --trace-json` binary and the real
`strategy_simulation` outputs in `tests/fixtures/simulations/kuru2_monusdc_20261204/`,
focused on a 2.2-second window with multi-venue order books, a fitted valuation
signal tree, and 4 simulated fills (2 buys + 2 sells) on `KURU2.MONUSDC`.

Usage:
    python3 scripts/build_demo.py
    python3 -m http.server 8000 --directory demo/signal-viewer
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys

REPO_ROOT = Path(__file__).resolve().parents[1]
SRC_DIR = REPO_ROOT / "src"
if str(SRC_DIR) not in sys.path:
    sys.path.insert(0, str(SRC_DIR))

from monte.fitting import load_signal
from monte.signal_sampling import SignalSamplingSpec
from monte.signal_sampling.sampling import _sampling_env
from monte.signal_sampling.signal_viewer._builder import (
    _viewer_book_depths,
    _viewer_output_signals,
    build_viewer_trace,
)
from monte.signal_sampling.signal_viewer._html import _viewer_html

MARKET_DATA_ROOT = REPO_ROOT / "tests" / "fixtures" / "market_data"
SIMULATION_DIR = REPO_ROOT / "tests" / "fixtures" / "simulations" / "kuru2_monusdc_20261204"
DEFAULT_OUTPUT_DIR = REPO_ROOT / "demo" / "signal-viewer"

# 2.4-second action-packed slice (7 simulated fills on KURU2.MONUSDC)
# warmed up from the exact simulation start so stateful EMAs match.
INIT_NS = 1_796_396_400_000_000_000
START_NS = 1_796_396_805_800_000_000
END_NS = 1_796_396_808_200_000_000

VIEWER_INSTRUMENTS = [
    "KURU2.MONUSDC",
    "COINBASE.MONUSD",
    "BINANCE.MONUSDTP",
    "BYBIT.MONUSDTP",
    "BYBIT.MONUSDT",
]
TRADED_INSTRUMENTS = ["KURU2.MONUSDC"]
DEMO_TITLE = "monte — Signal Viewer Demo (KURU2.MONUSDC)"

DEMO_BANNER_CSS = """
.demo-banner {
  flex: 0 0 auto;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 8px 14px;
  background: var(--accent-soft);
  border-bottom: 1px solid var(--accent);
  font-size: 12.5px;
  line-height: 1.45;
  color: var(--text);
}
.demo-banner-main {
  min-width: 0;
}
.demo-banner-badge {
  display: inline-block;
  margin-right: 8px;
  padding: 1px 7px;
  border-radius: 999px;
  background: var(--accent);
  color: var(--panel);
  font-weight: 700;
  font-size: 11px;
  letter-spacing: 0.02em;
  vertical-align: 1px;
  white-space: nowrap;
}
.demo-banner code,
.demo-banner kbd {
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  font-size: 11.5px;
  padding: 1px 4px;
  border-radius: 4px;
  background: var(--panel);
  border: 1px solid var(--line);
  color: var(--text);
}
.demo-banner-links {
  display: inline-flex;
  align-items: center;
  gap: 12px;
  flex: 0 0 auto;
  white-space: nowrap;
}
.demo-banner a {
  color: var(--accent);
  text-decoration: none;
  font-weight: 600;
}
.demo-banner a:hover {
  text-decoration: underline;
}
@media (max-width: 1180px) {
  .demo-banner {
    flex-direction: column;
    align-items: flex-start;
    gap: 6px;
  }
}
"""

DEMO_BANNER_HTML = (
    '<div class="demo-banner" role="region" aria-label="Demo overview">\n'
    '  <div class="demo-banner-main">\n'
    '    <span class="demo-banner-badge">DEMO</span>'
    'This is Signal Viewer, a tool to inspect the core building blocks of <code>monte</code> &mdash; '
    'market data, signals, and strategy actions &mdash; working together. '
    'This run is a 2.4s replay of a simulated <code>KURU2.MONUSDC</code> market-making strategy quoting around a '
    'valuation built as a <code>LinearCombination</code> of other signals. '
    'Use <kbd>&larr;</kbd> <kbd>&rarr;</kbd> to step between packets, <kbd>&uarr;</kbd> <kbd>&darr;</kbd> to step '
    'between updates within a packet, and click any signal to expand its dependencies.\n'
    '  </div>\n'
    '  <div class="demo-banner-links">\n'
    '    <a href="/core-workflow/signal-viewer">Signal Viewer Docs</a>\n'
    '    <a href="/">&larr; Docs</a>\n'
    '  </div>\n'
    '</div>\n'
)


DEMO_NAV_HINT_CSS = """
.demo-nav-hint {
  position: fixed;
  inset: 0;
  pointer-events: none;
  z-index: 40;
}
.demo-nav-hint-arrow {
  position: fixed;
  top: 50%;
  transform: translateY(-50%);
  width: clamp(120px, 14vw, 220px);
  height: clamp(120px, 14vw, 220px);
  padding: 0;
  border: 0;
  background: transparent;
  color: var(--accent);
  opacity: 0;
  visibility: hidden;
  pointer-events: none;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  transition: opacity 0.25s ease, transform 0.2s ease, visibility 0.25s ease;
  filter: drop-shadow(0 6px 24px rgba(0, 0, 0, 0.35));
}
:root:not([data-theme="dark"]) .demo-nav-hint-arrow {
  filter: drop-shadow(0 6px 20px rgba(15, 23, 42, 0.18));
}
.demo-nav-hint-arrow.left {
  left: clamp(20px, 4vw, 64px);
}
.demo-nav-hint-arrow.right {
  right: clamp(20px, 4vw, 64px);
}
.demo-nav-hint-arrow svg {
  width: 100%;
  height: 100%;
  display: block;
}
.demo-nav-hint[data-state="right-only"] .demo-nav-hint-arrow.right,
.demo-nav-hint[data-state="both"] .demo-nav-hint-arrow.left,
.demo-nav-hint[data-state="both"] .demo-nav-hint-arrow.right {
  opacity: 0.34;
  visibility: visible;
  pointer-events: auto;
}
:root:not([data-theme="dark"]) .demo-nav-hint[data-state="right-only"] .demo-nav-hint-arrow.right,
:root:not([data-theme="dark"]) .demo-nav-hint[data-state="both"] .demo-nav-hint-arrow.left,
:root:not([data-theme="dark"]) .demo-nav-hint[data-state="both"] .demo-nav-hint-arrow.right {
  opacity: 0.28;
}
.demo-nav-hint[data-state="right-only"] .demo-nav-hint-arrow.right:hover,
.demo-nav-hint[data-state="both"] .demo-nav-hint-arrow.left:hover,
.demo-nav-hint[data-state="both"] .demo-nav-hint-arrow.right:hover {
  opacity: 0.6;
  transform: translateY(-50%) scale(1.05);
}
.demo-nav-hint[data-state="right-only"] .demo-nav-hint-arrow.right svg {
  animation: demo-nav-hint-nudge-right 1.8s ease-in-out infinite;
}
@keyframes demo-nav-hint-nudge-right {
  0%, 100% { transform: translateX(0); }
  50% { transform: translateX(10px); }
}
@media (prefers-reduced-motion: reduce) {
  .demo-nav-hint[data-state="right-only"] .demo-nav-hint-arrow.right svg {
    animation: none;
  }
}
"""

DEMO_NAV_HINT_HTML = (
    '<div class="demo-nav-hint" id="demo-nav-hint" data-state="right-only">\n'
    '  <button class="demo-nav-hint-arrow left" id="demo-nav-hint-left" type="button" '
    'aria-label="Previous packet" title="Previous packet (&larr;)">\n'
    '    <svg viewBox="0 0 120 120" fill="none" aria-hidden="true">'
    '<path d="M102 60H22M58 24L22 60L58 96" stroke="currentColor" stroke-width="14" '
    'stroke-linecap="round" stroke-linejoin="round"/></svg>\n'
    '  </button>\n'
    '  <button class="demo-nav-hint-arrow right" id="demo-nav-hint-right" type="button" '
    'aria-label="Next packet" title="Next packet (&rarr;)">\n'
    '    <svg viewBox="0 0 120 120" fill="none" aria-hidden="true">'
    '<path d="M18 60H98M62 24L98 60L62 96" stroke="currentColor" stroke-width="14" '
    'stroke-linecap="round" stroke-linejoin="round"/></svg>\n'
    '  </button>\n'
    '</div>\n'
)

DEMO_NAV_HINT_JS = """<script>
(() => {
  const hint = document.getElementById("demo-nav-hint");
  if (!hint) return;
  const leftBtn = document.getElementById("demo-nav-hint-left");
  const rightBtn = document.getElementById("demo-nav-hint-right");
  let state = "right-only";

  function setState(nextState) {
    if (state === nextState) return;
    state = nextState;
    hint.dataset.state = state;
    if (state === "done") {
      hint.setAttribute("aria-hidden", "true");
    }
  }

  function onNavigate(dir) {
    if (state === "done") return;
    if (typeof trace === "undefined" || !trace || !trace.frames || !trace.frames.length) return;
    if (state === "right-only") {
      if (dir > 0) setState("both");
    } else if (state === "both") {
      if (dir !== 0) setState("done");
    }
  }

  window.addEventListener("keydown", event => {
    if (event.key === "ArrowRight") {
      onNavigate(1);
    } else if (event.key === "ArrowLeft") {
      onNavigate(-1);
    }
  });

  if (rightBtn) {
    rightBtn.addEventListener("click", () => {
      const nextBtn = document.getElementById("next-eop");
      if (nextBtn) nextBtn.click();
    });
  }
  if (leftBtn) {
    leftBtn.addEventListener("click", () => {
      const prevBtn = document.getElementById("prev-eop");
      if (prevBtn) prevBtn.click();
    });
  }

  const nextEop = document.getElementById("next-eop");
  const prevEop = document.getElementById("prev-eop");
  if (nextEop) nextEop.addEventListener("click", () => onNavigate(1));
  if (prevEop) prevEop.addEventListener("click", () => onNavigate(-1));
})();
</script>
"""


def _with_demo_banner(html_text: str) -> str:
    if "</style>" not in html_text or "<body>\n" not in html_text or "</body>" not in html_text:
        raise RuntimeError("Unexpected Signal Viewer HTML structure when injecting demo banner")
    html_text = html_text.replace("</style>", f"{DEMO_BANNER_CSS}{DEMO_NAV_HINT_CSS}</style>", 1)
    html_text = html_text.replace("<body>\n", f"<body>\n{DEMO_BANNER_HTML}", 1)
    return html_text.replace("</body>", f"{DEMO_NAV_HINT_HTML}{DEMO_NAV_HINT_JS}</body>", 1)


def build_demo(output_dir: Path) -> tuple[Path, Path]:
    output_dir.mkdir(parents=True, exist_ok=True)
    strategy_path = SIMULATION_DIR / "strategy.json"
    valuation = load_signal(strategy_path)
    signals = [valuation]
    output_signals = _viewer_output_signals(signals)

    spec = SignalSamplingSpec(
        signals=signals,
        samplers=[],
        output_signals=output_signals,
        init_ts=INIT_NS,
        start_ts=START_NS,
        end_ts=END_NS,
    )
    spec_payload = spec.to_dict()
    default_book_depth, viewer_book_depths = _viewer_book_depths(
        VIEWER_INSTRUMENTS,
        TRADED_INSTRUMENTS,
        book_depth=None,
        reference_book_depth=5,
        traded_book_depth=10,
    )

    trace_path = output_dir / "trace.json"
    html_path = output_dir / "index.html"
    trace_env = _sampling_env({"MARKET_DATA_ROOT": str(MARKET_DATA_ROOT)})

    build_viewer_trace(
        spec_payload=spec_payload,
        signals=signals,
        viewer_instruments=VIEWER_INSTRUMENTS,
        traded_instruments=TRADED_INSTRUMENTS,
        default_book_depth=default_book_depth,
        viewer_book_depths=viewer_book_depths,
        trace_path=trace_path,
        trace_env=trace_env,
        actions_csv=SIMULATION_DIR / "actions.csv",
        responses_csv=SIMULATION_DIR / "responses.csv",
        fills_csv=SIMULATION_DIR / "fills.csv",
        strategy_source=strategy_path,
    )

    # Compact JSON to keep the static demo fast to load and small in Git.
    trace_data = json.loads(trace_path.read_text(encoding="utf-8"))
    trace_path.write_text(
        json.dumps(trace_data, separators=(",", ":")) + "\n",
        encoding="utf-8",
    )
    html_path.write_text(_with_demo_banner(_viewer_html(DEMO_TITLE)), encoding="utf-8")

    return html_path, trace_path


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Build the static Signal Viewer demo.")
    parser.add_argument(
        "--out",
        type=Path,
        default=DEFAULT_OUTPUT_DIR,
        help="Output directory for index.html and trace.json (default: demo/signal-viewer/).",
    )
    args = parser.parse_args(argv)
    html_path, trace_path = build_demo(args.out)
    print(f"Wrote {html_path} ({html_path.stat().st_size / 1024:.1f} KiB)")
    print(f"Wrote {trace_path} ({trace_path.stat().st_size / 1024:.1f} KiB)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
