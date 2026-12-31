# Extension Repo Template

This folder is a minimal **extension repo** template (standalone Cargo crate +
Python package) showing how to define private Signals, fitting scripts, and
strategy builders without pushing them back to the upstream `monte` repository.

See [`docs/core-workflow/extension-repo.md`](../../docs/core-workflow/extension-repo.md)
for the full guide, including local research runs and production deployment.

## Layout

- `Cargo.toml` — standalone Cargo workspace depending on `monte`'s crates by path.
- `build.rs` — stamps `EXTENSION_GIT_COMMIT` so the binaries log both Monte's
  commit and this extension repo's commit at startup.
- `src/lib.rs` — implements `SpreadBps`, exports `EXTENSION_BUILD_INFO`, and
  builds a `SignalRegistry` with `SignalRegistry::with_builtins()` plus your
  private Signals.
- `src/bin/signal_sampling.rs`, `src/bin/strategy_simulation.rs`,
  `src/bin/monte_bot.rs` — thin wrappers calling Monte's
  `run_cli_with_extension` entrypoints with your `SignalRegistry` and
  `EXTENSION_BUILD_INFO`.
- `python/my_signals.py` — registers `SpreadBps` with `@register_signal_type`
  so Python specs can build and deserialize it.

## Quick Test

```sh
cargo build --manifest-path examples/extension-repo/Cargo.toml --bins

MONTE_CARGO_MANIFEST_PATH=examples/extension-repo/Cargo.toml \
MONTE_SIGNAL_MODULES=my_signals \
PYTHONPATH=src:examples/extension-repo/python \
python3 -c '
from my_signals import SpreadBps
from monte.signals import deserialize_signal
s = SpreadBps("BINANCE.BTCUSDT")
assert deserialize_signal(s.id, [item.to_json() for item in s.closure()]) == s
print("OK:", s.id)
'
```
