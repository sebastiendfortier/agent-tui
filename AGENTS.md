# AGENTS.md

Guidance for coding agents working in `agent-tui` (Rust terminal UI and static musl binary for agent workflows).

## Commands

| Purpose | Command |
| --- | --- |
| Format check | `cargo fmt --check` |
| Lint | `cargo clippy --locked --all-targets -- -D warnings` |
| Tests | `cargo test --locked --bins` |
| Static musl build | `./build.sh` |
| Verify binary | `./target/x86_64-unknown-linux-musl/release/agent-tui --version` |

## Repository layout

- `src/` — Binary crate modules (`main.rs`, `app.rs`, `backend.rs`, `config.rs`, `external.rs`, `git.rs`, `markdown.rs`, `preview.rs`, `scheduler.rs`, `session_store.rs`, `terminal.rs`, `theme.rs`, `pi/`, `ui/`).
- `build.sh` — Static musl release build script.
- `ssm/` & `scripts/` — SSM packaging and helper scripts.
- `docs/` — User and architecture documentation.
- `.github/workflows/` & `.gitlab-ci.yml` — Dual GitHub/GitLab CI pipelines.

## Non-negotiable invariants

1. **Pinned Rust toolchain**: keep `TOOLCHAIN_RUST_VERSION` (`1.91.1`) in `.gitlab-ci.yml` synchronized with `.github/workflows/*.yml`.
2. **Binary-only crate**: use `cargo test --bins` (or `cargo test --locked`), never `--lib`.
3. **Zero warnings & formatted**: every push must pass `cargo fmt --check` and `cargo clippy --locked --all-targets -- -D warnings`.
4. **Dual-remote parity**: keep `github main` and `origin main` in sync when pushing.
5. **No `ssm publish` in CI**: follow CMDS install-only SSM policy.
