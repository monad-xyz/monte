# Fixture Data

How to generate checked-in Kuru market-data fixtures for
replay, Signal Viewer, or strategy-simulation tests. Read
[Data Backfill](README.md) first for the shared backfill flow.

## What it writes

`scripts/market_data/fixture.py` takes the requested test window and writes:

- **The seed snapshot:** the last minute book snapshot strictly before the
  requested start.
- **Incremental events** from that seed snapshot through a small post-window
  pad.

Replay warmup comes from the seed checkpoint or replay start block; the full
warmup horizon is not persisted in the fixture.

## Defaults

- **Stored range:** from the seed snapshot minute before `start` through
  `end + 60s`.
- **Segments:** `SEGMENT_SECONDS=900`, so files use 15-minute segments.
- **Warm book required:** needs `--seed-checkpoint` or
  `--replay-start-block`, avoiding cold books.
- **Venues:** `--exchange kuru`.

## Kuru fixture example (retired venue)

```bash
PYTHONPATH=src python3 scripts/market_data/fixture.py plan \
  --exchange kuru \
  --start 2026-06-29T01:00:00Z \
  --end 2026-06-29T01:14:57.083282205Z \
  --market-data-root tests/fixtures/market_data \
  --replay-start-block 84300000 \
  --end-block 84362000 \
  --avro-codec null \
  --skip-catalog
```

- **Generate:** change `plan` to `run`.
- **Warmup:** choose a replay start block or seed checkpoint early enough to
  warm the in-memory book before the seed snapshot is written.
- **Start padding:** writing starts at `seed_snapshot_ns` minus
  `--start-padding-seconds` (default 10), so order-book replay has the
  incremental tail it needs to position the snapshot in the event stream.
- **Output:** the command reports the requested start and end separately from
  the persisted `seed_snapshot_ns`, `WRITE_START_NS`, and `WRITE_END_NS` it
  passes to the recorder.
