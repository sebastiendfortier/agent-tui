#!/usr/bin/env bash
set -euo pipefail

# One-command automated verification for agent-tui:
#   Layer 1 & 2: cargo fmt, clippy, unit + matrix + real-pipe protocol replay tests
#   Layer 3:     live probes of installed local CLIs (agy-cli, pi, opencode, cursor-agent)

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

if [[ -n "${TMPDIR:-}" && ! -d "${TMPDIR}" ]]; then
  export TMPDIR="/tmp"
fi

# Load SSM cargo if cargo is not yet on PATH
if ! command -v cargo >/dev/null 2>&1 && [[ -d /fs/ssm/eccc/cmd/cmds/apps/cargo/master/latest ]]; then
  for f in /fs/ssm/eccc/cmd/cmds/apps/cargo/master/latest/etc/profile.d/*.sh; do
    # shellcheck disable=SC1090
    . "$f" >/dev/null 2>&1 || true
  done
  export PATH="/fs/ssm/eccc/cmd/cmds/apps/cargo/master/latest/bin:${PATH}"
fi

echo "=== [1/3] Formatting, Clippy & Automated Test Suite ==="
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked

echo ""
echo "=== [2/3] Live Local CLI Protocol Smoke Probes ==="
python3 - <<'PY'
import json, os, select, shutil, subprocess, sys, time

REPO = os.getcwd()
FAILURES = []

def find_cli(candidates, ssm_paths):
    for c in candidates:
        p = shutil.which(c)
        if p and os.access(p, os.X_OK):
            return p
    for p in ssm_paths:
        if os.path.isfile(p) and os.access(p, os.X_OK):
            return p
    return None

def iter_json_lines(p, timeout):
    fd = p.stdout.fileno()
    buf = b""
    deadline = time.time() + timeout
    while time.time() < deadline:
        while b"\n" in buf:
            raw, buf = buf.split(b"\n", 1)
            line = raw.decode("utf-8", errors="replace").strip()
            if not line:
                continue
            try:
                yield json.loads(line)
            except Exception:
                continue
        rem = deadline - time.time()
        if rem <= 0:
            break
        r, _, _ = select.select([fd], [], [], min(0.5, rem))
        if not r:
            continue
        chunk = os.read(fd, 65536)
        if not chunk:
            break
        buf += chunk

def probe_acp(name, bin_path, expected_think_id):
    if not bin_path:
        print(f"  [SKIP] {name}: binary not found")
        return
    p = subprocess.Popen(
        [bin_path, "acp"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        bufsize=0,
    )
    try:
        p.stdin.write((json.dumps({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": 1, "clientCapabilities": {}, "clientInfo": {"name": "smoke", "version": "1"}}
        }) + "\n").encode())
        p.stdin.write((json.dumps({
            "jsonrpc": "2.0", "id": 2, "method": "session/new",
            "params": {"cwd": REPO, "mcpServers": []}
        }) + "\n").encode())
        p.stdin.flush()

        sid = None
        cmds = []
        cfg_ids = []
        for d in iter_json_lines(p, 12.0):
            if d.get("id") == 2 and "result" in d:
                res = d["result"]
                sid = res.get("sessionId")
                cfg_ids = [c.get("id") for c in res.get("configOptions", [])]
            upd = d.get("params", {}).get("update", {})
            if upd.get("sessionUpdate") == "available_commands_update":
                cmds = [c.get("name") for c in upd.get("availableCommands", []) if c.get("name")]
            if sid and cmds:
                break
        if sid and cmds and expected_think_id in cfg_ids:
            print(f"  [PASS] {name} ACP: sid={sid[:12]}… configs={cfg_ids} slash_cmds={len(cmds)} ({', '.join('/'+c for c in cmds[:6])}…)")
        else:
            msg = f"{name} ACP incomplete: sid={sid} configs={cfg_ids} cmds={len(cmds)}"
            print(f"  [FAIL] {msg}")
            FAILURES.append(msg)
    finally:
        p.terminate()
        try: p.wait(timeout=2)
        except Exception: p.kill()

def probe_pi(bin_path):
    if not bin_path:
        print("  [SKIP] pi: binary not found")
        return
    p = subprocess.Popen(
        [bin_path, "--mode", "rpc", "--no-session"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        bufsize=0,
    )
    try:
        p.stdin.write((json.dumps({"type": "get_commands"}) + "\n").encode())
        p.stdin.write((json.dumps({"type": "get_state"}) + "\n").encode())
        p.stdin.flush()
        got_cmds = None
        got_state = False
        for d in iter_json_lines(p, 12.0):
            if d.get("command") == "get_commands" and d.get("success"):
                got_cmds = [c.get("name") for c in d.get("data", {}).get("commands", [])]
            if d.get("command") == "get_state" and d.get("success"):
                got_state = True
            if got_cmds is not None and got_state:
                break
        if got_cmds is not None and got_state:
            print(f"  [PASS] pi RPC: state=ok slash_cmds={len(got_cmds)} ({', '.join('/'+c for c in got_cmds[:6])})")
        else:
            msg = f"pi RPC incomplete: state={got_state} cmds={got_cmds}"
            print(f"  [FAIL] {msg}")
            FAILURES.append(msg)
    finally:
        p.terminate()
        try: p.wait(timeout=2)
        except Exception: p.kill()

def probe_cursor(bin_path):
    if not bin_path:
        print("  [SKIP] cursor-agent: binary not found")
        return
    r = subprocess.run([bin_path, "--list-models"], capture_output=True, text=True, timeout=15)
    lines = [l.strip() for l in r.stdout.splitlines() if " - " in l]
    if r.returncode == 0 and lines:
        print(f"  [PASS] cursor-agent: {len(lines)} models discovered (sample: {lines[0]})")
    else:
        msg = f"cursor-agent --list-models failed (rc={r.returncode})"
        print(f"  [FAIL] {msg}")
        FAILURES.append(msg)

agy_bin = find_cli(["agy-cli", "agy"], [
    "/fs/ssm/eccc/cmd/cmds/apps/cmds-agy-agent/latest/all/bin/agy-cli",
])
oc_bin = find_cli(["opencode"], [
    "/fs/ssm/eccc/cmd/cmds/apps/cmds-opencode-agent/latest/all/bin/opencode",
])
pi_bin = find_cli(["pi"], [
    "/fs/ssm/eccc/cmd/cmds/apps/cmds-pi-agent/latest/all/bin/pi",
])
cur_bin = find_cli(["cursor-agent"], [
    os.path.expanduser("~/.local/bin/cursor-agent"),
])

probe_acp("agy-cli", agy_bin, "thought_level")
probe_acp("opencode", oc_bin, "effort")
probe_pi(pi_bin)
probe_cursor(cur_bin)

if FAILURES:
    sys.exit(1)
PY

echo ""
echo "=== [3/3] All Automated Verification Layers Passed ==="
