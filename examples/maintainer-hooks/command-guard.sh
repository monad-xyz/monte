#!/usr/bin/env bash
# Claude Code PreToolUse Bash guard for mechanical repository rules in AGENTS.md:
#   - Blocks running `vitepress dev` directly (broken CommonJS fastdom bundle);
#     points to `./apps/docs/scripts/preview.sh` instead.
set -euo pipefail

input="$(cat)"
command_str="$(python3 -I -c '
import json, sys
try:
    data = json.load(sys.stdin)
    print(data.get("tool_input", {}).get("command", ""))
except Exception:
    pass
' <<<"$input")"

if grep -qE '(^|[[:space:]&|;])(npx[[:space:]]+)?vitepress[[:space:]]+dev([[:space:]]|$)' <<<"$command_str"; then
    cat >&2 <<'EOF'
Blocked: do not run `vitepress dev` directly (vitepress-plugin-mermaid leaves CommonJS fastdom unbundled, causing a blank white screen).
Use `./apps/docs/scripts/preview.sh` (or `npm --prefix apps/docs run preview`) instead.
EOF
    exit 2
fi
