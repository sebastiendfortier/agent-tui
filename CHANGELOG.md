# Changelog

All notable changes to `agent-tui` are documented in this file.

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
