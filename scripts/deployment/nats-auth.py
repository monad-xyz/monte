#!/usr/bin/env python3
from __future__ import annotations

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SRC = ROOT / "src"
sys.path.insert(0, str(SRC))

from monte.deployment.nats_auth_rollout import main


if __name__ == "__main__":
    raise SystemExit(main())
