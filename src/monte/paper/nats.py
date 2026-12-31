"""One request to the local NATS server, so `monte paper` needs no client library."""

from __future__ import annotations

import json
import socket
from typing import Any
import uuid


def nats_request(port: int, subject: str, payload: dict[str, Any], timeout: float = 2.0) -> dict[str, Any]:
    """Send `payload` and return the first reply. Raises `OSError` if none arrives."""
    inbox = f"_INBOX.monte_paper.{uuid.uuid4().hex}"
    body = json.dumps(payload).encode()
    with socket.create_connection(("127.0.0.1", port), timeout=timeout) as sock, sock.makefile("rb") as reader:
        options = json.dumps({"verbose": False, "pedantic": False, "headers": True, "no_responders": True})
        sock.sendall(
            f"CONNECT {options}\r\nSUB {inbox} 1\r\nPUB {subject} {inbox} {len(body)}\r\n".encode() + body + b"\r\n"
        )
        while line := reader.readline():
            words = line.split()
            if words[:1] == [b"MSG"]:
                return json.loads(reader.read(int(words[-1])))
            if words[:1] == [b"PING"]:
                sock.sendall(b"PONG\r\n")
            elif words[:1] in ([b"HMSG"], [b"-ERR"]):  # HMSG: nobody is listening.
                break
    raise ConnectionError(f"no reply on {subject}")
