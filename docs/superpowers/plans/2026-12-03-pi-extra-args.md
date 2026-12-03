# Pi Extra Startup Args Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let users append extra CLI args (e.g. `-e ~/ss/superpowers`) to every `pi` backend spawn, configured in the Settings tab, without changing any argument agent-tui already passes.

**Architecture:** New `AppConfig.pi_extra_args` string field, resolved (config → `AGENT_TUI_PI_EXTRA_ARGS` env fallback) into `Vec<String>` with `~` expansion. `AgentHandle::spawn` and `PiClient::spawn` gain a trailing `pi_extra_args: &[String]` param; the Pi arm appends the tokens after the built-in `--mode rpc` / `--session` / `--model` / `--thinking` args. A new `ActiveModal::EditConfigText` row + text-input modal exposes it in Settings.

**Tech Stack:** Rust, ratatui, serde, clap (existing stack; no new deps).

**Spec:** `docs/superpowers/specs/2026-12-03-pi-extra-args-design.md`

## Global Constraints

- Existing spawn args are never modified or reordered; extras are **appended last** (spec: Goals).
- Pi backend only; `Acp` and `StreamCli` arms accept and ignore the new param (spec: Non-goals).
- Backward compatible: configs lacking the field must load with `pi_extra_args == ""` (spec: Constraints).
- Env var name is exactly `AGENT_TUI_PI_EXTRA_ARGS`; it is used only when the config field is empty (spec: Design).
- Verification gate for every task: `cargo fmt --check` and the task's tests; final task runs full `scripts/smoke-live.sh`.

## Review Focus

- User saves an empty string in the modal → spawn must behave exactly like today (no trailing junk arg). Covered by Task 1 `parse_empty` + Task 4 `spawn_with_empty_extra_args`.
- Tokens may legitimately be values, not flags (e.g. `-e /x y`). Parsing is pure whitespace split, no flag inspection. Covered by Task 1 `parse_multi_token`.
- `~` expansion must handle bare `~`, `~/x`, mid-string `~` (untouched), and no-home fallback. Covered by Task 1 tests.
- A row is added to an index-driven list: Settings Up/Down length and the Enter dispatch must stay in lockstep or row 9 is dead/panics. Covered by Task 4 UI lockstep step + full test run.
- The 3 test `AgentHandle::spawn` call sites in `src/backend.rs` would break compile if the signature changes — any missed site is caught by `cargo test --locked` in Task 4.

---

### Task 1: Config field, parse helper, env fallback

**Files:**
- Modify: `src/config.rs` (fields ~line 107, `Default` impl ~line 119, new helper + tests in `mod tests` ~line 344)

**Interfaces:**
- Produces: `AppConfig.pi_extra_args: String`; `pub fn default_pi_extra_args_from_env() -> String` (env fallback, same shape as `default_model_from_env`); `pub fn parse_pi_extra_args(raw: &str) -> Vec<String>` (whitespace split + leading-`~` expansion per token, string-level).
- Consumes: `dirs::home_dir()` (already a dep).

- [ ] **Step 1: Write the failing tests**

Add to `mod tests` in `src/config.rs`:

```rust
#[test]
fn parse_pi_extra_args_splits_and_expands_tilde() {
    assert_eq!(parse_pi_extra_args(""), Vec::<String>::new());
    assert_eq!(parse_pi_extra_args("   "), Vec::<String>::new());
    assert_eq!(
        parse_pi_extra_args("-e ~/ss/superpowers"),
        vec!["-e".to_string(), format!("{home}/ss/superpowers", home = dirs::home_dir().unwrap().display())]
    );
    // bare tilde token
    let bare = parse_pi_extra_args("~");
    assert_eq!(bare, vec![dirs::home_dir().unwrap().to_string_lossy().to_string()]);
    // mid-string ~ untouched; no flag inspection
    assert_eq!(
        parse_pi_extra_args("--dir a~b x y"),
        vec!["--dir".to_string(), "a~b".to_string(), "x".to_string(), "y".to_string()]
    );
}

#[test]
fn pi_extra_args_env_fallback_and_roundtrip() {
    let _g = env_guard("AGENT_TUI_PI_EXTRA_ARGS");
    std::env::remove_var("AGENT_TUI_PI_EXTRA_ARGS");
    assert_eq!(default_pi_extra_args_from_env(), "");
    std::env::set_var("AGENT_TUI_PI_EXTRA_ARGS", "-e ~/x");
    assert_eq!(default_pi_extra_args_from_env(), "-e ~/x");

    let mut cfg = AppConfig::default();
    cfg.pi_extra_args = "-e ~/ss/superpowers".into();
    let json = serde_json::to_string(&cfg).unwrap();
    let parsed: AppConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.pi_extra_args, cfg.pi_extra_args);

    // legacy config without the field still loads
    let legacy: AppConfig =
        serde_json::from_str(r#"{"default_backend":"pi","default_model":"example/qwen-coder"}"#).unwrap();
    assert_eq!(legacy.pi_extra_args, "");
}
```

`env_guard` is a tiny test helper (add to the same `mod tests`): a struct whose `Drop` removes the named var, so parallel tests don't leak env state.

- [ ] **Step 2: Run to verify failure**

Run: `cargo test --locked pi_extra_args`
Expected: compile FAIL — `pi_extra_args`, `parse_pi_extra_args`, `default_pi_extra_args_from_env` unresolved.

- [ ] **Step 3: Implement in `src/config.rs`**

- Add `pub pi_extra_args: String` to `AppConfig` with doc comment "Extra CLI args appended when spawning the pi backend (whitespace-separated, `~` expanded).".
- `Default` impl: `pi_extra_args: default_pi_extra_args_from_env(),`
- Add helpers next to `default_model_from_env`:
  - `default_pi_extra_args_from_env()`: read `AGENT_TUI_PI_EXTRA_ARGS`, trim, `String`.
  - `parse_pi_extra_args(raw)`: `raw.split_whitespace()`; per token, if `token == "~"` or starts `~/`, build `home.join(rest)` (home from `dirs::home_dir()`, fallback `PathBuf::from("~")` when unavailable) and push its `to_string_lossy()`; otherwise push the token unchanged.

- [ ] **Step 4: Run to verify pass**

Run: `cargo test --locked config::`
Expected: PASS (all config tests green).

- [ ] **Step 5: Commit**

```bash
git add src/config.rs
git commit -m "feat(config): pi_extra_args field with env fallback and tilde-aware parser"
```

### Task 2: Thread `pi_extra_args` through the spawn path

**Files:**
- Modify: `src/pi/rpc.rs` (`PiClient::spawn` ~line 216)
- Modify: `src/backend.rs` (`AgentHandle::spawn` ~line 1193; 3 test call sites ~lines 3682, 3755, 3822)
- Modify: `src/main.rs` (5 production call sites ~lines 125, 255, 352, 495, 576)
- Modify: `src/app.rs` (`App` impl — add helper)

**Interfaces:**
- Consumes: Task 1 `config::parse_pi_extra_args`, `App.config.pi_extra_args`.
- Produces: `AgentHandle::spawn(kind, explicit_bin, cwd, session, model, thinking, mode, permission_policy, session_key, event_tx, pi_extra_args: &[String])` (param appended last); `PiClient::spawn(pi_bin, cwd, session, model, thinking, pi_extra_args: &[String])`; `App::pi_extra_args(&self) -> Vec<String>`.

- [ ] **Step 1: Add the `Vec<String>` helper to `App`**

In `src/app.rs` on `impl App`:

```rust
/// Extra pi CLI args from config (fallback: AGENT_TUI_PI_EXTRA_ARGS), parsed & tilde-expanded.
pub fn pi_extra_args(&self) -> Vec<String> {
    config::parse_pi_extra_args(&self.config.pi_extra_args)
}
```

- [ ] **Step 2: Extend `PiClient::spawn`**

Signature gains `pi_extra_args: &[String]`. After the `--thinking` block in `src/pi/rpc.rs` add:

```rust
for extra in pi_extra_args {
    cmd.arg(extra);
}
```

- [ ] **Step 3: Extend `AgentHandle::spawn`**

Signature gains trailing `pi_extra_args: &[String]`. In the `BackendKind::Pi` arm pass it through to `PiClient::spawn`. Other arms unchanged (param unused — it is only read in the Pi arm, so no `#[allow]` needed).

- [ ] **Step 4: Update the 5 call sites in `src/main.rs`**

- Pre-spawn (~line 125): pass
  `&config::parse_pi_extra_args(&cfg.pi_extra_args)` (`cfg` already in scope).
- In-session sites (~255, ~352, ~495, ~576): pass `&app.pi_extra_args()`.
  Keep a `let extra_args = app.pi_extra_args();` binding above the `AgentHandle::spawn` call in each arm (binding, then `&extra_args`), so the borrow does not live across the `.await`.
- Update the 3 test call sites in `src/backend.rs` (~3682, 3755, 3822): append `&[]`.

- [ ] **Step 5: Compile + full test suite**

Run: `cargo fmt && cargo test --locked`
Expected: PASS. (The backend replay tests now exercise `AgentHandle::spawn` with empty extras — the backward-compat check.)

- [ ] **Step 6: Commit**

```bash
git add src/app.rs src/pi/rpc.rs src/backend.rs src/main.rs
git commit -m "feat(pi): append configured extra args to pi --mode rpc spawn"
```

### Task 3: Settings row + text-input modal

**Files:**
- Modify: `src/app.rs` (`ActiveModal` enum ~line 316)
- Modify: `src/main.rs` (Settings dispatch ~line 1959; Up/Down lengths ~lines 1934, 1945; new key handler next to `RenameConversation` ~line 2187)
- Modify: `src/ui/modals.rs` (Settings rows ~line 829; new modal render next to `RenameConversation` ~line 1426)

**Interfaces:**
- Consumes: `App.config.pi_extra_args`, `App::toast`.
- Produces: `ActiveModal::EditConfigText { field: String, input: String }` (generic single-line text editor; `field` is the settings row key).

- [ ] **Step 1: Add the modal variant**

In `ActiveModal` (src/app.rs), after `RenameConversation`:

```rust
EditConfigText {
    field: String,
    input: String,
},
```

- [ ] **Step 2: Open it from the Settings row (new index 8)**

In `src/main.rs`, the `CustomTab::Settings` Enter dispatch: after the `7 =>` arm add:

```rust
8 => {
    app.modal = ActiveModal::EditConfigText {
        field: "pi_extra_args".to_string(),
        input: app.config.pi_extra_args.clone(),
    };
}
```

and change both `CustomTab::Settings => 8` Up/Down lengths to `9`.

- [ ] **Step 3: Key handling for `EditConfigText`**

New arm in `src/main.rs` next to `RenameConversation`: Backspace pops, `Ctrl+U` clears, `Char(c)` without CONTROL pushes, `Esc` sets `app.modal = ActiveModal::None`, `Enter` commits:

```rust
let (field, value) = (field.clone(), input.clone());
app.config.set_config_text(&field, value.clone());
app.config.save();
app.modal = ActiveModal::None;
app.toast(format!("Saved: {field} = {value}"));
```

Add to `src/app.rs` on `App` (the only place mapping field keys → config):

```rust
pub fn set_config_text(&mut self, field: &str, value: String) {
    match field {
        "pi_extra_args" => self.config.pi_extra_args = value,
        _ => {}
    }
}
```

- [ ] **Step 4: Render the modal + settings row**

`src/ui/modals.rs`:

- Settings rows: add a 9th entry —
  `("Pi extra args (pi backend)", if app.config.pi_extra_args.trim().is_empty() { "(none)".to_string() } else { app.config.pi_extra_args.clone() })` — the existing `truncate_chars` on the value handles narrow widths.
- New render arm mirroring `RenameConversation` (same popup size/shape): title `" Edit: {field} (↵ Save · Esc Cancel)"`, body shows `  Value: <input>▏`, footer `"  [Enter] Save   [Ctrl+U] Clear   [Esc] Cancel"`.

- [ ] **Step 5: Click-outside dismiss**

In the mouse handler where `matches!(app.modal, ActiveModal::RenameConversation { .. })` short-circuits click-outside (src/main.rs ~line 2513), add `|| matches!(app.modal, ActiveModal::EditConfigText { .. })`.

- [ ] **Step 6: Verify + commit**

Run: `cargo fmt && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked`
Expected: PASS. (No unit test for TUI layout; the lockstep of row count / dispatch / render is checked by compile + full suite. Manual check is the final task's live smoke.)

```bash
git add src/app.rs src/main.rs src/ui/modals.rs
git commit -m "feat(ui): editable Pi extra args row in F6 Settings with text-input modal"
```

### Task 4: Docs, changelog, full verification

**Files:**
- Modify: `README.md` (~line 84, the settings feature bullets)
- Modify: `CHANGELOG.md` (new `## [Unreleased] - 2026-12-03` section at top)
- Test: full suite via `scripts/smoke-live.sh`

**Interfaces:**
- Consumes: everything from Tasks 1–3.

- [ ] **Step 1: Docs**

- `README.md`: one new bullet after the Desktop Notifications bullet:
  `**Pi extra startup args**: Append your own flags to every pi spawn (e.g. -e ~/ss/superpowers) via F6 → Settings → "Pi extra args (pi backend)", or AGENT_TUI_PI_EXTRA_ARGS. Built-in args (--mode rpc, --session, --model, --thinking) always come first; other backends are unaffected.`
- `CHANGELOG.md`: new `## [Unreleased] - 2026-12-03` section, `### Added` entry summarizing the feature (config field, env fallback, settings row/modal, append-only semantics).

- [ ] **Step 2: Full gate**

Run: `bash scripts/smoke-live.sh`
Expected: fmt/clippy/tests all green; live probes pass for installed CLIs (pi probe covers the changed spawn path end-to-end).

- [ ] **Step 3: Manual probe (pi backend only)**

Run: `AGENT_TUI_PI_EXTRA_ARGS="-e ~/ss/superpowers" ./dist/agent-tui` (or the installed binary); open F6 → Settings, confirm the row shows `(none)` (env fallback is not mirrored into the row label — acceptable, it takes effect at spawn), type a value in the row via Enter, confirm it persists to `~/.config/agent-tui/config.json`. Then start/switch a pi agent and confirm the spawned `pi` accepts the flag (no spawn error toast).

- [ ] **Step 4: Commit**

```bash
git add README.md CHANGELOG.md
git commit -m "docs: pi extra startup args (settings row, env fallback, changelog)"
```
