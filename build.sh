#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "${SCRIPT_DIR}"

if [[ -n "${EXTRA_BIN_DIRS:-}" ]]; then
  export PATH="${EXTRA_BIN_DIRS}:${PATH}"
fi
if [[ -n "${TMPDIR:-}" && ! -d "${TMPDIR}" ]]; then
  export TMPDIR="/tmp"
fi

echo "Building agent-tui (static x86_64-unknown-linux-musl)..."
cargo build --locked --release --target x86_64-unknown-linux-musl

BIN="target/x86_64-unknown-linux-musl/release/agent-tui"
echo "Done: ${BIN}"
file "${BIN}" || true
if ldd "${BIN}" 2>&1 | grep -qiE 'not a dynamic executable|statically linked'; then
  echo "Verified static binary."
fi
ls -lh "${BIN}"
