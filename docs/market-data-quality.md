# Offline market data quality

Stage once before fitting, Signal Sampling or Strategy Simulation. Either
prepare files yourself or use the [archive staging call](#stage-from-object-storage).
The offline quality check never fetches,
writes to a recording, or changes ordinary replay. Use a private output directory
with a single writer. Reports contain local paths and reader errors.

## Stage a dataset

List **every** instrument in the union of the consuming configs, including
leaders, macro inputs, targets and mark feeds. Use the actual replay
`[start_ns, end_ns)` in Unix nanoseconds, starting at initialization **including
warmup**. By default both consumers initialize ten seconds before evaluation.
Include any extra receive lookahead used by Strategy Simulation at the end.
Split at scheduled session closures and stage each open session
separately. The tool does not infer schedules or dependencies from strategies.

Each path under a feed names a partition relative to its archive root, down to
but excluding `YYYY/MM/DD`. For archives split into snapshot and incremental
partitions, give `primary` a list of both paths. Use default replay channels. Give comparable feeds
on different venues the same optional `asset` label. This minimal
`dataset.json` runs on the checked-in synthetic archive. It starts at the
first book snapshot after the macro recording begins.

```json
{
  "primary": "tests/fixtures/market_data",
  "colo": "tok",
  "start_ns": 1795467552000000000,
  "end_ns": 1795467630000000000,
  "feeds": {
    "EXT_SYNTH.MONUSDC": {"primary": "external/ext_synth/monusdc/default", "asset": "MON"},
    "EXT_SYNTH.MACRO": {"primary": "external/ext_synth/macro/default", "scalar": true}
  }
}
```

```sh
cargo build --release --bin market_data_quality
export PYTHONPATH=src
python3 -m monte.market_data.quality dataset.json stage --strict --binary target/release/market_data_quality
python3 -m monte.market_data.quality dataset.json stage --verify
```

Python 3.10+ and a filesystem supporting symlinks are required. Strict mode
exits nonzero on unresolved failures. Diagnostic mode also prints failures and
writes `report.json`, but only passing datasets get `approved.json`. Warnings
remain visible in the approval. Reader failures cover the whole attempted
range when replay cannot localize them. All issue times include nanosecond UTC
strings. Source spans in the report use Unix nanoseconds.

For local Tardis fallback, add a top-level `"fallback": "/path/to/trds"`
and a feed entry such as

```json
"BINANCE.BTCUSDT": {
  "asset": "BTC",
  "primary": "binance/spot/events/BTCUSDT",
  "fallback": "tardis/binance/events/BTCUSDT"
}
```

### One source per feed

Each instrument uses one archive for the full requested interval. The check
starts with the primary and keeps it on warnings. Every primary is checked
for missing segments, even when packet silence stays below `gap_ns`.
The catalog tolerates up to five seconds between segments and less than
one second at either edge of the requested interval. If a primary fails
without a configured alternate, the dataset is rejected. Otherwise the
check tries that feed's local Tardis archive from initialization through
the end. The alternate must be same-colo (zero shift), cover the entire
interval without segment gaps and pass the same replay checks. A file
covering just the outage is insufficient. Other healthy feeds stay on
their primaries.

Each candidate replays in isolation. A feed that fails on its own evidence
cannot corroborate a freeze elsewhere. After a switch the check reevaluates
cross-venue evidence, so a restored leader can reveal a freeze on another
feed. Each feed can switch at most once. A freeze seen in both archives may
indicate a venue halt or a common upstream fault and remains unresolved.

`report.json` records the selected archive in `sources` and the original
failures in `before_repair`. The approved file view links only the chosen
partitions under one root. Tardis partitions use Monte's direct
`tardis/<exchange>/events/...` layout, with original receive timestamps.
The verified environment explicitly clears `MARKET_DATA_FALLBACK_ROOT`.
Keep that setting for both consumers. Their replay provenance labels the
single input root as primary even for a Tardis feed, so use the quality
report for the original archive identity. Version 6 requires restaging older
approvals. Rebuild the Rust scanner when updating Python. An absent or
mismatched detector version stops staging before observations are cached.

## Stage from object storage

For example, use this dataset shape with **private, writable** local download
directories. The remote is an rclone prefix containing the colo trees. The
fallback path supplies the Tardis exchange and symbol for backfill. Only
opted-in feeds can request an alternate.

```json
{
  "primary": "./downloads/tok",
  "fallback": "./downloads/trds",
  "colo": "tok",
  "start_ns": 1796965200000000000,
  "end_ns": 1796966100000000000,
  "feeds": {
    "BINANCE.BTCUSDT": {
      "primary": "binance/spot/events/BTCUSDT",
      "fallback": "tardis/binance/events/BTCUSDT"
    }
  }
}
```

```python
import json, os
from pathlib import Path
from monte.market_data.staging import stage_dataset
from monte.market_data.quality import verify

dataset = json.loads(Path("dataset.json").read_text())
report = stage_dataset(
    dataset, "stage", remote=os.environ["MARKET_DATA_RCLONE_REMOTE"],
    binary="target/release/market_data_quality",
    backfill_upload=True,
)
if not report["approved"]:
    raise RuntimeError(report["status"], report["requests"])
env = os.environ | verify(dataset, "stage")
```

The equivalent CLI exits nonzero unless approved.

```sh
PYTHONPATH=src python3 -m monte.market_data.staging dataset.json stage \
  --remote "$MARKET_DATA_RCLONE_REMOTE" --binary target/release/market_data_quality \
  --backfill-upload
```

1. Fetch primary partitions with Monte's archive planner, then audit.
   Each download batch stays in a temporary directory until sync verifies
   the checksums supplied by its manifest. A failed batch never becomes
   visible to replay.
2. For failed feeds only, fetch the full requested interval from `trds` and
   check what remains uncovered. On a cold run, check existing local
   replacements against available manifests before selecting them. Both
   fetches include 901 seconds before initialization for replay seeds.
   Only gaps inside the requested window trigger backfill. Healthy feeds
   require no Tardis downloads.
3. By default the remote is read-only. With `backfill_upload=True` or
   `--backfill-upload`, run the existing [Tardis backfill](venues/market-data/tardis.md#populate-trds)
   for missing ranges only. This requires Tardis access and archive write
   permissions. Set credentials in the environment. Run from the Monte repo
   or pass `binary_dir` / `--binary-dir` containing `tardis_backfill`.
4. Publish only newly generated segments and merge their daily manifests,
   retaining existing entries. The writer checks instrument and coverage
   before upload. Publication archives the recording even if its market
   subsequently fails the quality audit. Use a single publisher per partition.
   A manifest change detected before publication aborts the run. The check
   and remote write are not atomic.
5. Audit complete replacements and repeat for any newly implicated peers.
   Network, credential, writer and scanner process errors stop staging.
   Retry with the same spec and output directory. Keep `stage/pending`
   intact after an interrupted upload. It uses hard links to preserve the
   original Avro bytes for immutable retries until publication succeeds.
   Only consume a successful, verified approval.

### Audit states

| `report.json` status | Meaning |
| --- | --- |
| `approved` | The selected inputs passed. Use `verify` before replay. |
| `needs_fallback` | Failed primary feeds have incomplete local Tardis coverage. |
| `rejected` | A failure has no configured replacement or a complete replacement failed. |

The offline CLI also produces these states. Each item in `requests` includes
`instrument`, `colo`, full `start_ns` and `end_ns`, `reason`, and the currently
`missing` intervals. All ranges are half-open. An unresolved terminal failure
takes precedence over pending requests. No approval is issued for either
failure state. Repeated checks reuse per-feed observations under
`stage/observations` while recalculating peer evidence and decisions. A valid
cached approval skips remote I/O. Use a fresh download and staging directory
to refresh from a changed remote snapshot.

## Reuse in a sweep

```python
import json, os, subprocess
from pathlib import Path
from monte.market_data.quality import stage, verify

dataset = json.loads(Path("dataset.json").read_text())
result = stage(dataset, "stage", binary="target/release/market_data_quality")
if not result["approved"]:
    raise RuntimeError("See stage/report.json")
env = os.environ | verify(dataset, "stage")
root = env["MARKET_DATA_ROOT"]
subprocess.run(["target/release/signal_sampling", "--spec", "sampling.json",
                "--market-data-root", root, "--output-path", "samples.csv"], env=env, check=True)
simulation = json.loads(Path("simulation.json").read_text())
simulation["market_data_root"] = root
Path("simulation.staged.json").write_text(json.dumps(simulation))
subprocess.run(["target/release/strategy_simulation", "--config", "simulation.staged.json"],
               env=env, check=True)
```

Use matching feed selections and the same replay window in both configs.
Include any required size rules if removing an entire primary recording
would remove its metadata. Sample mark feeds through that same view. For
markouts use the instrument's `Microprice` with `exclude_own_orders: true`.
For debugging, pass the original root and unset fallback in a separate process.

Use the same Monte build and immutable local inputs throughout the sweep.
The key includes detector version, thresholds, range, feed and fallback choices,
and SHA-256 hashes of audited segments and sidecars including snapshot
lookback. Repeating stage or calling verify checks inventory, file identity,
size, modification and change times and the staged links. Use
`verify(dataset, "stage", rehash=True)` to reread bytes on untrusted storage.
This is a local cache, not a signed attestation. Keep previous view directories
until all their readers finish. Bump the detector version when changing
observation or policy semantics.

## Evidence and limits

- Default `gap_ns` is 60 seconds. Longer silences including edges, no packets,
  time reversal, replay errors and invalid packet-final books fail. The
  last timestamped book update in packet order must be within this limit
  of receipt in either direction. A stale snapshot or quote change remains
  flagged on each side until a new snapshot or a book update confirms
  or replaces that quote. A deeper update alone cannot clear it. For a seed
  carried into the interval, check its validity and clock against
  initialization until recovery.
  The book must be seeded, two-sided, positive, finite and uncrossed.
  Scalar-only mode checks arrival of finite scalar values on the feed,
  without key-level checks.
- Default `flat_ns` is 300 seconds. Track both prices and both sizes after
  applying the packet to the standard engine. Repeated snapshots or reconnects
  do not reset a run unless the top changes. This allows quiet periods and
  coarse ticks while catching multi-minute outages. A changing size at a flat
  midpoint counts as progress. Deeper levels alone do not. Trade-only
  packets can invalidate the book. Track changes from snapshots and book
  updates separately for each side so that inferred trade depletion cannot
  count as progress on the next unrelated update. An explicit update at
  the best price counts when it confirms a change from the last reported
  quote, even if the engine already inferred the new quantity from trades.
- An unchanged run fails with at least `trades` (3) prints, or two of three
  indications of activity or staleness. These are at least `peer_moves` (10)
  price changes at least a second apart on one peer, at most one distinct
  book clock observation (venue timestamp or sequence, including missing
  clocks), and a normal rate implying at least 20 top changes during the run
  from at least 20 changes elsewhere in this window. Otherwise it warns.
  A failure means unsuitable for automatic use. Internalized trades, low
  liquidity or missing clocks can mislead this heuristic. A freeze without
  corroboration can remain a warning. Replay can discard raw heartbeats.
- Override positive integer defaults in a top-level or per-feed
  `thresholds` object. For example, use `{"gap_ns": 180000000000}` for a
  sparse macro feed. Calibrate on healthy sessions. Explicit source overrides,
  custom engine seeding policies and non-default channels are outside this
  utility's compatibility scope.
