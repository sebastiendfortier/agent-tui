# Changelog

All notable changes to `agent-tui` are documented in this file.

## [0.1.19] - 2026-12-08

### Fixed
- **Pi startup crash & ghost sessions on retired models**: Automatically remaps retired models (e.g. `sg/qwen3.8-27b` → `qwen4-35b-a3b`) from the model catalog on config load, retries Pi once without `--model` on non-zero startup exit (clearing stale `default_model`), skips saving or loading empty system-only sessions, persists Pi model selection, attaches recent stderr on unexpected exit, and suppresses false `ProcessExited` / `Stderr` errors on intentional shutdown.
- **Stray control & escape characters on startup and in tool output**: Initializes `App::new` before enabling raw mode/mouse/bracketed paste, drains startup terminal events, ignores modified/control keys in composer and modals, and expands `sanitize_terminal_text` across markdown headings/code fences, chat tool cards/diffs/outputs, inspector tool outputs, and paste input.
- **ACP, worktree, diff & UI fixes**: Fixed OpenCode `session/load` missing `sessionId` hang and transcript-replay suppression, parsed `rawInput.output` / `callId` tool calls, stripped repeated `ihub/` prefixes in thinking lookup, disabled unsupported ACP steer for OpenCode, fixed `switch_to_live_session` index shift, respawned in `repo_root` on `/wt clean`, clamped New Agent thinking levels on model change, synced Settings row count (removing dead `auto_worktree` row), wired Customizations mouse clicks, and raised git diff preview cap to 4000 lines with full-diff `+/-` counts.

### Changed
- **Portable model catalog loading**: Replaced the hardcoded `/fs/ssm/eccc/...` catalog path in `src/backend.rs` with `AGENT_TUI_MODELS_DIR`, `CMDS_IHUB_MODELS_DIR`, `CMDS_IHUB_MODELS_ROOT`, optional compile-time `AGENT_TUI_DEFAULT_MODELS_DIR`, and `~/.config/agent-tui/models-catalog.json` fallback (still wired automatically in ECCC SSM `etc/profile.d` via `ssm/build-ssm.sh`).
- **CI & test reliability**: Hardened ACP protocol replay tests against pipe timing and `ETXTBSY` races, prevented `prune-old-runs` from deleting in-progress runs or evicting active caches, separated the `musl` cache key in `release.yml`, and added SSM cargo PATH fallback in `.gitlab-ci.yml`.

## [0.1.18] - 2026-12-08

### Changed
- **Runtime `ihub-models` thinking-level lookup**: `BackendKind::thinking_levels_for` now reads `/fs/ssm/eccc/cmd/cmds/apps/ihub-models/latest/all/share/ihub-models/rendered/agent-tui-thinking.json` (respecting `CMDS_IHUB_MODELS_DIR`, with bundled fallback) so future model updates require no binary rebuild.

## [0.1.17] - 2026-12-07

### Added
- **Pi extra startup args**: New `pi_extra_args` config field (editable in `F6` → Settings → "Pi extra args (pi backend)") appends whitespace-separated, `~`-expanded flags after the built-in `--mode rpc` / `--session` / `--model` / `--thinking` args on every pi spawn. `AGENT_TUI_PI_EXTRA_ARGS` env var is honored when the config field is empty. Pi backend only; existing args and other backends are untouched.
- **Qwen4 thinking-level support**: Pi offers `off`, `low`, `high`, and `xhigh` for `qwen4` models; OpenCode offers `default`, `low`, and `high` (avoiding unsupported `#medium` / `#xhigh` top-level effort variants).

### Fixed
- **Modal paste & partial hunk staging**: Bracketed paste now inserts into active text-input modals, git subprocesses detach stdio cleanly, and hunk staging maps correctly on partially staged files.

## [0.1.16] - 2026-12-02

### Added
- **Cross-agent context handoff**: Switching agent backends mid-conversation preserves native per-backend session IDs, resumes prior sessions when returning to a previous backend, and automatically prepends a compact UTF-8-safe handoff briefing on the next prompt (showing a subtle divider notice in chat).
- **Turn checkpoints & rewind (`Ctrl+K` → Rewind to Checkpoint)**: Captures isolated git tree snapshots via temporary `GIT_INDEX_FILE` before each turn (without touching `.git/index`, branches, or stashes) and restores both non-ignored working-tree files and the chat timeline.
- **Background permission queue & jump-to-attention (`Alt+A`)**: Background tool permission requests queue safely instead of blocking, show an amber `!` indicator in the sidebar and a clickable `! N approval` / `★ N done` badge in the top bar, and open their prompt immediately on focus.
- **Rich `@diff` / `@terminal` context mentions & hunk-level diff review**: `@diff` and `@terminal` autocomplete in the composer and expand cleanly on outbound prompts; Inspector Diffs adds `[` / `]` hunk selection, `a` to stage a single hunk, and `x` to discard a single hunk.
- **`lume --pixel` interactive viewer & inline previews**: Press `l` in Inspector Files (or via `Ctrl+K`) to launch `lume --pixel -w` in WezTerm/Kitty/Ghostty; inline previews now pass `-p --ansi` to `lume`, extend `duckdb` support to `.json`/`.db`/`.duckdb`/`.xlsx`, and render PDF page 1 via `pdftoppm` + `chafa`.

## [0.1.15] - 2026-12-02

### Added
- **Native agent slash commands in the composer (`/`)**: Typing `/` now lists strictly the active agent's native slash commands (Antigravity and OpenCode via ACP `available_commands_update`, Pi via `get_commands`), with scrolling and without intercepting or blocking agent commands on submit.
- **Complete scrollable Command Palette (`Ctrl+K`)**: All `agent-tui` UI actions (switching agent CLI, new conversation, stop/abort, rename, archive, schedules, `$EDITOR`, worktree cleanup, mouse capture, terminal tab, thinking cycle) now live in a scrollable, mouse-clickable palette.
- **Automated verification harness (`scripts/smoke-live.sh`)**: Runs `cargo fmt --check`, `cargo clippy --locked`, `cargo test --locked` (including matrix invariant and real-pipe protocol replay tests), plus live probes against installed `agy-cli`, `opencode`, `pi`, and `cursor-agent` CLIs.

### Changed
- **OpenCode migrated to native `opencode acp`**: Uses persistent ACP sessions with native slash commands, `effort` / `mode` / `model` config options, and `session/load` resume instead of one-shot `opencode run`.
- **Linux-only static musl CI & Release workflows**: Removed macOS builds, removed `-C target-cpu=x86-64-v3` for portable releases, added `Swatinem/rust-cache@v2`, `--locked`, concurrency cancellation, and automatic pruning to keep only the last 2 CI runs.

### Fixed
- **Crash and deadlock fixes**: Fixed narrow-terminal layout panic (`width <= 32`), `Ctrl+W` UTF-8 panic, `Home` + `Tab` completion panic, `/schedule` UTF-8/overflow panic, ACP `PermissionPrompt` mouse-dismiss deadlock, and `EventStream` stdin-stealing while running external tools (`fzf`, `yazi`, `delta`, `$EDITOR`).
- **Backend protocol & session lifecycle**: Fixed ACP `session/cancel` (notification without `id`), `session/load` with `session/new` fallback, `StreamCliClient` `--` end-of-options guard, `--trust` for Cursor, Codex resume flag ordering, `BackendSessionId` deduplication, background session reply/exit handling, and worktree/branch cleanup.
- **Terminal, Git, Preview & UI polish**: Kept embedded PTY child for proper kill/wait cleanup, added bracketed paste and full key encoding, reserved `Ctrl+C` for the embedded terminal (`Ctrl+Q` quits), switched Git status to `-z` with unborn-HEAD support, bounded binary sniffing in file previews, atomic `config.json` saves, and Unicode display-width hitboxes/wrapping.

## [0.1.14] - 2026-11-30

### Fixed
- **The mode pill matches the Antigravity session.** Agent sets session mode `auto`, Plan sets `plan`. Ask is not offered, because Antigravity has no ask mode. The `[ASK MODE]` / `[PLAN MODE]` banner is no longer written into Antigravity, Claude, Codex, Cursor, or OpenCode prompts, so the model does not keep quoting a mode the pill has left.

## [0.1.13] - 2026-11-30

### Fixed
- **Antigravity thinking is applied when a conversation starts**, not only if you click the pill afterward.
- **Antigravity model list no longer repeats one model per effort.** Gemini and Claude show once; low/medium/high/xhigh stay on the thinking pill. A one-off id such as `gpt-oss-120b-medium` stays as its own model.
- **A Pi session file no longer triggers a sidebar refresh on every status update.**

## [0.1.12] - 2026-11-30

### Fixed
- **Antigravity thinking effort**: The composer pill sets `thought_level` (`low`, `medium`, `high`, `xhigh`) when the selected model offers it. iHub Qwen and North Mini do not advertise a thinking level, so the pill stays hidden for those. Cursor still encodes effort inside the model id (`effort=high`). Claude, Codex, Pi, and OpenCode Qwen already had their own effort controls.

## [0.1.11] - 2026-11-30

### Fixed
- **A read-only question no longer fills Diffs**: Asking something like "what model are you" only runs a lookup. The Diffs list refreshes when a turn can change files, not when it only reads the environment.

## [0.1.10] - 2026-11-30

### Fixed
- **Copy from the conversation into the composer**: Dragged text is kept in the app. `Ctrl+V` or right-click pastes it into the box at the bottom. Dragging in that box selects its text the same way.

## [0.1.9] - 2026-11-30

### Fixed
- **Staying in a conversation no longer adds another row**: The open chat and the session file Pi writes for it are the same conversation, so the sidebar keeps a single entry under the project.

## [0.1.8] - 2026-11-30

### Fixed
- **Click an iHub model to apply it**: The model list accepts a click and the mouse wheel, and the chosen model stays selected for Antigravity instead of only showing a toast.
- **Qwen thinking levels**: Pi and OpenCode offer `low`, `medium`, and `high` for Qwen. `minimal` is no longer sent. OpenCode passes the level as a model variant (`…qwen3.8-27b#medium`). OpenCode models that are not in the local provider config are labeled `not configured`.

## [0.1.7] - 2026-11-30

### Fixed
- **Conversation text selection stays on screen**: Dragging in the conversation highlights the dragged characters with a solid accent background, including when the terminal only reports the press and the release. The highlight remains after you let go. `Esc` clears it.

## [0.1.6] - 2026-11-30

### Fixed
- **Switching agents no longer reports a false exit**: Replacing the CLI keeps the old process's shutdown off the new agent's session, so `agy` and `opencode` are not shown as `exited (None)` just because the previous agent stopped.
- **Drag to copy conversation text**: With mouse capture on, drag across the conversation to highlight and copy the selected text.
- **Remove a project from the sidebar**: Each project row has an `×` beside `+`. That removes the folder from the list and does not delete files.

## [0.1.5] - 2026-11-30

### Added
- **Switch agent inside a conversation**: The top-bar badge and the composer ◈ pill cycle the CLI for the open conversation. The transcript stays on screen and the next prompt goes to the newly selected agent.

### Fixed
- **SSM shell stubs are real agents**: `agy`, `pi`, and `opencode` registered as lazy `r.load.dot` stubs in `~/.profile.d/interactive/conf.d` are resolved to their package binaries instead of being ignored because they are not on `PATH`.
- **Selecting a conversation no longer duplicates it**: The conversation you leave is snapshotted before the selected transcript replaces it, and choosing the same conversation again reuses that row.

## [0.1.4] - 2026-11-27

### Added
- **Capability-Driven Agent Selection**: Selecting a CLI backend (`pi`, `agy-cli`, `cursor-agent`, `claude`, `codex`, `opencode`) now dynamically controls and translates all session parameters — available models, permission policies (with native CLI flag/protocol hints), execution modes, thinking/reasoning levels, slash commands, and Command Palette actions.
- **Live Per-Backend Model Discovery**: Automatically discovers real models from `agy-cli models`, `cursor-agent --list-models`, and `opencode models` in the background on startup (plus Pi RPC and curated defaults for `claude`/`codex`), keeping both `+ New Conversation` and the `ModelPicker` synced to the selected agent.
- **Permissions Row in `+ New Conversation`**: Choose and preview each agent's supported permission policy (e.g., `--permission-mode bypassPermissions`, `--full-auto`, `--force`, `ACP auto-approve`) directly when launching a session.

### Changed
- **Always-On Git Worktree Isolation**: Whenever a selected folder is a Git repository, isolated worktree creation is now locked ON for every backend so parallel sessions never collide and the Diffs/Files inspector always tracks the active worktree.
- **Capability-Synced Live UI & Slash Commands**: Top-bar permission badges, composer thinking pills, `/` autocomplete, and Command Palette entries only display real capabilities supported by the active backend.

### Fixed
- **Model, Mode & Thinking Forwarding Across All Backends**: `agy-cli acp` now applies the selected model via `session/set_model` on session creation; `cursor-agent` maps `Plan`/`Ask` to `--mode plan`/`--mode ask`; `claude` maps `Plan` to `--permission-mode plan` and thinking to `--effort`; `codex` maps read-only modes to `--sandbox read-only` and thinking to `-c model_reasoning_effort=...`; `opencode` toggles `--thinking` according to thinking state.

## [0.1.3] - 2026-11-27

### Added
- **Antigravity-Style Left Pane**: Rebuilt sidebar navigation with `+ New Conversation`, `◷ Automations`, `⚙ Customizations`, and a dedicated `PROJECTS` section showing each workspace's short folder name with a matching single-cell folder icon (`◰`) and a per-project `+` button to start a new conversation directly in that folder.
- **Per-Conversation Controls & Live Busy State**: Each conversation shows its prompt-derived (or custom) title, an animated spinner (`⠋`…`⠏`) when its agent is actively working, an Archive (`⊟`) button to archive & remove it from the sidebar, and a 3-vertical-dot menu (`⋮`) to rename or archive it.
- **Automations Modal**: Manage scheduled prompts (`a` to add, `d`/`×` to cancel) directly from the sidebar `◷ Automations` item.
- **Uniform Single-Cell Icon Set**: All sidebar icons are strictly 1-cell-wide Unicode glyphs for crisp alignment across monospace terminals.

### Fixed
- **Hermetic Test Config & Session Isolation**: Unit tests no longer touch `~/.config/agent-tui/config.json` or `~/.config/agent-tui/sessions/` (honoring `AGENT_TUI_CONFIG_PATH` / `AGENT_TUI_SESSION_DIR` and defaulting to temp paths in test builds).
- **Clean Project Filtering & Deduplication**: Non-existent pinned directories are automatically skipped, and active live sessions are no longer duplicated alongside their saved session entries.

## [0.1.2] - 2026-11-27

### Added
- **Built-in Folder Browser Modal (`F3` / `Ctrl+O` in `+ New Agent`)**: Kernel `access(2)` filtering hides unreadable directories, follows symlinks (with `↗ name → target` display), preserves logical paths for `..` navigation, shows quick-jump pills (`~ Home`, `~/ss`, `/ Root`, pinned workspaces), live filtering, and blocks selecting read-only directories with a clear warning while still allowing traversal through them.
- **Upgraded `fzf` Folder Search**: Searches `$HOME` with `--follow --no-ignore --max-depth 4`, current directory, and `zoxide` frecent paths if installed, plus read-only selection guards across `fzf`, `yazi`, and manual path entry.
- **Hover Pane Resizing**: `Ctrl+Scroll` (and `Alt+Scroll` fallback) resizes the hovered pane (Inspector, Sidebar, Chat, or Composer).

### Fixed
- **Full-Width `lume` / File Previews**: File previews now render at the full inner width of the Inspector and automatically re-render after dragging borders, `Ctrl/Alt+Scroll` resizing, or terminal resize.
- **Default Inspector Width**: Widened default right pane from `44` to `56` columns so the `yazi` tab is visible by default.

## [0.1.0] - 2026-11-27

### Added
- **Unified 3-Pane TUI**: Draggable left workspace/session sidebar, center streaming Markdown timeline + composer, and right workspace inspector (`Diffs`, `Files`, `Tools`, `Term`, `yazi`).
- **6 Agent CLI Backends**: Native support for `pi`, `claude`, `codex`, `cursor-agent`, `opencode`, and `agy-cli` (ACP) with unified session persistence & resumption.
- **Parallel Multi-Agent Execution & Git Worktrees**: Run multiple agents concurrently in the background with isolated `.agent-worktrees/` branches (`/wt list`, `/wt clean`).
- **Inline Diff Review & Git Actions**: Stage/unstage (`s`/`S`), inline diff review comments (`c`), commit (`Shift+C` / `/commit`), discard (`r`), and side-by-side `delta` view.
- **Rich File Previews**: Auto-detects `lume` (preferred) / `glow` for Markdown, `bat` for code, `duckdb` for CSV/Parquet, `chafa` for images, and `ouch` for archives.
- **Power Features**: Permission policies (`Turbo`/`Ask`/`Read-Only`), OSC 9 desktop notifications, OSC 52 clipboard copy, scheduled prompts (`/schedule`), embedded interactive login PTY (`Term`), and zero-dependency static `x86_64-unknown-linux-musl` builds.
