<p align="center">
  <img src="docs/agent-tui-logo.png" alt="agent-tui logo" width="220">
</p>

# agent-tui

[![CI](https://github.com/sebastiendfortier/agent-tui/actions/workflows/ci.yml/badge.svg)](https://github.com/sebastiendfortier/agent-tui/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/sebastiendfortier/agent-tui)](https://github.com/sebastiendfortier/agent-tui/releases)
[![License: LGPL-3.0-or-later](https://img.shields.io/badge/license-LGPL--3.0--or--later-blue.svg)](LICENSE)

A sleek, Cursor & Antigravity-inspired **static Rust TUI** for running **parallel multi-agent CLI sessions** locally or over SSH/`tmux`/HPC nodes. Supports **6 agent CLIs** (`claude`, `codex`, `cursor-agent`, `opencode`, `agy-cli`, `pi`) in one unified 3-pane terminal interface with Git worktree isolation, inline diff review & commits, Turbo/Ask/Read-Only permissions, OSC 9 desktop notifications, scheduled prompts, and rich terminal previews.

---

## Quick Start (External / GitHub Users)

### 1. Install `agent-tui`
**Option A — Prebuilt static binary (zero runtime dependencies, recommended):**
Download the latest archive from [GitHub Releases](https://github.com/sebastiendfortier/agent-tui/releases):

```bash
# Linux (x86_64 static musl — works on any distro / SSH host)
curl -fsSL https://github.com/sebastiendfortier/agent-tui/releases/latest/download/agent-tui-linux-x86_64-musl.tar.gz \
  | tar -xz --strip-components=1 -C ~/.local/bin agent-tui-linux-x86_64-musl/agent-tui
```

**Option B — Build from source (Linux / macOS, requires Rust toolchain):**
```bash
cargo install --git https://github.com/sebastiendfortier/agent-tui
```

### 2. Install Any Supported Agent CLI
`agent-tui` automatically detects whichever CLI(s) you already have on `PATH` (or in `AGENT_TUI_EXTRA_BIN_DIRS`):

| Backend | Flag | Binary | Quick Install & Auth |
| :--- | :--- | :--- | :--- |
| **Claude Code** | `--backend claude` | `claude` | `npm i -g @anthropic-ai/claude-code` · `claude login` or `ANTHROPIC_API_KEY` |
| **OpenAI Codex** | `--backend codex` | `codex` | `npm i -g @openai/codex` · `codex login` or `OPENAI_API_KEY` |
| **Cursor Agent** | `--backend cursor` | `cursor-agent` | `curl https://cursor.com/install -fsS \| bash` · `cursor-agent login` or `CURSOR_API_KEY` |
| **OpenCode** | `--backend opencode` | `opencode` | `curl -fsSL https://opencode.ai/install \| bash` · provider auth |
| **Antigravity CLI** | `--backend agy` | `agy-cli` / `agy` | Antigravity CLI · Google login |
| **Pi Coding Agent** | `--backend pi` | `pi` | `npm i -g @mariozechner/pi-coding-agent` · provider API key |

### 3. First 30 Seconds
```bash
cd /path/to/your/project
agent-tui                          # auto-detects an installed CLI
```
- The left sidebar starts intentionally clean. Press **`Ctrl+N`** (or click **`+ New Conversation`**) to pick a folder, CLI backend, Git branch, optional isolated **Worktree**, model, and mode.
- You can also launch a specific backend directly: `agent-tui --backend claude`, `--backend codex`, `--backend cursor`, `--backend opencode`, `--backend agy`, or `--backend pi --model <id>`.

### Optional Companion Tools (Rich Previews)
`agent-tui` auto-detects these Unix tools when present and degrades gracefully to built-in readers if absent:
```bash
# macOS (Homebrew)
brew install git-delta bat fzf yazi glow duckdb chafa ripgrep fd

# Debian / Ubuntu
sudo apt install git-delta bat fzf ripgrep fd-find
```
You can also install [`lume`](https://github.com/sebastiendfortier/lume) for enhanced Markdown previews.

---

## Features & Controls

### 3-Pane Workspace (All Separators Draggable)
- **Left Sidebar (`Alt+B` / `Ctrl+B`)**: Clean Antigravity-style workspace list — adds folders via **`+ New Agent`**, keeps conversations nested under each folder, and runs **multiple conversations in parallel** (`●` amber = running in background, `★` green = finished in background, `⎇` = isolated Git worktree). Persists & resumes sessions across **all 6 backends** (`~/.config/agent-tui/sessions/` + native Pi `.jsonl`). Click `×` to remove a folder from the sidebar.
- **Center Timeline + Composer**: Streaming Markdown, collapsible Thinking blocks (`F2`), structured Tool Call cards with inline colored `edit` diffs, clickable **`[Copy]`** (OSC 52 to local clipboard over SSH/tmux), `@file` and `/command` autocomplete, prompt history (`↑`/`↓`), and clickable bottom pills (**Mode**, **Model**, **Thinking**, **Send/Stop**).
- **Right Pane (`Ctrl+R`) — `Diffs` | `Files` | `Tools` | `Term` | `yazi`**:
  - **Diffs**: Live `git status` with colored staged/unstaged badges (`S`, `M`, `SM`, `??`) + unified diff; press **`s`** to stage/unstage file, **`Shift+S`** to stage all, **`c`** to add an inline review comment directly into the composer, **`Shift+C`** (or `/commit`) to commit, **`r`** to discard changes (with confirmation), **`d` / `Enter`** for full side-by-side **`delta`**, **`e`** for `$EDITOR`.
  - **Files**: Rich inline previews (`lume` / `glow` for Markdown, `bat`, `duckdb`, `chafa`, `ouch`). Press `Enter` to attach `@file`, `b` for full `bat` pager, `e` to edit.
  - **Tools**: Chronological tool log with full argument & output detail.
  - **Term**: Embedded interactive login `bash -l` PTY that auto-resizes when you drag the divider.
  - **yazi**: Full TUI file manager opening in your active project directory.

### Power Features
- **Git Worktree Isolation**: Toggle **Worktree: ON** in `+ New Agent` (`Ctrl+N`) or enable `Auto-isolate new agents in Git worktree` in `F6` → Settings. Spawns each parallel agent in `<repo_parent>/.agent-worktrees/` on its own `agent/*` branch without polluting your main repo's `git status`. Manage with `/wt list` and `/wt clean [--force]`.
- **Permission Policies (Turbo Default + Safe Opt-In)**: Defaults to **`⚡Turbo` (`FullAuto`)** for zero-friction workflows. Click the top-bar policy badge, run `/perm [turbo|ask|readonly]`, or set your default in `F6` → Settings. In `Ask` mode, bidirectional backends (`agy-cli` ACP) open an interactive approval modal (`a` allow once, `A` switch to Turbo, `d` deny); CLI backends (`claude`, `codex`, `cursor`, `opencode`) automatically receive matching permission/sandbox flags.
- **Desktop Notifications (OSC 9) & Scheduled Prompts**: Emits sanitized OSC 9 notifications (with `tmux` passthrough) when an active or background agent finishes (toggleable in `F6` → Settings). Schedule one-shot or recurring prompts with `/schedule 15m check build`, `/schedule every 2h run pytest`, `/schedule list`, `/schedule cancel <id>`, or `/schedule clear`.
- **Pi extra startup args**: Append your own flags to every pi spawn (e.g. `-e ~/ss/superpowers`) via `F6` → Settings → "Pi extra args (pi backend)", or the `AGENT_TUI_PI_EXTRA_ARGS` env var. Built-in args (`--mode rpc`, `--session`, `--model`, `--thinking`) always come first; other backends are unaffected.

### Key Shortcuts
| Key | Action |
| :--- | :--- |
| `Enter` / `Ctrl+Enter` (`Ctrl+J`, `Alt+Enter`) | Send prompt / insert newline |
| `Ctrl+N` / click `+ New Agent` | Pick CLI backend, folder (`Tab` fzf / `F2` yazi), branch, **Worktree**, model & mode |
| `Ctrl+K` / `Ctrl+P` | Command Palette |
| `Alt+M` / `F4` | Switch Model |
| `Ctrl+T` / `Shift+Tab` | Cycle Thinking level / Cycle Mode (`Agent` / `Plan` / `Ask`) |
| `s` / `S` · `c` · `C` · `r` (Diffs tab) | Stage/All · Inline Diff Comment · Git Commit · Discard |
| `/perm` · `/schedule` · `/wt` · `/commit` | Permission policy · Timers/Cron · Worktrees · Quick commit |
| `Alt+,` / `F6` (or `/customize`) | Customizations (Rules `AGENTS.md`/`CLAUDE.md`, MCP, Extensions, Themes & Settings) |
| `F9` / click `Mouse:ON` | Toggle Mouse Capture (**OFF** = native click-drag select & right-click paste) |
| `Ctrl+F` / `Ctrl+E` | Fuzzy `@file` picker (`fzf` + `bat`) / `yazi` file explorer |
| `Alt+1` / `Alt+2` / `Alt+3` | Focus Sidebar / Chat / Workspace & Terminal pane |
| `Drag borders` | Resize left/right panes, chat vs composer, and list vs preview |
| `F1` / `Ctrl+Q` | Shortcuts Help / Quit |

---

## Multi-User Safety & Environment Variables

- **Multi-user safe:** All backends communicate over private stdin/stdout pipes (no shared TCP ports or sockets); configs (`~/.config/agent-tui/config.json`) and unified sessions (`~/.config/agent-tui/sessions/`) live under `$HOME`; temp files are namespaced by `$USER` and `PID`.
- **Environment variables:**
  - `AGENT_TUI_DEFAULT_BACKEND` — override default CLI (`claude`, `codex`, `cursor`, `opencode`, `agy`, `pi`).
  - `AGENT_TUI_DEFAULT_MODEL` — override default model ID.
  - `AGENT_TUI_EXTRA_BIN_DIRS` — colon-separated extra directories to search for agent CLIs.
  - `AGENT_TUI_PI_EXTRA_ARGS` — whitespace-separated extra flags appended to `pi` spawns when `pi_extra_args` in `config.json` is empty.
  - `AGENT_TUI_MODELS_DIR` — optional JSON catalog file or directory for model thinking levels and retired-model remaps (or `none` to disable; also falls back to `~/.config/agent-tui/models-catalog.json`).
  - `AGENT_TUI_SESSION_DIR` — custom directory for unified session JSON files.

---

## Documentation

- [Architecture Overview](docs/architecture.md)
- [Changelog](CHANGELOG.md)
- [Contributing](CONTRIBUTING.md)
- [Security Policy](SECURITY.md)

## License

Copyright (C) 2026 `agent-tui` contributors.  
Licensed under the **GNU Lesser General Public License v3.0 or later** (`LGPL-3.0-or-later`). See [LICENSE](LICENSE) and [COPYING](COPYING).
