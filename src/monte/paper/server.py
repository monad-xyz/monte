"""The local web server behind the `monte paper` page."""

from __future__ import annotations

from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
from typing import Any
from urllib.parse import parse_qs, urlsplit

from monte.paper.catalog import editor_catalog
from monte.paper.session import STARTER_PATH, STREAMS, PaperSession, trading_rules

PAGE_PATH = Path(__file__).with_name("page.html")
MAX_BODY_BYTES = 5_000_000


class PaperServer(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, port: int, session: PaperSession) -> None:
        super().__init__(("127.0.0.1", port), PaperHandler)
        self.session = session
        session.allow_paper_origin(self.server_port)

    @property
    def hosts(self) -> set[str]:
        return {f"127.0.0.1:{self.server_port}", f"localhost:{self.server_port}"}


class PaperHandler(BaseHTTPRequestHandler):
    server: PaperServer

    def do_GET(self) -> None:
        if not self._is_local():
            return
        session = self.server.session
        url = urlsplit(self.path)
        path = url.path
        if path == "/":
            self._send(HTTPStatus.OK, PAGE_PATH.read_bytes(), "text/html; charset=utf-8")
        elif path in ("/blocks.js", "/block_controls.js", "/blocks.css", "/watch.js", "/watch.css", "/sources.js", "/sources.css"):
            mime = "text/javascript" if path.endswith(".js") else "text/css"
            self._send(HTTPStatus.OK, PAGE_PATH.with_name(path[1:]).read_bytes(), mime + "; charset=utf-8")
        elif path == "/api/setup":
            self._json({
                "viewer_url": session.viewer_url,
                "markets": list(STREAMS),
                "catalog": editor_catalog(),
                "strategy": session.strategy_text(),
                "strategies": session.strategies(),
                "starter": STARTER_PATH.read_text(encoding="utf-8"),
                "data_dir": str(session.data_dir),
            })
        elif path == "/api/sources":
            self._json(session.source_status())
        elif path == "/api/watchlists":
            self._json(session.watchlists)
        elif path == "/api/markets":
            listing = session.directory.snapshot()
            rules = trading_rules(session.directory.streams(available_only=True))
            listing["trading"] = {
                name: dict(step=rule.step, minimum=rule.minimum, notional=rule.notional)
                for name, rule in rules.items()
            }
            self._json(listing)
        elif path == "/api/status":
            self._json(session.status(parse_qs(url.query).get("run", [""])[0]))
        elif path == "/api/orders":
            after = parse_qs(url.query).get("after", ["0"])[0]
            self._json(session.orders(int(after) if after.isdecimal() else 0))
        else:
            self._json({"error": "not found"}, HTTPStatus.NOT_FOUND)

    def do_POST(self) -> None:
        if not self._is_local():
            return
        # Browsers send a custom header cross-site only after a preflight, which
        # this server never grants, so other sites cannot control the strategy.
        if self.headers.get("X-Monte-Paper") != "1":
            self._json({"error": "missing X-Monte-Paper header"}, HTTPStatus.FORBIDDEN)
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            length = -1
        if not 0 <= length <= MAX_BODY_BYTES:
            self.close_connection = True
            self._json({"error": "the strategy is too large"}, HTTPStatus.REQUEST_ENTITY_TOO_LARGE)
            return
        text = self.rfile.read(length).decode("utf-8", errors="replace")
        session = self.server.session
        url = urlsplit(self.path)
        name = parse_qs(url.query).get("name", [""])[0]
        if url.path == "/api/sources":
            try:
                session.update_source(text)
            except ValueError as error:
                self._json({"error": str(error)}, HTTPStatus.BAD_REQUEST)
            except OSError:
                self._json({"error": "Cannot update local data sources."}, HTTPStatus.INTERNAL_SERVER_ERROR)
            else:
                self._json(session.source_status())
            return
        actions = {
            "/api/watchlists": lambda: session.update_watchlists(text),
            "/api/register-market": lambda: session.directory.register(text),
            "/api/refresh-markets": lambda: session.directory.refresh(),
            "/api/validate": lambda: session.validate(text),
            "/api/rename": lambda: session.rename_strategy(name, text),
            "/api/create": lambda: session.save_strategy(name, text, create=True),
            "/api/save": lambda: session.save_strategy(name, text, create=False),
            "/api/start": lambda: session.start(text),
            "/api/stop": session.stop,
            "/api/reset": session.reset,
        }
        action = actions.get(url.path)
        if action is None:
            self._json({"error": "not found"}, HTTPStatus.NOT_FOUND)
            return
        try:
            result = action()
        except ValueError as error:
            self._json({"error": str(error)}, HTTPStatus.BAD_REQUEST)
        except OSError as error:
            self._json({"error": str(error)}, HTTPStatus.INTERNAL_SERVER_ERROR)
        else:
            payload = {"ok": True}
            if isinstance(result, str) and result != text:
                payload["strategy"] = result
            self._json(payload)

    def _is_local(self) -> bool:
        """Refuse other names for this address, which DNS rebinding relies on."""
        host, origin = self.headers.get("Host", ""), self.headers.get("Origin")
        if host in self.server.hosts and (origin is None or origin == f"http://{host}"):
            return True
        self.close_connection = True
        self._json({"error": "forbidden"}, HTTPStatus.FORBIDDEN)
        return False

    def _json(self, payload: dict[str, Any], status: HTTPStatus = HTTPStatus.OK) -> None:
        self._send(status, json.dumps(payload).encode(), "application/json")

    def _send(self, status: HTTPStatus, body: bytes, content_type: str) -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Frame-Options", "DENY")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, format: str, *args: Any) -> None:
        """Keep the terminal for messages the user needs."""
