#!/usr/bin/env bash
set -euo pipefail

if [[ -n "${EXTRA_BIN_DIRS:-}" ]]; then
  export PATH="${EXTRA_BIN_DIRS}:${PATH}"
fi
if [[ -n "${TMPDIR:-}" && ! -d "${TMPDIR}" ]]; then
  export TMPDIR="/tmp"
fi

echo "Building agent-tui (static x86_64-unknown-linux-musl)..."
cargo build --release --target x86_64-unknown-linux-musl

BIN="target/x86_64-unknown-linux-musl/release/agent-tui"
echo "Done: ${BIN}"
file "${BIN}" || true
ldd "${BIN}" 2>&1 || true
ls -lh "${BIN}"
