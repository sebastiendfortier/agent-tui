# `agent-tui` Architecture

`agent-tui` is a single-binary, statically linked Rust TUI (`ratatui` + `tokio` + `portable-pty`) that orchestrates multiple coding agent CLIs over private stdin/stdout pipes.

## Modules

* `src/main.rs` — Event loop (`tokio::select!` over terminal input, RPC/stream events, and scheduler ticks) and modal/key/mouse dispatch.
* `src/app.rs` — Application state, multi-session background runners, composer autocomplete (`@file`, `/command`), and workspace management.
* `src/backend.rs` & `src/pi/` — Unified adapter for 6 agent CLIs (`pi` RPC, `agy-cli` ACP, `claude`/`codex`/`cursor-agent`/`opencode` stream JSON) with permission policy translation.
* `src/ui.rs` & `src/theme.rs` — 3-pane draggable layout, theme presets, diff cards, tool cards, and modals.
* `src/preview.rs` & `src/external.rs` — Tool auto-detection and rich inline previews (`lume`, `glow`, `bat`, `duckdb`, `chafa`, `ouch`, `delta`, `fzf`, `yazi`).
* `src/git.rs` — Git status, diff parsing, staging, committing, and isolated session worktree lifecycle.
* `src/terminal.rs` — Embedded `vt100` + `portable-pty` interactive login shell.
* `src/scheduler.rs` & `src/session_store.rs` — One-shot/cron prompt scheduler and unified JSON session persistence.
