#!/bin/sh
# Start the venue for one trial. /rb is the host's rocket-emoji-bench directory:
# data/ holds every recording, and runs/<trial>/market_data is what the agent's
# container mounts. Both sit in one mount so the venue can hard-link a segment
# into the agent's view when it ends.
set -eu
run="/rb/runs/${RB_RUN_NAME:?}"
mkdir -p "$run/venue" "$run/workspace" "$run/market_data"
cp /opt/venue/task.json "$run/workspace/task.json"
chown -R 1000:1000 "$run"
exec setpriv --reuid 1000 --regid 1000 --clear-groups env HOME=/tmp \
    python /opt/venue/venue.py \
    --task "$run/workspace/task.json" \
    --run-dir "$run/venue" \
    --data-root /rb/data \
    --agent-data-root "$run/market_data" \
    --bin-dir /opt/monte/target/release \
    --signals-crate /workspace/signals \
    --host 0.0.0.0 --port 8900
