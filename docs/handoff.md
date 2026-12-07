# agent-tui — Handoff

Date: 2026-12-07 · Version: 0.1.17 (tagged `v0.1.17`, pushed, SSM `latest` → 0.1.17)

## What this is

Single-binary Rust TUI (`ratatui` + `crossterm` + `tokio`) that drives six agent
CLIs — pi, agy, opencode, cursor, claude, codex — over three protocols:
Pi JSON-RPC (`src/pi/rpc.rs`), ACP (`AcpClient` in `src/backend.rs`), and
stdout-stream CLI (`StreamCliClient`). Multi-session sidebar, git worktree
isolation, diff review, checkpoints, scheduler, embedded PTY terminal.

## Recent work (this session)

**Pi extra startup args** (commits `f461b80`..`666221a`, shipped in 0.1.17):

- `AppConfig.pi_extra_args` (`src/config.rs`): whitespace-split string, `~`/`~/`
  expanded per token. `AGENT_TUI_PI_EXTRA_ARGS` env var is the fallback when
  the config field is empty (resolved at spawn time via
  `config::resolve_pi_extra_args` — serde cannot distinguish absent from
  empty-string fields, so the fallback lives there, not in `Default`).
- `PiClient::spawn` (`src/pi/rpc.rs`) appends the tokens **after** the built-in
  `--mode rpc` / `--session` / `--model` / `--thinking` args. Nothing existing
  changed; pi backend only.
- UI: `F6` → Settings → "Pi extra args (pi backend)" row (index 8, list length
  9) opens `ActiveModal::EditConfigText`, saves to `config.json`.
- All 5 production `AgentHandle::spawn` call sites in `src/main.rs` + 3 test
  sites pass `&pi_extra` / `&[]`.

Design doc: `docs/superpowers/specs/2026-12-03-pi-extra-args-design.md`
Plan: `docs/superpowers/plans/2026-12-03-pi-extra-args.md` (ledger deleted
after final review; both docs committed).

## Build / test / deploy

```bash
# toolchain (not on PATH by default on landing pads)
export PATH="/fs/ssm/eccc/cmd/cmds/apps/cargo/master/latest/bin:$PATH"

cargo fmt && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked
bash scripts/smoke-live.sh          # full gate: fmt/clippy/tests + live CLI probes

./build.sh                          # static musl release binary
ssm/build-ssm.sh                    # dist/agent-tui_<VER>_all.ssm package
```

Release flow (CONTRIBUTING.md): bump `Cargo.toml` version + CHANGELOG → commit
→ push `main` → tag `vX.Y.Z` → push tag (GitHub Actions builds + publishes).
SSM domain install of `/fs/ssm/eccc/cmd/cmds/apps/agent-tui/<VER>` is done
separately (domain is `slib800`-owned; publish via the sanctioned route).

## Config & env

- Config: `~/.config/agent-tui/config.json` (override: `AGENT_TUI_CONFIG_PATH`).
  Atomic saves; corrupt files are backed up, never overwritten.
- Env knobs: `AGENT_TUI_DEFAULT_MODEL`, `AGENT_TUI_DEFAULT_BACKEND`,
  `AGENT_TUI_PI_EXTRA_ARGS`, `AGENT_TUI_EXTRA_BIN_DIRS`, `PI_CODING_AGENT_DIR`.

## Known issues / next steps

From the 2026-12-07 project review — priority order:

1. **Settings/config surface is index-driven.** Adding a settings field means
   touching the rows array (`src/ui/modals.rs`), two length matches and the
   dispatch match (`src/main.rs`) in lockstep. Next time a setting is added,
   refactor to a `SettingsRow { id, label, value, activate }` table first.
2. **No `cargo audit` in CI.** Lockfile is committed; add an audit step to
   `.github/workflows/ci.yml` (~5 lines).
3. **SSM deploy path is undocumented** in CONTRIBUTING.md (this doc covers it
   for now).
4. `unwrap()`/`expect()` density in `src/git.rs` (44) and `src/backend.rs`
   (40) — mostly tests, but git-op panics take down the whole TUI on hostile
   repos.
5. Deferred minor: the Settings row shows the config field only; an
   env-only `AGENT_TUI_PI_EXTRA_ARGS` setup reads `(none)` in the UI while the
   flag still takes effect at spawn.

## Environment gotchas

- `git ls-remote github` timed out repeatedly from `hpcr7-in` (network to
  github.com appears blocked/flaky from this pad; cause unverified). `origin`
  (gitlab.science.gc.ca) works fine. A timeout does not mean "not pushed" —
  check `git rev-parse github/main` (works offline from the last fetched ref).
  If pushes to GitHub fail from here, use a host with GitHub access or an
  ssh alias for `ssh.github.com:443`.
- Cargo lives under `/fs/ssm/eccc/cmd/cmds/apps/cargo/master/latest/bin`.
