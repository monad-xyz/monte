"""Command line of `monte paper`."""

from __future__ import annotations

import argparse
from pathlib import Path
import signal
import webbrowser

from monte.paper.binaries import monte_binaries, nats_server
from monte.paper.server import PaperServer
from monte.paper.sources import configured_sources
from monte.paper.session import BINARIES, PaperSession

REPO_ROOT = Path(__file__).resolve().parents[3]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="monte paper",
        description="Run a strategy on live prices with simulated orders. Needs no keys and never trades.",
    )
    parser.add_argument("--port", type=int, default=8788, help="Port of the web page (default: 8788).")
    parser.add_argument(
        "--data-dir",
        type=Path,
        default=Path.home() / "monte-paper",
        help="Where to keep the strategy, recorded prices, and logs (default: ~/monte-paper).",
    )
    parser.add_argument("--no-browser", action="store_true", help="Do not open the page.")
    parser.add_argument("--build", action="store_true", help="Compile this checkout instead of using a release.")
    args = parser.parse_args(argv)

    binaries = monte_binaries(REPO_ROOT, BINARIES, build=args.build)
    session = PaperSession(args.data_dir.expanduser().resolve(), binaries, nats_server(),
                           configured=configured_sources(binaries["recorder"]))
    try:
        server = PaperServer(args.port, session)
    except OSError as error:
        raise SystemExit(f"Cannot use port {args.port}: {error.strerror}. Pick another with --port.") from error

    # So `kill` stops the child processes too, as Ctrl-C does. SIGINT is set as
    # well because a shell starts background jobs with it ignored.
    for signum in (signal.SIGINT, signal.SIGTERM):
        signal.signal(signum, signal.default_int_handler)
    try:
        session.open()
        url = f"http://127.0.0.1:{server.server_port}"
        print(f"\nmonte paper is running at {url}\nOrders are simulated. Press Ctrl-C to stop.", flush=True)
        if not args.no_browser:
            webbrowser.open(url)
        server.serve_forever()
    except KeyboardInterrupt:
        print("\nStopping...", flush=True)
    finally:
        signal.signal(signal.SIGINT, signal.SIG_IGN)
        session.close()
        server.server_close()
    return 0
