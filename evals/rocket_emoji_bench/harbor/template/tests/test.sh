#!/bin/sh
# Score the trial: the venue plays out whatever is left of the session, closes any
# open position at the book, and reports the cash. The reward is that PnL in USD.
mkdir -p /logs/verifier
python3 - <<'PY'
import json
import os
import urllib.request

request = urllib.request.Request(
    os.environ.get("RB_VENUE_URL", "http://127.0.0.1:8900") + "/finalize",
    data=b"{}",
    method="POST",
    headers={"X-Admin-Token": os.environ["RB_ADMIN_TOKEN"], "Content-Type": "application/json"},
)
with urllib.request.urlopen(request, timeout=840) as response:
    result = json.load(response)
with open("/logs/verifier/result.json", "w", encoding="utf-8") as handle:
    json.dump(result, handle, indent=1)
numbers = {key: value for key, value in result.items() if isinstance(value, (int, float))}
with open("/logs/verifier/reward.json", "w", encoding="utf-8") as handle:
    json.dump({"reward": result["pnl_usd"], **numbers}, handle)
print(json.dumps(result, indent=1))
PY
status=$?
cp /workspace/NOTES.md /logs/verifier/NOTES.md 2>/dev/null || true
cp /workspace/strategy.json /logs/verifier/strategy.json 2>/dev/null || true
exit $status
