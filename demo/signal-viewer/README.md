# Interactive Signal Viewer Demo

A static, browser-based replay of this repository's real **Signal Viewer**, generated directly from the Rust `signal_sampling --trace-json` and `strategy_simulation` binaries.

It replays a 2.4-second window (`2026-12-04T15:06:45.8Z` – `15:06:48.2Z`) of a multi-venue market-making strategy quoting `KURU2.MONUSDC` using signals from `COINBASE.MONUSD`, `BINANCE.MONUSDTP`, `BYBIT.MONUSDTP`, and `BYBIT.MONUSDT` (with `max_depth_bps: 100` on `PriceForNotional` signals), overlaid with real simulated order submits, accepts, cancels, and 7 fills.

## Run Locally

From the repository root:

```sh
python3 -m http.server 8000 --directory demo/signal-viewer
```

Open `http://localhost:8000/`. Use the left/right arrow keys (`←` / `→`) to step between packets, up/down (`↑` / `↓`) to step within a packet, or click anywhere on the timeline.

## Static Hosting

`demo/signal-viewer/` contains only static files (`index.html` and `trace.json`) with relative fetch paths, so it can be deployed directly to Vercel, GitHub Pages, or any static file host without a backend.

## Regenerate

To rebuild `demo/signal-viewer/index.html` and `demo/signal-viewer/trace.json` from the Rust `signal_sampling` binary and simulation fixtures (`tests/fixtures/simulations/kuru2_monusdc_20261204/`):

```sh
python3 scripts/build_demo.py
```

See [Signal Viewer](../../docs/core-workflow/signal-viewer.md) for running Signal Viewer on your own datasets and simulations.
