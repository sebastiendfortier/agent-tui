#!/usr/bin/env bash
set -euo pipefail

# Build a static SSM package (`agent-tui_<VERSION>_all.ssm`) in ./dist/.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

CARGO_VERSION="$(grep -m1 '^version' "${REPO_ROOT}/Cargo.toml" | sed -E 's/.*"([^"]+)".*/\1/')"
VERSION="${VERSION:-${CARGO_VERSION}}"
PKG_NAME="agent-tui"
PLATFORM="all"
MAINTAINER="${SSM_MAINTAINER:-agent-tui}"
PKG_DIR="${PKG_NAME}_${VERSION}_${PLATFORM}"

cd "${REPO_ROOT}"

BIN="${REPO_ROOT}/target/x86_64-unknown-linux-musl/release/agent-tui"
if [[ ! -x "${BIN}" || "${1:-}" == "--rebuild" ]]; then
  "${REPO_ROOT}/build.sh"
fi

DIST="${REPO_ROOT}/dist"
STAGE="${DIST}/stage/${PKG_DIR}"
rm -rf "${STAGE}"
mkdir -p "${STAGE}/.ssm.d" "${STAGE}/bin" "${STAGE}/etc/profile.d" "${STAGE}/share/doc" "${DIST}/bundle"

cp "${BIN}" "${STAGE}/bin/agent-tui"
chmod 755 "${STAGE}/bin/agent-tui"
cp "${REPO_ROOT}/README.md" "${STAGE}/share/doc/README.md"

BUILD_DATE="$(date -u +%Y-%m-%dT%H:%M:%S+00:00)"

cat > "${STAGE}/.ssm.d/control.json" <<EOF
{
  "name": "${PKG_NAME}",
  "version": "${VERSION}",
  "platform": "${PLATFORM}",
  "maintainer": "${MAINTAINER}",
  "description": "Cursor & Antigravity-inspired static Rust-musl TUI for multi-agent CLI sessions",
  "x-build-date": "${BUILD_DATE}"
}
EOF

cat > "${STAGE}/etc/profile.d/${PKG_DIR}.sh" <<'EOF'
#!/bin/bash
if [ -z "${SSM_PKG_DIR:-}" ]; then
  _agent_tui_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
else
  _agent_tui_dir="${SSM_PKG_DIR}"
fi
export PATH="${_agent_tui_dir}/bin:${PATH}"
export AGENT_TUI_ROOT="${_agent_tui_dir}"
unset _agent_tui_dir
EOF
chmod 644 "${STAGE}/etc/profile.d/${PKG_DIR}.sh"

SSM_TAR="${DIST}/${PKG_DIR}.ssm"
tar -C "${DIST}/stage" -czf "${SSM_TAR}" "${PKG_DIR}"
echo "SSM package built: ${SSM_TAR}"
