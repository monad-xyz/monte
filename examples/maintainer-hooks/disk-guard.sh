#!/usr/bin/env bash
# Warns Claude Code when the disk holding the repo runs low, and refuses
# Rust builds before they can fill it: a clean debug build adds several GB
# in one command, so a warning after the fact comes too late.
#
#   disk-guard.sh pre    PreToolUse on Bash: deny cargo builds below BLOCK_GB
#   disk-guard.sh warn   PostToolUse / UserPromptSubmit: add a warning below WARN_GB
#
# A command containing DISK_GUARD_OK=1 is let through, for when space
# cannot be freed and the build is still worth trying.
set -u

mode="${1:-warn}"
event="${2:-PostToolUse}"
block_gb="${DISK_GUARD_BLOCK_GB:-15}"
warn_gb="${DISK_GUARD_WARN_GB:-25}"
root="${CLAUDE_PROJECT_DIR:-$(pwd)}"

input="$(cat)"
avail_kb="$(df -Pk "$root" 2>/dev/null | awk 'NR == 2 { print $4 }')"
[ -n "$avail_kb" ] || exit 0
avail_gb=$((avail_kb / 1024 / 1024))

# Sizes of the parts of target/ that are safe to delete, to say what freeing
# space would buy.
reclaimable() {
  local out="" path size
  for path in target/release target/debug/incremental target/debug; do
    if [ -d "$root/$path" ]; then
      size="$(du -sh "$root/$path" 2>/dev/null | cut -f1)"
      out="$out $path=$size"
    fi
  done
  echo "${out# }"
}

json_string() {
  # Escape for a JSON string value (backslashes, quotes, newlines).
  printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' | awk '{ printf "%s\\n", $0 }' | sed 's/\\n$//'
}

case "$mode" in
  pre)
    # Match only tool_input.command, not the description or other payload
    # fields. The pattern is a JSON string, escaped quotes included; no other
    # field of a Bash PreToolUse payload is named "command".
    cmd="$(printf '%s' "$input" | grep -oE '"command"[[:space:]]*:[[:space:]]*"([^"\\]|\\.)*"' | head -n1)"
    printf '%s' "$cmd" | grep -Eq '(^|[^[:alnum:]_-])cargo[[:space:]]+(\+[[:alnum:].-]+[[:space:]]+)?(build|b|test|t|run|r|check|c|clippy|bench|doc|install|nextest)([^[:alnum:]_-]|$)' || exit 0
    printf '%s' "$cmd" | grep -q 'DISK_GUARD_OK=1' && exit 0
    [ "$avail_gb" -lt "$block_gb" ] || exit 0
    reason="Disk guard: only ${avail_gb} GB free on the repo's disk (threshold ${block_gb} GB). A Rust build can add several GB at once and fill it. Free space first: reclaimable now: $(reclaimable). Delete what is not needed (e.g. rm -rf target/release target/debug/incremental, or cargo clean), then retry. If space cannot be freed and the build must run anyway, prefix the command with DISK_GUARD_OK=1."
    printf '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"%s"}}\n' "$(json_string "$reason")"
    ;;
  warn)
    [ "$avail_gb" -lt "$warn_gb" ] || exit 0
    msg="Disk guard: only ${avail_gb} GB free on the repo's disk. Rust builds refuse to start below ${block_gb} GB. Reclaimable: $(reclaimable)."
    printf '{"hookSpecificOutput":{"hookEventName":"%s","additionalContext":"%s"}}\n' "$event" "$(json_string "$msg")"
    ;;
esac
exit 0
