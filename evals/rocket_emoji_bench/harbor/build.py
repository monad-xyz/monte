"""Package one rocket-emoji-bench task for Harbor.

    python evals/rocket_emoji_bench/harbor/build.py evals/rocket_emoji_bench/task.json [--live-hours 6]

Builds two local Docker images and writes a Harbor task directory:

- `rocket-emoji-bench-agent:<task>`: Monte at the committed HEAD (source,
  docs, Python package), the release binaries from `target/release`, Monte's
  Rust toolchain, the `rb` client and the workspace, whose `signals/` crate is
  compiled in the image. No market data, nothing of the venue.
- `rocket-emoji-bench-venue:<task>`: the agent image plus the venue.
- `harbor/tasks/<task>/`: `instruction.md`, `task.toml`,
  `environment/docker-compose.yaml`, `tests/test.sh`, `solution/solve.sh`.

Run a trial of it with `harbor run`.
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import sys

HARBOR = Path(__file__).resolve().parent
BENCH = HARBOR.parent
REPO = BENCH.parents[1]
sys.path.insert(0, str(BENCH))

import instruction  # noqa: E402
import taskfile  # noqa: E402

BINARIES = ("strategy_simulation", "signal_sampling", "feed_replay")
# Wall time past the research allowance and the live session, for the agent to finish its notes.
AGENT_GRACE_SECONDS = 900
STAGING = REPO / "target/rocket-emoji-bench-image"


def run(*command: str, **kwargs) -> None:
    print("+", " ".join(command), flush=True)
    subprocess.run(command, check=True, **kwargs)


def stage(task: dict) -> None:
    """Lay out both images' build contexts under `STAGING`."""
    shutil.rmtree(STAGING, ignore_errors=True)
    agent, venue = STAGING / "agent", STAGING / "venue-context"
    monte = agent / "monte"
    monte.mkdir(parents=True)
    # Tracked files at HEAD only: no build output and no untracked file.
    archive = subprocess.run(["git", "-C", str(REPO), "archive", "HEAD"], check=True, capture_output=True).stdout
    subprocess.run(["tar", "-x", "-C", str(monte)], input=archive, check=True)
    # Not this eval: the venue's code, its tasks and past results are not the agent's to read.
    shutil.rmtree(monte / "evals", ignore_errors=True)
    release = monte / "target/release"
    release.mkdir(parents=True)
    for name in BINARIES:
        shutil.copy2(REPO / "target/release" / name, release / name)

    workspace = agent / "workspace"
    shutil.copytree(BENCH / "workspace_template", workspace, ignore=shutil.ignore_patterns("target", "__pycache__"))
    # Monte's own lock file, so the Signals crate builds against the same dependency versions.
    shutil.copy2(monte / "Cargo.lock", workspace / "signals/Cargo.lock")
    (workspace / "task.json").write_text(json.dumps(task, indent=1), encoding="utf-8")
    (workspace / "INSTRUCTIONS.md").write_text(instruction.render(task), encoding="utf-8")
    shutil.copy2(BENCH / "rb", agent / "rb")
    (agent / "rb").chmod(0o755)

    (venue / "venue").mkdir(parents=True)
    for name in ("venue.py", "account.py", "builds.py", "taskfile.py", "book.py"):
        shutil.copy2(BENCH / name, venue / "venue" / name)
    shutil.copy2(HARBOR / "venue_entrypoint.sh", venue / "venue/entrypoint.sh")
    (venue / "venue/task.json").write_text(json.dumps(task, indent=1), encoding="utf-8")


def write_task(task: dict, directory: Path, agent_image: str, venue_image: str) -> None:
    shutil.rmtree(directory, ignore_errors=True)
    shutil.copytree(HARBOR / "template", directory)
    timeout = task["research_seconds"] + round(task["live_hours"] * 3600) + AGENT_GRACE_SECONDS
    replacements = {
        "__TASK_NAME__": task["name"],
        "__AGENT_IMAGE__": agent_image,
        "__VENUE_IMAGE__": venue_image,
        "__AGENT_TIMEOUT__": str(timeout),
        # Lets the verifier, and not the agent, end and score the session.
        "__ADMIN_TOKEN__": secrets.token_hex(16),
    }
    for path in (directory / "task.toml", directory / "environment/docker-compose.yaml"):
        text = path.read_text(encoding="utf-8")
        for old, new in replacements.items():
            text = text.replace(old, new)
        path.write_text(text, encoding="utf-8")
    (directory / "instruction.md").write_text(instruction.render(task), encoding="utf-8")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("task", type=Path)
    parser.add_argument(
        "--live-hours", type=float, help="a live session of this length, not the task's own; the name gains e.g. -6h"
    )
    args = parser.parse_args()

    task = taskfile.load(args.task, args.live_hours)
    name = task["name"].lower()
    agent_image = f"rocket-emoji-bench-agent:{name}"
    venue_image = f"rocket-emoji-bench-venue:{name}"

    stage(task)
    toolchain = re.search(r'channel = "([^"]+)"', (REPO / "rust-toolchain.toml").read_text(encoding="utf-8")).group(1)
    dockerfile = STAGING / "Dockerfile.agent"
    dockerfile.write_text(
        (HARBOR / "Dockerfile.agent").read_text(encoding="utf-8").replace("__RUST_VERSION__", toolchain),
        encoding="utf-8",
    )
    run("docker", "build", "-f", str(dockerfile), "-t", agent_image, str(STAGING / "agent"))
    run(
        "docker", "build", "-f", str(HARBOR / "Dockerfile.venue"), "--build-arg", f"AGENT_IMAGE={agent_image}",
        "-t", venue_image, str(STAGING / "venue-context"),
    )
    task_dir = HARBOR / "tasks" / name
    write_task(task, task_dir, agent_image, venue_image)
    print(f"task: {task_dir}\nimages: {agent_image}, {venue_image}")


if __name__ == "__main__":
    main()
