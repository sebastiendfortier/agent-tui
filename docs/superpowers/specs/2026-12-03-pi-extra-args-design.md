# Pi extra startup args — design

Date: 2026-12-03
Status: short design (small change), approved in conversation.

## Intent

Users of the `pi` backend want to append their own CLI flags when agent-tui
spawns `pi --mode rpc …` — e.g. `-e ~/ss/superpowers` — without touching or
displacing the arguments agent-tui already passes. Other backends stay
untouched.

## Goals

- Keep every existing spawn argument; extra args are appended **after** them.
- Configurable from the Settings tab of the Customizations modal (visible,
  editable, persisted to `config.json`).
- Backward compatible: missing field in existing configs → empty string,
  behavior unchanged.

## Non-goals

- No extra-args support for claude/codex/cursor/opencode/agy (explicit
  follow-up).
- No per-workspace or per-session scoping; one global value.
- No validation that flags are legal for the installed pi version (the
  spawned process reports failures; that is acceptable).

## Constraints

- Config is serde-default `AppConfig`; new field must deserialize as empty
  when absent (existing tests assert legacy configs load).
- All production spawns funnel through `AgentHandle::spawn`
  (`src/backend.rs`), which is the only place `PiClient::spawn` is called in
  production — the seam is already unified.
- Settings tab rows are index-driven (`idx 0..8` in `src/main.rs`); adding a
  row means incrementing the length and adding an arm.

## Approaches

1. **Config field `pi_extra_args: String` + settings row + text-input modal**
   (chosen). Small, matches existing patterns: `default_model` for the field,
   `RenameConversation` for the input modal, env fallback
   `AGENT_TUI_PI_EXTRA_ARGS` mirroring `AGENT_TUI_DEFAULT_MODEL`.
2. Env var only. Zero UI, but invisible in the TUI and easy to forget; user
   asked for the settings tab.
3. Free-form argv JSON in config. More expressive (per-token quoting) for a
   value that is realistically "a flag or two"; whitespace split is enough.

## Design

- `AppConfig.pi_extra_args: String` (default `""`). Env fallback:
  `AGENT_TUI_PI_EXTRA_ARGS` used when the config field is empty.
- Parse helper (unit-testable, in `config.rs` or `app.rs`):
  `split_whitespace()` → for each token, if it starts with `~` or `~/`,
  replace that leading `~` with the home dir (string level, so `~` and
  `~/x` both work) → `Vec<String>`. Empty/whitespace-only input → `vec![]`.
- `AgentHandle::spawn` gains `pi_extra_args: &[String]`. Only the
  `BackendKind::Pi` arm passes them on to
  `PiClient::spawn(bin, cwd, session, model, thinking, extra_args)`;
  `PiClient::spawn` appends them after the built-in args. Other arms ignore
  the param.
- Call sites (5 in `src/main.rs`): pass
  `app.pi_extra_args()` (helper on `App` that resolves config field → env
  fallback and parses). Pre-spawn in `main.rs` (before `App` exists)
  resolves directly from env/config.
- Settings tab: new last row `"Pi extra args"` showing the value
  (truncated) or `(none)`. Enter opens a text-input modal prefilled with the
  current value; Enter saves to config (and persists), Esc cancels. Reuse the
  `RenameConversation` modal shape via a small new `ActiveModal` variant
  (e.g. `EditConfigText { field, input }` with a one-variant `target`
  enum, or a plain `String` field). Row length 8 → 9 in the Up/Down
  handlers.
- Tests: parse helper (empty, multi-token, `~` expansion, no-home fallback);
  config round-trip includes the new field; legacy config without the field
  still loads (extend existing test).

## Left to the builder

- Exact modal variant shape (keep it minimal, mirror `RenameConversation`).
- Where the parse helper lives (`config.rs` next to the field is fine).
- Toast on save, consistent with other settings rows.
