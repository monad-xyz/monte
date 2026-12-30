"""Require a revision-specific review label for fork changes to agent inputs."""

from __future__ import annotations

import json
import os
from pathlib import PurePosixPath
import re
import sys
from urllib.request import Request, urlopen


AGENT_DIRS = frozenset(
    {
        ".agents",
        ".claude",
        ".codex",
        ".continue",
        ".cursor",
        ".devcontainer",
        ".opencode",
        ".windsurf",
        "skills",
    }
)
AGENT_FILES = frozenset(
    {"AGENTS.md", "CLAUDE.md", "GEMINI.md", ".mcp.json", ".cursorrules"}
)
GITHUB_AGENT_DIRS = frozenset(
    {"actions", "agents", "instructions", "prompts", "workflows"}
)
TRUSTED_GUARD = "scripts/check_agent_settings.py"


def requires_review(filename: str) -> bool:
    """Match instructions, executable settings, and the workflow guard itself."""
    parts = PurePosixPath(filename).parts
    if not parts:
        return False
    if filename == TRUSTED_GUARD:
        return True
    if parts[-1] in AGENT_FILES or any(part in AGENT_DIRS for part in parts):
        return True
    if parts[:2] == ("examples", "maintainer-hooks"):
        return True
    return parts[0] == ".github" and len(parts) > 1 and (
        parts[1] in GITHUB_AGENT_DIRS or parts[1] == "copilot-instructions.md"
    )


def protected_files(pr: dict, filenames: list[str], repository: str, head_sha: str) -> list[str]:
    """Return changed protected files, or fail if the event refers to an old head."""
    if pr["head"]["sha"] != head_sha:
        raise ValueError("pull request head changed while the review check ran")
    head_repo = pr["head"]["repo"]
    if not head_repo or not head_repo.get("full_name"):
        raise ValueError("pull request head repository is unavailable")
    if head_repo["full_name"] == repository:
        return []
    return sorted({filename for filename in filenames if requires_review(filename)})


def request_json(url: str, token: str) -> object:
    request = Request(
        url,
        headers={
            "Accept": "application/vnd.github+json",
            "Authorization": f"Bearer {token}",
            "X-GitHub-Api-Version": "2022-11-28",
        },
    )
    with urlopen(request, timeout=30) as response:
        return json.load(response)


def changed_files(repository: str, number: int, count: int, token: str) -> list[str]:
    """Read every changed path, including a renamed file's old path."""
    if count > 3000:
        raise ValueError("pull request exceeds GitHub's 3,000-file listing limit")
    filenames = []
    seen = 0
    for page in range(1, 32):
        items = request_json(
            f"https://api.github.com/repos/{repository}/pulls/{number}/files"
            f"?per_page=100&page={page}",
            token,
        )
        if not isinstance(items, list):
            raise ValueError("unexpected pull request file response")
        seen += len(items)
        for item in items:
            filenames.append(item["filename"])
            if "previous_filename" in item:
                filenames.append(item["previous_filename"])
        if len(items) < 100:
            if seen != count:
                raise ValueError("pull request file listing changed or was truncated")
            return filenames
    raise ValueError("pull request file listing is incomplete")


def main() -> int:
    repository = os.environ["GITHUB_REPOSITORY"]
    number = int(os.environ["PR_NUMBER"])
    head_sha = os.environ["HEAD_SHA"]
    token = os.environ["GH_TOKEN"]
    if not re.fullmatch(r"[0-9a-f]{40}", head_sha):
        raise ValueError("invalid pull request head SHA")

    url = f"https://api.github.com/repos/{repository}/pulls/{number}"
    pr = request_json(url, token)
    if not isinstance(pr, dict):
        raise ValueError("unexpected pull request response")
    filenames = changed_files(repository, number, pr["changed_files"], token)
    latest = request_json(url, token)
    if not isinstance(latest, dict) or (
        latest["head"]["sha"] != pr["head"]["sha"]
        or latest["base"]["sha"] != pr["base"]["sha"]
        or latest["base"]["ref"] != pr["base"]["ref"]
        or latest["changed_files"] != pr["changed_files"]
        or {label["name"] for label in latest["labels"]}
        != {label["name"] for label in pr["labels"]}
    ):
        raise ValueError("pull request changed while the review check ran")
    protected = protected_files(pr, filenames, repository, head_sha)
    if not protected:
        print("No fork agent settings or instructions changed.")
        return 0

    labels = {label["name"] for label in pr["labels"]}
    if f"agent-ok-{head_sha}" not in labels:
        print("Review these files in isolation before applying the head-specific label:")
        for filename in protected:
            print(f"  {filename!r}")
        return 1
    print(f"Agent setting changes reviewed at {head_sha}.")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (KeyError, TypeError, ValueError, OSError) as error:
        print(f"Agent settings check failed: {error}", file=sys.stderr)
        sys.exit(1)
