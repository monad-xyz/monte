"""The NATS server a host deploy installs for the live stream; see
docs/operations/nats-server.md."""

from __future__ import annotations

import shlex

NATS_SERVER_CONF_PATH = "/etc/nats-server.conf"
# Recorders, strategy processes, and LiveViewer reach NATS on this address.
# max_payload matches production; the package default is 1 MB. The local
# monitoring endpoint names every connection and its pending bytes; see
# docs/operations/nats-server.md.
#
# Fresh hosts start deny-by-default: a single locked placeholder user with
# deny-all permissions forces nats-server to reject unauthenticated clients
# (nats-server treats an empty `users = []` as auth disabled). Run
# `scripts/deployment/nats-auth.py` to populate per-unit credentials and users.
_BOOTSTRAP_LOCKED_BCRYPT = (
    "$2b$11$000000000000000000000u0000000000000000000000000000000"
)
NATS_SERVER_CONF = (
    "host: 127.0.0.1\n"
    "port: 4222\n"
    "max_payload: 8MB\n"
    "http: 127.0.0.1:8222\n"
    "\n"
    "authorization {\n"
    "  users = [\n"
    "    {\n"
    '      user: "bootstrap-locked"\n'
    f'      password: "{_BOOTSTRAP_LOCKED_BCRYPT}"\n'
    "      permissions: {\n"
    '        publish: { deny: ">" }\n'
    '        subscribe: { deny: ">" }\n'
    "      }\n"
    "    }\n"
    "  ]\n"
    "}\n"
)
# Two threads stop the server holding a subscriber's data for as long as
# recorders publish a burst; see docs/operations/nats-server.md.
NATS_SERVER_DROPIN_PATH = "/etc/systemd/system/nats-server.service.d/gomaxprocs.conf"
NATS_SERVER_DROPIN = "[Service]\nEnvironment=GOMAXPROCS=2\n"


def nats_server_command(become: str) -> str:
    # Write the config only while it is still the package's stock file, so a
    # re-run never restarts a NATS server that is carrying the live stream,
    # and an operator's own edits are kept. `dpkg -s` fails first when the
    # package is missing, since `dpkg -V` would then report no changed files.
    #
    # The GOMAXPROCS drop-in is written only where there is none, and goes in
    # first, so a new server starts with it. A server already running picks
    # it up at its next restart, which a re-run does not do.
    conf = shlex.quote(NATS_SERVER_CONF_PATH)
    dropin = shlex.quote(NATS_SERVER_DROPIN_PATH)
    dropin_dir = shlex.quote(NATS_SERVER_DROPIN_PATH.rsplit("/", 1)[0])
    return (
        "dpkg -s nats-server >/dev/null && "
        f"if [ ! -e {dropin} ]; then "
        f"{become}install -d -m 0755 {dropin_dir} && "
        f"printf %s {shlex.quote(NATS_SERVER_DROPIN)} | {become}tee {dropin} >/dev/null && "
        f"{become}systemctl daemon-reload; fi && "
        f"if ! dpkg -V nats-server | grep -q ' {NATS_SERVER_CONF_PATH}$'; then "
        f"printf %s {shlex.quote(NATS_SERVER_CONF)} | {become}tee {conf} >/dev/null && "
        f"{become}chown root:nats {conf} && "
        f"{become}chmod 0640 {conf} && "
        f"{become}systemctl restart nats-server; fi && "
        f"{become}systemctl enable --now nats-server"
    )
