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
BIN_VER=""
if [[ -x "${BIN}" ]]; then
  BIN_VER="$("${BIN}" --version 2>/dev/null | awk '{print $2}' || true)"
fi
if [[ ! -x "${BIN}" || "${1:-}" == "--rebuild" || "${BIN_VER}" != "${VERSION}" ]]; then
  "${REPO_ROOT}/build.sh"
fi

DIST="${REPO_ROOT}/dist"
STAGE="${DIST}/stage/${PKG_DIR}"
rm -rf "${STAGE}"
mkdir -p "${STAGE}/.ssm.d" "${STAGE}/bin" "${STAGE}/etc/profile.d" "${STAGE}/share/doc"

cp "${BIN}" "${STAGE}/bin/agent-tui"
chmod 755 "${STAGE}/bin/agent-tui"
cp "${REPO_ROOT}/README.md" "${REPO_ROOT}/LICENSE" "${REPO_ROOT}/COPYING" "${STAGE}/share/doc/"

BUILD_DATE="$(date -u +%Y-%m-%dT%H:%M:%S+00:00)"
MAINTAINER_JSON="$(printf '%s' "${MAINTAINER}" | sed 's/\\/\\\\/g; s/"/\\"/g')"

cat > "${STAGE}/.ssm.d/control.json" <<EOF
{
  "name": "${PKG_NAME}",
  "version": "${VERSION}",
  "platform": "${PLATFORM}",
  "maintainer": "${MAINTAINER_JSON}",
  "description": "Cursor & Antigravity-inspired static Rust-musl TUI for multi-agent CLI sessions",
  "x-build-date": "${BUILD_DATE}"
}
EOF

cat > "${STAGE}/etc/profile.d/${PKG_DIR}.sh" <<'EOF'
#!/bin/sh
if [ -z "${SSM_PKG_DIR:-}" ]; then
  if [ -n "${BASH_VERSION:-}" ]; then
    _agent_tui_src="${BASH_SOURCE[0]}"
  elif [ -n "${ZSH_VERSION:-}" ]; then
    _agent_tui_src="${(%):-%x}"
  else
    _agent_tui_src="$0"
  fi
  _agent_tui_dir="$(cd "$(dirname "${_agent_tui_src}")/../.." && pwd)"
  unset _agent_tui_src
else
  _agent_tui_dir="${SSM_PKG_DIR}"
fi
export PATH="${_agent_tui_dir}/bin:${PATH}"
export AGENT_TUI_ROOT="${_agent_tui_dir}"
if [ -z "${AGENT_TUI_MODELS_DIR:-}" ] && [ -z "${CMDS_IHUB_MODELS_DIR:-}" ] && [ -d "/fs/ssm/eccc/cmd/cmds/apps/ihub-models/latest/all/share/ihub-models" ]; then
  export CMDS_IHUB_MODELS_DIR="/fs/ssm/eccc/cmd/cmds/apps/ihub-models/latest/all/share/ihub-models"
fi
unset _agent_tui_dir
EOF
chmod 644 "${STAGE}/etc/profile.d/${PKG_DIR}.sh"

SSM_TAR="${DIST}/${PKG_DIR}.ssm"
tar -C "${DIST}/stage" -czf "${SSM_TAR}" "${PKG_DIR}"
echo "SSM package built: ${SSM_TAR}"
