#!/usr/bin/env bash
# Install what a new cloud sandbox (Amazon Linux 2023) needs to build and test
# Monte. Conductor runs this when it creates a workspace, if the repository's
# setup script there is `bash scripts/setup-sandbox.sh`. Safe to run again.
#
# It does not build Monte: that takes minutes, and not every task needs it.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

# The image's python3 is 3.9, which is too old for the tests.
sudo dnf install -y -q gcc gcc-c++ cmake openssl-devel perl-core python3.12

export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
if ! command -v rustup >/dev/null; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs |
        sh -s -- -y --profile minimal --default-toolchain none
fi
# Installs the version in rust-toolchain.toml if it is missing.
rustc --version
rustup component add clippy rustfmt

# scripts/test_python.sh finds .venv by itself.
[[ -x .venv/bin/python ]] || python3.12 -m venv .venv
.venv/bin/python -m pip install -q --disable-pip-version-check -r requirements-ci.txt
