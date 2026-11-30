use crate::app::AgentMode;
use crate::config::PermissionPolicy;
use crate::pi::rpc::{find_pi_binary, is_shell_env_noise, ModelInfo, PiClient, PiState, RpcEvent};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, Mutex};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    #[default]
    Pi,
    Agy,
    OpenCode,
    Cursor,
    Claude,
    Codex,
}

/// Real capabilities exposed by a specific CLI backend.
/// Used to drive the New Conversation modal, live composer/top-bar pills,
/// slash command completions, command palette, and CLI flag translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendCapabilities {
    pub permissions: &'static [PermissionPolicy],
    pub modes: &'static [AgentMode],
    pub thinking_levels: &'static [&'static str],
    pub supports_compact: bool,
    pub supports_steer: bool,
    pub supports_session_rename: bool,
    pub supports_pi_commands: bool,
    /// Worktree isolation is always enabled in git repos regardless of backend.
    pub worktree_always_on: bool,
}

impl BackendCapabilities {
    pub fn supports_permissions(&self) -> bool {
        !self.permissions.is_empty()
    }

    pub fn supports_permission(&self, policy: PermissionPolicy) -> bool {
        self.permissions.contains(&policy)
    }

    pub fn clamp_permission(&self, policy: PermissionPolicy) -> PermissionPolicy {
        if self.permissions.contains(&policy) {
            policy
        } else {
            self.permissions
                .first()
                .copied()
                .unwrap_or(PermissionPolicy::FullAuto)
        }
    }

    pub fn next_permission(
        &self,
        current: PermissionPolicy,
        forward: bool,
    ) -> Option<PermissionPolicy> {
        if self.permissions.is_empty() {
            return None;
        }
        let idx = self
            .permissions
            .iter()
            .position(|&p| p == current)
            .unwrap_or(0);
        let next = if forward {
            (idx + 1) % self.permissions.len()
        } else if idx == 0 {
            self.permissions.len() - 1
        } else {
            idx - 1
        };
        Some(self.permissions[next])
    }

    pub fn supports_thinking(&self) -> bool {
        !self.thinking_levels.is_empty()
    }

    pub fn clamp_thinking(&self, level: &str) -> Option<&'static str> {
        if self.thinking_levels.is_empty() {
            return None;
        }
        self.thinking_levels
            .iter()
            .copied()
            .find(|&l| l.eq_ignore_ascii_case(level))
            .or_else(|| {
                // Default to "medium" if available, otherwise first supported level
                self.thinking_levels
                    .iter()
                    .copied()
                    .find(|&l| l == "medium" || l == "on")
                    .or_else(|| self.thinking_levels.first().copied())
            })
    }

    #[allow(dead_code)]
    pub fn next_thinking(&self, current: &str, forward: bool) -> Option<&'static str> {
        if self.thinking_levels.is_empty() {
            return None;
        }
        let idx = self
            .thinking_levels
            .iter()
            .position(|&l| l.eq_ignore_ascii_case(current))
            .unwrap_or(0);
        let next = if forward {
            (idx + 1) % self.thinking_levels.len()
        } else if idx == 0 {
            self.thinking_levels.len() - 1
        } else {
            idx - 1
        };
        Some(self.thinking_levels[next])
    }

    pub fn clamp_mode(&self, mode: AgentMode) -> AgentMode {
        if self.modes.contains(&mode) {
            mode
        } else {
            self.modes.first().copied().unwrap_or(AgentMode::Agent)
        }
    }

    pub fn next_mode(&self, current: AgentMode, forward: bool) -> AgentMode {
        if self.modes.is_empty() {
            return current;
        }
        let idx = self.modes.iter().position(|&m| m == current).unwrap_or(0);
        let next = if forward {
            (idx + 1) % self.modes.len()
        } else if idx == 0 {
            self.modes.len() - 1
        } else {
            idx - 1
        };
        self.modes[next]
    }
}

impl BackendKind {
    pub const ALL: [BackendKind; 6] = [
        BackendKind::Pi,
        BackendKind::Agy,
        BackendKind::OpenCode,
        BackendKind::Cursor,
        BackendKind::Claude,
        BackendKind::Codex,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Pi => "pi (Pi Coding Agent)",
            Self::Agy => "agy-cli (Antigravity ACP)",
            Self::OpenCode => "opencode",
            Self::Cursor => "cursor-agent (Cursor CLI)",
            Self::Claude => "claude (Claude Code)",
            Self::Codex => "codex (OpenAI Codex)",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::Agy => "agy",
            Self::OpenCode => "oc",
            Self::Cursor => "cur",
            Self::Claude => "cld",
            Self::Codex => "cdx",
        }
    }

    pub fn parse_name(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "pi" | "pi-agent" => Some(Self::Pi),
            "agy" | "agy-cli" | "antigravity" => Some(Self::Agy),
            "opencode" | "oc" => Some(Self::OpenCode),
            "cursor" | "cursor-agent" | "agent" => Some(Self::Cursor),
            "claude" | "claude-code" | "cld" => Some(Self::Claude),
            "codex" | "cdx" => Some(Self::Codex),
            _ => None,
        }
    }

    pub fn capabilities(self) -> BackendCapabilities {
        const ALL_PERMS: &[PermissionPolicy] = &[
            PermissionPolicy::FullAuto,
            PermissionPolicy::Ask,
            PermissionPolicy::ReadOnly,
        ];
        const AUTO_ASK_PERMS: &[PermissionPolicy] =
            &[PermissionPolicy::FullAuto, PermissionPolicy::Ask];
        const ALL_MODES: &[AgentMode] = &[AgentMode::Agent, AgentMode::Plan, AgentMode::Ask];
        const PI_THINKING: &[&str] = &["off", "minimal", "low", "medium", "high"];
        const CLAUDE_THINKING: &[&str] = &["off", "low", "medium", "high"];
        const CODEX_THINKING: &[&str] = &["low", "medium", "high", "xhigh"];
        const OPENCODE_THINKING: &[&str] = &["off", "on"];

        match self {
            Self::Pi => BackendCapabilities {
                permissions: &[],
                modes: ALL_MODES,
                thinking_levels: PI_THINKING,
                supports_compact: true,
                supports_steer: true,
                supports_session_rename: true,
                supports_pi_commands: true,
                worktree_always_on: true,
            },
            Self::Agy => BackendCapabilities {
                permissions: ALL_PERMS,
                // Antigravity sessions expose `auto` and `plan`. There is no `ask` mode.
                modes: &[AgentMode::Agent, AgentMode::Plan],
                // Effort is encoded directly in `agy-cli models` IDs (e.g. gemini-4-neon-high)
                thinking_levels: &[],
                supports_compact: false,
                supports_steer: false,
                supports_session_rename: false,
                supports_pi_commands: false,
                worktree_always_on: true,
            },
            Self::Cursor => BackendCapabilities {
                permissions: AUTO_ASK_PERMS,
                modes: ALL_MODES,
                // Effort/thinking is encoded in `cursor-agent --list-models` IDs
                thinking_levels: &[],
                supports_compact: false,
                supports_steer: false,
                supports_session_rename: false,
                supports_pi_commands: false,
                worktree_always_on: true,
            },
            Self::Claude => BackendCapabilities {
                permissions: ALL_PERMS,
                modes: ALL_MODES,
                thinking_levels: CLAUDE_THINKING,
                supports_compact: false,
                supports_steer: false,
                supports_session_rename: false,
                supports_pi_commands: false,
                worktree_always_on: true,
            },
            Self::Codex => BackendCapabilities {
                permissions: ALL_PERMS,
                modes: ALL_MODES,
                thinking_levels: CODEX_THINKING,
                supports_compact: false,
                supports_steer: false,
                supports_session_rename: false,
                supports_pi_commands: false,
                worktree_always_on: true,
            },
            Self::OpenCode => BackendCapabilities {
                permissions: AUTO_ASK_PERMS,
                modes: ALL_MODES,
                thinking_levels: OPENCODE_THINKING,
                supports_compact: false,
                supports_steer: false,
                supports_session_rename: false,
                supports_pi_commands: false,
                worktree_always_on: true,
            },
        }
    }

    /// Human-readable translation of how `policy` is enforced by this backend.
    pub fn permission_translation(self, policy: PermissionPolicy) -> &'static str {
        match (self, policy) {
            (Self::Agy, PermissionPolicy::FullAuto) => "ACP auto-approve",
            (Self::Agy, PermissionPolicy::Ask) => "ACP confirm prompt",
            (Self::Agy, PermissionPolicy::ReadOnly) => "ACP deny tools",
            (Self::Cursor, PermissionPolicy::FullAuto) => "--force",
            (Self::Cursor, PermissionPolicy::Ask) => "default",
            (Self::Claude, PermissionPolicy::FullAuto) => "--permission-mode bypassPermissions",
            (Self::Claude, PermissionPolicy::Ask) => "--permission-mode default",
            (Self::Claude, PermissionPolicy::ReadOnly) => "--permission-mode plan",
            (Self::Codex, PermissionPolicy::FullAuto) => "--full-auto",
            (Self::Codex, PermissionPolicy::Ask) => "default",
            (Self::Codex, PermissionPolicy::ReadOnly) => "--sandbox read-only",
            (Self::OpenCode, PermissionPolicy::FullAuto) => "--auto",
            (Self::OpenCode, PermissionPolicy::Ask) => "default",
            _ => "not supported",
        }
    }

    /// Thinking levels the active model actually accepts.
    /// Qwen on iHub/SG rejects Pi's `minimal` and expects `low`, `medium`, or `high`.
    pub fn thinking_levels_for(self, model_id: &str) -> &'static [&'static str] {
        const QWEN: &[&str] = &["low", "medium", "high"];
        const QWEN_WITH_OFF: &[&str] = &["off", "low", "medium", "high"];
        const AGY: &[&str] = &["low", "medium", "high", "xhigh"];
        if self == Self::Agy {
            let id = model_id.to_ascii_lowercase();
            // iHub Qwen and North Mini do not advertise `thought_level`.
            if id.contains("qwen") || id.contains("north-mini") {
                return &[];
            }
            return AGY;
        }
        if model_id.to_ascii_lowercase().contains("qwen") {
            return match self {
                Self::Pi => QWEN,
                Self::OpenCode => QWEN_WITH_OFF,
                _ => self.capabilities().thinking_levels,
            };
        }
        self.capabilities().thinking_levels
    }

    /// Short explanation shown when a backend encodes thinking in model IDs rather than a separate knob.
    pub fn thinking_unavailable_note(self) -> &'static str {
        match self {
            Self::Agy => "not offered for this model",
            Self::Cursor => "set effort= in the model id",
            _ => "not supported",
        }
    }
}

/// Curated fallback models for a backend when live CLI discovery is unavailable or not yet loaded.
pub fn default_models_for_backend(kind: BackendKind) -> Vec<ModelInfo> {
    let mk = |id: &str, name: &str, provider: &str, reasoning: bool| ModelInfo {
        id: id.to_string(),
        name: name.to_string(),
        provider: provider.to_string(),
        reasoning,
        context_window: 0,
        max_tokens: 0,
    };
    match kind {
        BackendKind::Pi => Vec::new(),
        BackendKind::Agy => vec![mk("agy-default", "Antigravity Default", "agy", true)],
        BackendKind::Cursor => vec![mk("auto", "Auto (default)", "cursor", true)],
        BackendKind::Claude => vec![
            mk("default", "Claude Default", "claude", true),
            mk("sonnet", "Claude Sonnet", "claude", true),
            mk("opus", "Claude Opus", "claude", true),
            mk("haiku", "Claude Haiku", "claude", false),
        ],
        BackendKind::Codex => vec![
            mk("default", "Codex Default", "codex", true),
            mk("gpt-5.3-codex", "GPT-5.3 Codex", "codex", true),
            mk("gpt-5.2-codex", "GPT-5.2 Codex", "codex", true),
            mk("o3", "OpenAI o3", "codex", true),
            mk("o4-mini", "OpenAI o4-mini", "codex", true),
        ],
        BackendKind::OpenCode => vec![mk("default", "OpenCode Default", "opencode", true)],
    }
}

fn strip_ansi_and_zw(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for ch in chars.by_ref() {
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        if matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}') {
            continue;
        }
        out.push(c);
    }
    out
}

/// Pull Antigravity's `thought_level` select from a session result or config update.
/// `None` means this message is not a config payload. `Some` with an empty list
/// means the current model does not offer thinking effort.
pub fn thought_levels_from_acp(val: &Value) -> Option<(Vec<String>, String)> {
    let options = val
        .get("result")
        .and_then(|r| r.get("configOptions"))
        .or_else(|| val.pointer("/params/update/configOptions"));
    let is_config = val
        .pointer("/params/update/sessionUpdate")
        .and_then(|s| s.as_str())
        == Some("config_option_update")
        || val
            .get("result")
            .and_then(|r| r.get("configOptions"))
            .is_some();
    if !is_config {
        return None;
    }
    let arr = options.and_then(|v| v.as_array())?;
    for opt in arr {
        if opt.get("id").and_then(|v| v.as_str()) != Some("thought_level") {
            continue;
        }
        let current = opt
            .get("currentValue")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let levels = opt
            .get("options")
            .and_then(|v| v.as_array())
            .map(|opts| {
                opts.iter()
                    .filter_map(|o| o.get("value").and_then(|v| v.as_str()).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        return Some((levels, current));
    }
    Some((Vec::new(), String::new()))
}

/// Current Antigravity session mode, when this message carries config options.
pub fn agy_mode_from_acp(val: &Value) -> Option<String> {
    let options = val
        .get("result")
        .and_then(|r| r.get("configOptions"))
        .or_else(|| val.pointer("/params/update/configOptions"))?;
    let arr = options.as_array()?;
    for opt in arr {
        if opt.get("id").and_then(|v| v.as_str()) == Some("mode") {
            return opt
                .get("currentValue")
                .and_then(|v| v.as_str())
                .map(str::to_string);
        }
    }
    None
}

/// Parse stdout of `agy-cli models` (`<id>\t<Display Name>` lines).
pub fn parse_agy_models_output(raw: &str) -> Vec<ModelInfo> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let clean = strip_ansi_and_zw(line);
        let trimmed = clean.trim();
        if trimmed.is_empty()
            || is_shell_env_noise(trimmed)
            || trimmed.starts_with("Fetching ")
            || trimmed.starts_with("Available ")
        {
            continue;
        }
        if let Some((id, name)) = trimmed.split_once('\t') {
            let id = id.trim();
            let name = name.trim();
            if !id.is_empty() && !id.contains(' ') {
                let low = id.to_lowercase();
                let reasoning = low.contains("high")
                    || low.contains("medium")
                    || low.contains("low")
                    || low.contains("think")
                    || low.contains("neon")
                    || low.contains("opus")
                    || low.contains("sonnet");
                out.push(ModelInfo {
                    id: id.to_string(),
                    name: if name.is_empty() {
                        id.to_string()
                    } else {
                        name.to_string()
                    },
                    provider: "agy".to_string(),
                    reasoning,
                    context_window: 0,
                    max_tokens: 0,
                });
            }
        }
    }
    collapse_agy_effort_variants(out)
}

/// `agy-cli models` lists one row per effort (`gemini-4-neon-high`). The session
/// uses the base id and a separate thinking level, so keep one row per model.
fn collapse_agy_effort_variants(models: Vec<ModelInfo>) -> Vec<ModelInfo> {
    const SUFFIXES: &[&str] = &["-xhigh", "-high", "-medium", "-low"];
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for model in &models {
        let base = effort_base(&model.id, SUFFIXES);
        *counts.entry(base).or_default() += 1;
    }
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for model in models {
        let base = effort_base(&model.id, SUFFIXES);
        if counts.get(&base).copied().unwrap_or(0) < 2 {
            out.push(model);
            continue;
        }
        if !seen.insert(base.clone()) {
            continue;
        }
        let name = strip_effort_label(&model.name);
        out.push(ModelInfo {
            id: base,
            name,
            ..model
        });
    }
    out
}

fn effort_base(id: &str, suffixes: &[&str]) -> String {
    suffixes
        .iter()
        .find_map(|suffix| id.strip_suffix(suffix))
        .unwrap_or(id)
        .to_string()
}

fn strip_effort_label(name: &str) -> String {
    const TAILS: &[&str] = &[" (XHigh)", " (Extra)", " (High)", " (Medium)", " (Low)"];
    for tail in TAILS {
        if let Some(stripped) = name.strip_suffix(tail) {
            return stripped.to_string();
        }
    }
    name.to_string()
}

/// Parse stdout of `cursor-agent --list-models` (`<id> - <Display Name>` lines).
pub fn parse_cursor_models_output(raw: &str) -> Vec<ModelInfo> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let clean = strip_ansi_and_zw(line);
        let trimmed = clean.trim();
        if trimmed.is_empty()
            || is_shell_env_noise(trimmed)
            || trimmed.starts_with("Available ")
            || trimmed.starts_with("Loading ")
        {
            continue;
        }
        if let Some((id, name)) = trimmed.split_once(" - ") {
            let id = id.trim();
            let name = name.trim();
            if !id.is_empty() && !id.contains(' ') {
                let low = id.to_lowercase();
                let reasoning = low.contains("think")
                    || low.contains("codex")
                    || low.contains("high")
                    || low.contains("medium")
                    || low.contains("low")
                    || low == "auto";
                out.push(ModelInfo {
                    id: id.to_string(),
                    name: if name.is_empty() {
                        id.to_string()
                    } else {
                        name.to_string()
                    },
                    provider: "cursor".to_string(),
                    reasoning,
                    context_window: 0,
                    max_tokens: 0,
                });
            }
        }
    }
    out
}

fn configured_opencode_model_ids(bin: &Path) -> HashSet<String> {
    let mut ids = HashSet::new();
    let config = std::env::var("OPENCODE_CONFIG")
        .ok()
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| {
            bin.parent()
                .and_then(|p| p.parent())
                .map(|root| root.join("share/opencode/opencode.json"))
                .filter(|p| p.is_file())
        });
    let Some(path) = config else {
        return ids;
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return ids;
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return ids;
    };
    let Some(providers) = value.get("providers").and_then(|p| p.as_object()) else {
        return ids;
    };
    for (provider, body) in providers {
        let Some(models) = body.get("models").and_then(|m| m.as_object()) else {
            continue;
        };
        for model_id in models.keys() {
            ids.insert(format!("{provider}/{model_id}"));
        }
    }
    ids
}

/// Qwen on OpenCode takes effort as a model variant (`id#low`), not only the on/off flag.
fn opencode_model_with_effort(model_id: &str, thinking: Option<&str>) -> String {
    let base = model_id.split('#').next().unwrap_or(model_id);
    let qwen = base.to_ascii_lowercase().contains("qwen");
    match thinking {
        Some(level @ ("low" | "medium" | "high")) if qwen => format!("{base}#{level}"),
        _ => base.to_string(),
    }
}

/// Discover models supported by a given backend CLI (blocking; call from `spawn_blocking`).
pub fn discover_backend_models(kind: BackendKind) -> Vec<ModelInfo> {
    match kind {
        BackendKind::Agy => {
            if let Ok(bin) = find_backend_binary(BackendKind::Agy, None) {
                if let Ok(out) = std::process::Command::new(bin)
                    .arg("models")
                    .stdin(Stdio::null())
                    .output()
                {
                    if out.status.success() {
                        let parsed = parse_agy_models_output(&String::from_utf8_lossy(&out.stdout));
                        if !parsed.is_empty() {
                            return parsed;
                        }
                    }
                }
            }
            default_models_for_backend(BackendKind::Agy)
        }
        BackendKind::Cursor => {
            if let Ok(bin) = find_backend_binary(BackendKind::Cursor, None) {
                if let Ok(out) = std::process::Command::new(bin)
                    .arg("--list-models")
                    .stdin(Stdio::null())
                    .output()
                {
                    if out.status.success() {
                        let parsed =
                            parse_cursor_models_output(&String::from_utf8_lossy(&out.stdout));
                        if !parsed.is_empty() {
                            return parsed;
                        }
                    }
                }
            }
            default_models_for_backend(BackendKind::Cursor)
        }
        BackendKind::OpenCode => {
            if let Ok(bin) = find_backend_binary(BackendKind::OpenCode, None) {
                if let Ok(out) = std::process::Command::new(&bin)
                    .arg("models")
                    .stdin(Stdio::null())
                    .output()
                {
                    if out.status.success() {
                        let configured = configured_opencode_model_ids(&bin);
                        let mut list = Vec::new();
                        for line in String::from_utf8_lossy(&out.stdout).lines() {
                            let clean = strip_ansi_and_zw(line);
                            let t = clean.trim();
                            if t.is_empty() || is_shell_env_noise(t) || t.contains(' ') {
                                continue;
                            }
                            let wired = configured.is_empty() || configured.contains(t);
                            let name = if wired {
                                t.to_string()
                            } else {
                                format!("{t}  (not configured)")
                            };
                            list.push(ModelInfo {
                                id: t.to_string(),
                                name,
                                provider: "opencode".to_string(),
                                reasoning: t.to_ascii_lowercase().contains("qwen")
                                    || t.contains("think"),
                                context_window: 0,
                                max_tokens: 0,
                            });
                        }
                        list.sort_by(|a, b| {
                            (
                                !configured.contains(&a.id),
                                a.name.contains("not configured"),
                                a.id.clone(),
                            )
                                .cmp(&(
                                    !configured.contains(&b.id),
                                    b.name.contains("not configured"),
                                    b.id.clone(),
                                ))
                        });
                        if !list.is_empty() {
                            return list;
                        }
                    }
                }
            }
            default_models_for_backend(BackendKind::OpenCode)
        }
        BackendKind::Claude | BackendKind::Codex | BackendKind::Pi => {
            default_models_for_backend(kind)
        }
    }
}

pub fn find_backend_binary(kind: BackendKind, explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if p.exists() {
            return Ok(p.to_path_buf());
        }
        anyhow::bail!("Specified binary does not exist: {}", p.display());
    }

    match kind {
        BackendKind::Pi => find_pi_binary(None).or_else(|_| {
            find_in_path_or_extra(&["pi"]).context("Could not find `pi` on PATH or as a shell stub")
        }),
        BackendKind::Agy => find_in_path_or_extra(&["agy-cli", "agy"])
            .context("Could not find `agy-cli` or `agy` on PATH or as a shell stub"),
        BackendKind::OpenCode => find_in_path_or_extra(&["opencode"])
            .context("Could not find `opencode` on PATH or as a shell stub"),
        BackendKind::Cursor => find_user_or_path_bins(
            &["cursor-agent"],
            &[".local/bin/cursor-agent", ".local/bin/agent"],
        )
        .context("Could not find `cursor-agent` on PATH or ~/.local/bin/cursor-agent"),
        BackendKind::Claude => {
            find_user_or_path_bins(&["claude"], &[".local/bin/claude", ".claude/local/claude"])
                .context("Could not find `claude` (Claude Code CLI) on PATH or ~/.local/bin")
        }
        BackendKind::Codex => {
            find_user_or_path_bins(&["codex"], &[".local/bin/codex", ".cargo/bin/codex"])
                .context("Could not find `codex` (OpenAI Codex CLI) on PATH or ~/.local/bin")
        }
    }
}

fn find_in_path_or_extra(bins: &[&str]) -> Option<PathBuf> {
    for bin in bins {
        if let Some(p) = find_on_path(bin) {
            return Some(p);
        }
    }
    if let Ok(extra) = std::env::var("AGENT_TUI_EXTRA_BIN_DIRS") {
        for dir in std::env::split_paths(&extra) {
            for bin in bins {
                let p = dir.join(bin);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    // Shell functions such as SSM lazy stubs (`agy`, `pi`, `opencode`) are not
    // on PATH. Resolve the package `bin/` they load.
    for bin in bins {
        if let Some(p) = shell_stub_binary(bin) {
            return Some(p);
        }
    }
    None
}

/// Real executable behind a shell stub, if `~/.profile.d/interactive/conf.d/*.sh`
/// registers one (SSM `r.load.dot` lazy commands).
pub(crate) fn shell_stub_binary(name: &str) -> Option<PathBuf> {
    shell_stub_index().get(name).cloned()
}

fn shell_stub_index() -> &'static HashMap<String, PathBuf> {
    static INDEX: OnceLock<HashMap<String, PathBuf>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut map = HashMap::new();
        let Some(home) = dirs::home_dir() else {
            return map;
        };
        let dir = home.join(".profile.d/interactive/conf.d");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return map;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("sh") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for (cmd, bin) in resolve_ssm_stub_bins(&text) {
                map.entry(cmd).or_insert(bin);
            }
        }
        map
    })
}

/// Parse SSM-style lazy stubs and return `(command, executable)` pairs whose
/// package `bin/` or `all/bin/` actually contains the command.
pub(crate) fn resolve_ssm_stub_bins(src: &str) -> Vec<(String, PathBuf)> {
    let mut vars: HashMap<String, String> = HashMap::new();
    let mut loads: Vec<(String, String)> = Vec::new();
    for raw in src.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((name, value)) = parse_double_quoted_assign(line) {
            if name.starts_with('[') {
                let cmd = name.trim_matches(|c| c == '[' || c == ']').to_string();
                if !cmd.is_empty() {
                    loads.push((cmd, value));
                }
            } else if is_shell_name(&name) {
                vars.insert(name, expand_shell_vars(&value, &vars));
            }
        }
    }

    let mut out = Vec::new();
    for (cmd, load) in loads {
        let expanded = expand_shell_vars(&load, &vars);
        let Some(pkg) = r_load_dot_path(&expanded) else {
            continue;
        };
        let pkg = PathBuf::from(pkg);
        for candidate in [
            pkg.join("bin").join(&cmd),
            pkg.join("all").join("bin").join(&cmd),
        ] {
            if candidate.is_file() {
                out.push((cmd, candidate));
                break;
            }
        }
    }
    out
}

fn is_shell_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c == '_' || c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// `NAME="value"` or `[cmd]="value"`, with simple backslash escapes inside quotes.
fn parse_double_quoted_assign(line: &str) -> Option<(String, String)> {
    let eq = line.find('=')?;
    let name = line[..eq].trim();
    let mut rest = line[eq + 1..].trim_start();
    if !rest.starts_with('"') {
        return None;
    }
    rest = &rest[1..];
    let mut value = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                value.push(n);
            }
            continue;
        }
        if c == '"' {
            return Some((name.to_string(), value));
        }
        value.push(c);
    }
    None
}

fn expand_shell_vars(input: &str, vars: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        if chars.peek() == Some(&'{') {
            chars.next();
            let mut name = String::new();
            for n in chars.by_ref() {
                if n == '}' {
                    break;
                }
                name.push(n);
            }
            if let Some(v) = vars.get(&name) {
                out.push_str(v);
            }
            continue;
        }
        let mut name = String::new();
        while let Some(n) = chars.peek().copied() {
            if n == '_' || n.is_ascii_alphanumeric() {
                name.push(n);
                chars.next();
            } else {
                break;
            }
        }
        if name.is_empty() {
            out.push('$');
        } else if let Some(v) = vars.get(&name) {
            out.push_str(v);
        }
    }
    out
}

fn r_load_dot_path(load: &str) -> Option<&str> {
    let tokens: Vec<&str> = load.split_whitespace().collect();
    let idx = tokens.iter().position(|t| *t == "r.load.dot")?;
    let raw = tokens.get(idx + 1)?;
    let path = raw.trim_matches(|c| c == '"' || c == '\'' || c == ';');
    if path.is_empty() || path.starts_with('$') {
        None
    } else {
        Some(path)
    }
}

fn find_user_or_path_bins(bins: &[&str], home_rel: &[&str]) -> Option<PathBuf> {
    if let Some(p) = find_in_path_or_extra(bins) {
        return Some(p);
    }
    if let Some(home) = dirs::home_dir() {
        for rel in home_rel {
            let p = home.join(rel);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Return all backends actually present on PATH (or `AGENT_TUI_EXTRA_BIN_DIRS` / standard user dirs).
pub fn detect_installed_backends() -> Vec<BackendKind> {
    BackendKind::ALL
        .into_iter()
        .filter(|&k| find_backend_binary(k, None).is_ok())
        .collect()
}

/// Return available backends for the UI picker (falls back to `[Pi]` if none detected).
pub fn detect_available_backends() -> Vec<BackendKind> {
    let found = detect_installed_backends();
    if found.is_empty() {
        vec![BackendKind::Pi]
    } else {
        found
    }
}

/// Choose the startup backend cleanly:
/// 1. Explicit `--backend` flag (always honored).
/// 2. `AGENT_TUI_DEFAULT_BACKEND` env var (if installed).
/// 3. Configured `default_backend` (if installed).
/// 4. First installed CLI on PATH (`claude`, `codex`, `cursor`, `opencode`, `agy`, `pi`).
pub fn resolve_startup_backend(
    explicit: Option<BackendKind>,
    env_default: Option<BackendKind>,
    config_default: BackendKind,
    installed: &[BackendKind],
) -> Result<BackendKind> {
    if let Some(b) = explicit {
        return Ok(b);
    }
    if let Some(b) = env_default {
        if installed.contains(&b) {
            return Ok(b);
        }
    }
    if installed.contains(&config_default) {
        return Ok(config_default);
    }
    // Prefer widely available public CLIs first if default isn't installed
    let priority = [
        BackendKind::Claude,
        BackendKind::Codex,
        BackendKind::Cursor,
        BackendKind::OpenCode,
        BackendKind::Agy,
        BackendKind::Pi,
    ];
    for b in priority {
        if installed.contains(&b) {
            return Ok(b);
        }
    }
    anyhow::bail!(
        "No supported agent CLI found on PATH.\n\
         Install any of: `claude` (Claude Code), `codex` (OpenAI Codex), `cursor-agent`, `opencode`, `agy-cli`, or `pi`.\n\
         Or pass `--backend <name> --pi-bin /path/to/cli`."
    )
}

/// Cycle cleanly through only the available backends.
pub fn cycle_available_backend(
    current: BackendKind,
    available: &[BackendKind],
    forward: bool,
) -> BackendKind {
    if available.is_empty() {
        return current;
    }
    let idx = available.iter().position(|&k| k == current).unwrap_or(0);
    let next_idx = if forward {
        (idx + 1) % available.len()
    } else if idx == 0 {
        available.len() - 1
    } else {
        idx - 1
    };
    available[next_idx]
}

fn find_on_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var("PATH").ok()?;
    std::env::split_paths(&path_var)
        .map(|d| d.join(bin))
        .find(|p| p.is_file())
}

/// Unified client handle across all 4 supported CLIs.
pub enum AgentHandle {
    Pi(PiClient),
    Acp(AcpClient),
    StreamCli(StreamCliClient),
}

impl AgentHandle {
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn(
        kind: BackendKind,
        explicit_bin: Option<&Path>,
        cwd: &Path,
        session: Option<&str>,
        model: Option<&str>,
        thinking: Option<&str>,
        permission_policy: PermissionPolicy,
        session_key: String,
        event_tx: mpsc::UnboundedSender<(String, RpcEvent)>,
    ) -> Result<(Self, PathBuf)> {
        let bin = find_backend_binary(kind, explicit_bin)?;
        match kind {
            BackendKind::Pi => {
                let (client, mut rx) =
                    PiClient::spawn(bin.clone(), cwd, session, model, thinking).await?;
                let _ = client.get_state().await;
                let _ = client.get_available_models().await;
                let _ = client.get_commands().await;
                tokio::spawn(async move {
                    while let Some(ev) = rx.recv().await {
                        if event_tx.send((session_key.clone(), ev)).is_err() {
                            break;
                        }
                    }
                });
                Ok((AgentHandle::Pi(client), bin))
            }
            BackendKind::Agy => {
                let client = AcpClient::spawn(
                    bin.clone(),
                    cwd,
                    model,
                    permission_policy,
                    session_key,
                    event_tx,
                )
                .await?;
                Ok((AgentHandle::Acp(client), bin))
            }
            BackendKind::OpenCode
            | BackendKind::Cursor
            | BackendKind::Claude
            | BackendKind::Codex => {
                let client = StreamCliClient::new(
                    kind,
                    bin.clone(),
                    cwd.to_path_buf(),
                    model.map(|s| s.to_string()),
                    session.map(|s| s.to_string()),
                    thinking.map(|s| s.to_string()),
                    AgentMode::Agent,
                    permission_policy,
                    session_key,
                    event_tx,
                );
                client.emit_initial_state();
                Ok((AgentHandle::StreamCli(client), bin))
            }
        }
    }

    pub async fn prompt(&self, message: &str) -> Result<()> {
        match self {
            Self::Pi(c) => c.prompt(message).await,
            Self::Acp(c) => c.prompt(message).await,
            Self::StreamCli(c) => c.prompt(message).await,
        }
    }

    pub async fn steer(&self, message: &str) -> Result<()> {
        match self {
            Self::Pi(c) => c.steer(message).await,
            Self::Acp(c) => c.prompt(message).await,
            Self::StreamCli(c) => c.prompt(message).await,
        }
    }

    pub async fn abort(&self) -> Result<()> {
        match self {
            Self::Pi(c) => c.abort().await,
            Self::Acp(c) => c.cancel().await,
            Self::StreamCli(c) => c.abort().await,
        }
    }

    pub async fn set_model(&self, provider: &str, model_id: &str) -> Result<()> {
        match self {
            Self::Pi(c) => c.set_model(provider, model_id).await,
            Self::Acp(c) => c.set_model(model_id).await,
            Self::StreamCli(c) => {
                c.set_model(model_id.to_string()).await;
                Ok(())
            }
        }
    }

    pub async fn set_thinking_level(&self, level: &str) -> Result<()> {
        match self {
            Self::Pi(c) => c.set_thinking_level(level).await,
            Self::Acp(c) => c.set_thinking_level(level).await,
            Self::StreamCli(c) => {
                c.set_thinking_level(level.to_string()).await;
                Ok(())
            }
        }
    }

    pub async fn set_mode(&self, mode: AgentMode) {
        match self {
            Self::StreamCli(c) => c.set_mode(mode).await,
            Self::Acp(c) => {
                if let Err(e) = c.set_mode(mode).await {
                    let _ = c.event_tx.send((
                        c.session_key.clone(),
                        RpcEvent::Stderr(format!("Mode switch failed: {e}")),
                    ));
                }
            }
            Self::Pi(_) => {}
        }
    }

    pub async fn compact(&self) -> Result<()> {
        match self {
            Self::Pi(c) => c.compact().await,
            Self::Acp(_) | Self::StreamCli(_) => Ok(()),
        }
    }

    pub async fn set_session_name(&self, name: &str) -> Result<()> {
        match self {
            Self::Pi(c) => c.set_session_name(name).await,
            Self::Acp(_) | Self::StreamCli(_) => Ok(()),
        }
    }

    pub async fn get_state(&self) -> Result<()> {
        match self {
            Self::Pi(c) => c.get_state().await,
            Self::Acp(_) | Self::StreamCli(_) => Ok(()),
        }
    }

    pub async fn set_permission_policy(&self, policy: PermissionPolicy) {
        match self {
            Self::Pi(_) => {}
            Self::Acp(c) => c.set_permission_policy(policy).await,
            Self::StreamCli(c) => c.set_permission_policy(policy).await,
        }
    }

    pub async fn respond_permission(
        &self,
        request_id: Value,
        option_id: Option<&str>,
    ) -> Result<()> {
        match self {
            Self::Acp(c) => c.respond_permission(request_id, option_id).await,
            Self::Pi(_) | Self::StreamCli(_) => Ok(()),
        }
    }

    pub async fn shutdown(&self) {
        match self {
            Self::Pi(c) => c.shutdown().await,
            Self::Acp(c) => c.shutdown().await,
            Self::StreamCli(c) => {
                let _ = c.abort().await;
            }
        }
    }
}

// ============================================================================
// ACP JSON-RPC 2.0 Client (`agy-cli acp`)
// ============================================================================

pub struct AcpClient {
    stdin: Arc<Mutex<ChildStdin>>,
    child: Mutex<Child>,
    next_id: AtomicU64,
    session_id: Arc<Mutex<Option<String>>>,
    permission_policy: Arc<Mutex<PermissionPolicy>>,
    session_key: String,
    event_tx: mpsc::UnboundedSender<(String, RpcEvent)>,
}

impl AcpClient {
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn(
        bin: PathBuf,
        cwd: &Path,
        model: Option<&str>,
        permission_policy: PermissionPolicy,
        session_key: String,
        event_tx: mpsc::UnboundedSender<(String, RpcEvent)>,
    ) -> Result<Self> {
        let mut cmd = Command::new(&bin);
        cmd.arg("acp")
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn ACP server: {}", bin.display()))?;
        let stdin = Arc::new(Mutex::new(child.stdin.take().context("capture acp stdin")?));
        let stdout = child.stdout.take().context("capture acp stdout")?;
        let stderr = child.stderr.take().context("capture acp stderr")?;

        let session_id = Arc::new(Mutex::new(None));
        let policy_arc = Arc::new(Mutex::new(permission_policy));
        let initial_model = model
            .filter(|m| !m.is_empty() && *m != "agy-default")
            .map(|m| m.to_string());
        let sid_bg = Arc::clone(&session_id);
        let stdin_bg = Arc::clone(&stdin);
        let policy_bg = Arc::clone(&policy_arc);
        let tx_bg = event_tx.clone();
        let sk_bg = session_key.clone();

        tokio::spawn(async move {
            let mut initial_model_pending = initial_model;
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if !trimmed.starts_with('{') {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                // Capture sessionId from session/new response
                if let Some(sid) = val
                    .get("result")
                    .and_then(|r| r.get("sessionId"))
                    .and_then(|s| s.as_str())
                {
                    *sid_bg.lock().await = Some(sid.to_string());
                    let _ =
                        tx_bg.send((sk_bg.clone(), RpcEvent::BackendSessionId(sid.to_string())));
                    if let Some(m) = initial_model_pending.take() {
                        let payload = json!({
                            "jsonrpc": "2.0",
                            "id": 9999,
                            "method": "session/set_model",
                            "params": { "sessionId": sid, "modelId": m }
                        });
                        if let Ok(mut s) = serde_json::to_string(&payload) {
                            s.push('\n');
                            let mut guard = stdin_bg.lock().await;
                            let _ = guard.write_all(s.as_bytes()).await;
                            let _ = guard.flush().await;
                        }
                    }
                }
                if let Some((levels, current)) = thought_levels_from_acp(&val) {
                    let _ =
                        tx_bg.send((sk_bg.clone(), RpcEvent::ThoughtLevels { levels, current }));
                }
                if let Some(mode) = agy_mode_from_acp(&val) {
                    let _ = tx_bg.send((sk_bg.clone(), RpcEvent::BackendMode(mode)));
                }
                // Handle bidirectional ACP permission requests
                if let Some((req_id, tool_name, detail, allow_opt)) =
                    parse_acp_permission_request(&val)
                {
                    let pol = *policy_bg.lock().await;
                    match pol {
                        PermissionPolicy::FullAuto => {
                            let _ =
                                write_acp_permission_response(&stdin_bg, req_id, Some(&allow_opt))
                                    .await;
                        }
                        PermissionPolicy::ReadOnly => {
                            let _ = write_acp_permission_response(&stdin_bg, req_id, None).await;
                            let _ = tx_bg.send((
                                sk_bg.clone(),
                                RpcEvent::Stderr(format!(
                                    "Read-Only policy denied tool: {tool_name}"
                                )),
                            ));
                        }
                        PermissionPolicy::Ask => {
                            let _ = tx_bg.send((
                                sk_bg.clone(),
                                RpcEvent::PermissionRequest {
                                    request_id: req_id,
                                    tool_name,
                                    detail,
                                    allow_option_id: allow_opt,
                                },
                            ));
                        }
                    }
                    continue;
                }
                for ev in parse_acp_message(&val) {
                    let _ = tx_bg.send((sk_bg.clone(), ev));
                }
            }
            let _ = tx_bg.send((sk_bg, RpcEvent::ProcessExited(None)));
        });

        let tx_err = event_tx.clone();
        let sk_err = session_key.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if is_shell_env_noise(&line) {
                    continue;
                }
                if !line.trim().is_empty() {
                    let _ =
                        tx_err.send((sk_err.clone(), RpcEvent::Stderr(line.trim().to_string())));
                }
            }
        });

        let client = Self {
            stdin,
            child: Mutex::new(child),
            next_id: AtomicU64::new(1),
            session_id,
            permission_policy: policy_arc,
            session_key,
            event_tx,
        };

        // ACP handshake: initialize + session/new
        client
            .send_rpc(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {},
                    "clientInfo": { "name": "agent-tui", "version": "0.1.0" }
                }),
            )
            .await?;
        client
            .send_rpc(
                "session/new",
                json!({
                    "cwd": cwd.display().to_string(),
                    "mcpServers": []
                }),
            )
            .await?;

        let model_name = model.unwrap_or("agy-default").to_string();
        let _ = client.event_tx.send((
            client.session_key.clone(),
            RpcEvent::State(PiState {
                model: Some(ModelInfo {
                    id: model_name.clone(),
                    name: model_name,
                    provider: "agy".to_string(),
                    reasoning: true,
                    context_window: 0,
                    max_tokens: 0,
                }),
                thinking_level: "medium".to_string(),
                ..Default::default()
            }),
        ));

        Ok(client)
    }

    async fn send_rpc(&self, method: &str, params: Value) -> Result<u64> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let mut line = serde_json::to_string(&payload)?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await?;
        Ok(id)
    }

    pub async fn prompt(&self, message: &str) -> Result<()> {
        let sid = self.session_id.lock().await.clone().unwrap_or_default();
        let _ = self
            .event_tx
            .send((self.session_key.clone(), RpcEvent::AgentStart));
        let _ = self
            .event_tx
            .send((self.session_key.clone(), RpcEvent::AssistantMessageStart));
        self.send_rpc(
            "session/prompt",
            json!({
                "sessionId": sid,
                "prompt": [{ "type": "text", "text": message }]
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn cancel(&self) -> Result<()> {
        let sid = self.session_id.lock().await.clone().unwrap_or_default();
        self.send_rpc("session/cancel", json!({ "sessionId": sid }))
            .await?;
        let _ = self
            .event_tx
            .send((self.session_key.clone(), RpcEvent::AgentEnd));
        Ok(())
    }

    pub async fn set_mode(&self, mode: AgentMode) -> Result<()> {
        let Some(value) = Self::agy_mode_id(mode) else {
            return Ok(());
        };
        let sid = self.wait_for_session_id().await?;
        self.send_rpc(
            "session/set_config_option",
            json!({
                "sessionId": sid,
                "configId": "mode",
                "value": value
            }),
        )
        .await?;
        Ok(())
    }

    /// Antigravity mode ids. `Ask` is not a session mode, so it is not sent.
    pub fn agy_mode_id(mode: AgentMode) -> Option<&'static str> {
        match mode {
            AgentMode::Agent => Some("auto"),
            AgentMode::Plan => Some("plan"),
            AgentMode::Ask => None,
        }
    }

    pub async fn set_thinking_level(&self, level: &str) -> Result<()> {
        let sid = self.wait_for_session_id().await?;
        self.send_rpc(
            "session/set_config_option",
            json!({
                "sessionId": sid,
                "configId": "thought_level",
                "value": level
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn set_model(&self, model_id: &str) -> Result<()> {
        let sid = self.wait_for_session_id().await?;
        self.send_rpc(
            "session/set_model",
            json!({ "sessionId": sid, "modelId": model_id }),
        )
        .await?;
        Ok(())
    }

    async fn wait_for_session_id(&self) -> Result<String> {
        for _ in 0..40 {
            if let Some(sid) = self.session_id.lock().await.clone() {
                if !sid.is_empty() {
                    return Ok(sid);
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        anyhow::bail!("Antigravity session is not ready yet; try selecting the model again")
    }

    pub async fn set_permission_policy(&self, policy: PermissionPolicy) {
        *self.permission_policy.lock().await = policy;
    }

    pub async fn respond_permission(
        &self,
        request_id: Value,
        option_id: Option<&str>,
    ) -> Result<()> {
        write_acp_permission_response(&self.stdin, request_id, option_id).await
    }

    pub async fn shutdown(&self) {
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
    }
}

async fn write_acp_permission_response(
    stdin: &Arc<Mutex<ChildStdin>>,
    request_id: Value,
    option_id: Option<&str>,
) -> Result<()> {
    let outcome = match option_id {
        Some(opt) => json!({ "outcome": "selected", "optionId": opt }),
        None => json!({ "outcome": "cancelled" }),
    };
    let payload = json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "result": { "outcome": outcome }
    });
    let mut line = serde_json::to_string(&payload)?;
    line.push('\n');
    let mut guard = stdin.lock().await;
    guard.write_all(line.as_bytes()).await?;
    guard.flush().await?;
    Ok(())
}

/// Parse an ACP `session/request_permission` JSON-RPC request.
pub fn parse_acp_permission_request(val: &Value) -> Option<(Value, String, String, String)> {
    if val.get("method").and_then(|m| m.as_str()) != Some("session/request_permission") {
        return None;
    }
    let req_id = val.get("id")?.clone();
    let params = val.get("params")?;
    let tool = params.get("toolCall");
    let tool_name = tool
        .and_then(|t| t.get("title").or_else(|| t.get("kind")))
        .and_then(|v| v.as_str())
        .unwrap_or("tool")
        .to_string();
    let detail = tool
        .and_then(|t| t.get("rawInput"))
        .map(|v| {
            v.get("command")
                .or_else(|| v.get("path"))
                .and_then(|s| s.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| v.to_string())
        })
        .unwrap_or_default();
    let allow_opt = params
        .get("options")
        .and_then(|o| o.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|opt| {
                    opt.get("kind")
                        .and_then(|k| k.as_str())
                        .is_some_and(|k| k.starts_with("allow"))
                })
                .or_else(|| arr.first())
                .and_then(|opt| opt.get("optionId"))
                .and_then(|s| s.as_str())
        })
        .unwrap_or("allow_once")
        .to_string();
    Some((req_id, tool_name, detail, allow_opt))
}

pub fn parse_acp_message(val: &Value) -> Vec<RpcEvent> {
    let mut out = Vec::new();
    // Notification: session/update
    if val.get("method").and_then(|m| m.as_str()) == Some("session/update") {
        if let Some(upd) = val.get("params").and_then(|p| p.get("update")) {
            let kind = upd
                .get("sessionUpdate")
                .and_then(|s| s.as_str())
                .unwrap_or("");
            match kind {
                "agent_thought_chunk" => {
                    if let Some(t) = upd
                        .get("content")
                        .and_then(|c| c.get("text"))
                        .and_then(|s| s.as_str())
                    {
                        out.push(RpcEvent::ThinkingDelta(t.to_string()));
                    }
                }
                "agent_message_chunk" => {
                    if let Some(t) = upd
                        .get("content")
                        .and_then(|c| c.get("text"))
                        .and_then(|s| s.as_str())
                    {
                        out.push(RpcEvent::TextDelta(t.to_string()));
                    }
                }
                "tool_call" => {
                    let id = upd
                        .get("toolCallId")
                        .and_then(|s| s.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let name = upd
                        .get("title")
                        .or_else(|| upd.get("kind"))
                        .and_then(|s| s.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let args = upd.get("rawInput").cloned().unwrap_or(Value::Null);
                    out.push(RpcEvent::ToolStart {
                        tool_call_id: id,
                        tool_name: name,
                        args,
                    });
                }
                "tool_call_update" => {
                    let id = upd
                        .get("toolCallId")
                        .and_then(|s| s.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let status = upd.get("status").and_then(|s| s.as_str()).unwrap_or("");
                    let output = upd
                        .get("rawOutput")
                        .map(|v| {
                            v.as_str()
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| v.to_string())
                        })
                        .unwrap_or_default();
                    if status == "completed" || status == "failed" {
                        out.push(RpcEvent::ToolEnd {
                            tool_call_id: id,
                            tool_name: "tool".to_string(),
                            output,
                            is_error: status == "failed",
                            duration_ms: None,
                        });
                    } else if !output.is_empty() {
                        out.push(RpcEvent::ToolUpdate {
                            tool_call_id: id,
                            tool_name: "tool".to_string(),
                            output,
                        });
                    }
                }
                _ => {}
            }
        }
        return out;
    }

    // Response to session/prompt -> turn finished!
    if let Some(res) = val.get("result") {
        if res.get("stopReason").is_some() {
            out.push(RpcEvent::AssistantMessageEnd {
                usage: None,
                error_message: None,
            });
            out.push(RpcEvent::AgentEnd);
        }
    } else if let Some(err) = val.get("error") {
        let msg = err
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("ACP error")
            .to_string();
        out.push(RpcEvent::AssistantMessageEnd {
            usage: None,
            error_message: Some(msg),
        });
        out.push(RpcEvent::AgentEnd);
    }

    out
}

// ============================================================================
// Streaming NDJSON CLI Client (`cursor-agent` and `opencode`)
// ============================================================================

pub struct StreamCliClient {
    kind: BackendKind,
    bin: PathBuf,
    cwd: PathBuf,
    model: Arc<Mutex<Option<String>>>,
    resume_id: Arc<Mutex<Option<String>>>,
    thinking: Arc<Mutex<Option<String>>>,
    mode: Arc<Mutex<AgentMode>>,
    permission_policy: Arc<Mutex<PermissionPolicy>>,
    active_child: Arc<Mutex<Option<Child>>>,
    session_key: String,
    event_tx: mpsc::UnboundedSender<(String, RpcEvent)>,
}

impl StreamCliClient {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        kind: BackendKind,
        bin: PathBuf,
        cwd: PathBuf,
        model: Option<String>,
        resume_id: Option<String>,
        thinking: Option<String>,
        mode: AgentMode,
        permission_policy: PermissionPolicy,
        session_key: String,
        event_tx: mpsc::UnboundedSender<(String, RpcEvent)>,
    ) -> Self {
        Self {
            kind,
            bin,
            cwd,
            model: Arc::new(Mutex::new(model)),
            resume_id: Arc::new(Mutex::new(resume_id)),
            thinking: Arc::new(Mutex::new(thinking)),
            mode: Arc::new(Mutex::new(mode)),
            permission_policy: Arc::new(Mutex::new(permission_policy)),
            active_child: Arc::new(Mutex::new(None)),
            session_key,
            event_tx,
        }
    }

    pub async fn set_permission_policy(&self, policy: PermissionPolicy) {
        *self.permission_policy.lock().await = policy;
    }

    pub async fn set_thinking_level(&self, level: String) {
        *self.thinking.lock().await = Some(level);
    }

    pub async fn set_mode(&self, mode: AgentMode) {
        *self.mode.lock().await = mode;
    }

    pub fn emit_initial_state(&self) {
        let default_m = match self.kind {
            BackendKind::Cursor => "auto",
            BackendKind::OpenCode => "default",
            _ => "default",
        };
        let name = self
            .model
            .try_lock()
            .ok()
            .and_then(|m| m.clone())
            .unwrap_or_else(|| default_m.to_string());
        let thinking_level = self
            .thinking
            .try_lock()
            .ok()
            .and_then(|t| t.clone())
            .or_else(|| {
                self.kind
                    .capabilities()
                    .clamp_thinking("medium")
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| "off".to_string());
        let _ = self.event_tx.send((
            self.session_key.clone(),
            RpcEvent::State(PiState {
                model: Some(ModelInfo {
                    id: name.clone(),
                    name,
                    provider: self.kind.badge().to_string(),
                    reasoning: true,
                    context_window: 0,
                    max_tokens: 0,
                }),
                thinking_level,
                ..Default::default()
            }),
        ));
    }

    pub async fn set_model(&self, model_id: String) {
        *self.model.lock().await = Some(model_id);
        self.emit_initial_state();
    }

    pub async fn prompt(&self, message: &str) -> Result<()> {
        let model = self.model.lock().await.clone();
        let resume = self.resume_id.lock().await.clone();
        let policy = *self.permission_policy.lock().await;
        let mode = *self.mode.lock().await;
        let thinking = self.thinking.lock().await.clone();

        let args = build_stream_cli_args_with_options(
            self.kind,
            policy,
            mode,
            thinking.as_deref(),
            model.as_deref(),
            resume.as_deref(),
            message,
        )?;
        let mut cmd = Command::new(&self.bin);
        cmd.args(&args);

        cmd.current_dir(&self.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn {}", self.bin.display()))?;
        let stdout = child.stdout.take().context("capture stdout")?;
        let stderr = child.stderr.take().context("capture stderr")?;
        *self.active_child.lock().await = Some(child);

        let tx = self.event_tx.clone();
        let sk = self.session_key.clone();
        let resume_arc = Arc::clone(&self.resume_id);
        let child_arc = Arc::clone(&self.active_child);

        let _ = tx.send((sk.clone(), RpcEvent::AgentStart));
        let _ = tx.send((sk.clone(), RpcEvent::AssistantMessageStart));

        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if !trimmed.starts_with('{') {
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                    if let Some(sid) = val
                        .get("session_id")
                        .or_else(|| val.get("sessionId"))
                        .or_else(|| val.get("sessionID"))
                        .or_else(|| val.get("thread_id"))
                        .and_then(|s| s.as_str())
                    {
                        *resume_arc.lock().await = Some(sid.to_string());
                        let _ = tx.send((sk.clone(), RpcEvent::BackendSessionId(sid.to_string())));
                    }
                    for ev in parse_stream_json_line(&val) {
                        let _ = tx.send((sk.clone(), ev));
                    }
                }
            }
            // Wait for exit & clear active child
            if let Some(mut c) = child_arc.lock().await.take() {
                let _ = c.wait().await;
            }
            let _ = tx.send((
                sk.clone(),
                RpcEvent::AssistantMessageEnd {
                    usage: None,
                    error_message: None,
                },
            ));
            let _ = tx.send((sk, RpcEvent::AgentEnd));
        });

        let tx_err = self.event_tx.clone();
        let sk_err = self.session_key.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if is_shell_env_noise(&line) {
                    continue;
                }
                if !line.trim().is_empty() {
                    let _ =
                        tx_err.send((sk_err.clone(), RpcEvent::Stderr(line.trim().to_string())));
                }
            }
        });

        Ok(())
    }

    pub async fn abort(&self) -> Result<()> {
        if let Some(mut c) = self.active_child.lock().await.take() {
            let _ = c.kill().await;
        }
        let _ = self
            .event_tx
            .send((self.session_key.clone(), RpcEvent::AgentEnd));
        Ok(())
    }
}

/// Build CLI arguments for one-shot streaming backends (`cursor`, `opencode`, `claude`, `codex`),
/// translating `PermissionPolicy`, `AgentMode`, and `thinking` into each CLI's native flags.
#[allow(dead_code)]
pub fn build_stream_cli_args(
    kind: BackendKind,
    policy: PermissionPolicy,
    model: Option<&str>,
    resume: Option<&str>,
    message: &str,
) -> Result<Vec<String>> {
    build_stream_cli_args_with_options(kind, policy, AgentMode::Agent, None, model, resume, message)
}

#[allow(clippy::too_many_arguments)]
pub fn build_stream_cli_args_with_options(
    kind: BackendKind,
    policy: PermissionPolicy,
    mode: AgentMode,
    thinking: Option<&str>,
    model: Option<&str>,
    resume: Option<&str>,
    message: &str,
) -> Result<Vec<String>> {
    let mut args: Vec<String> = Vec::new();
    match kind {
        BackendKind::Cursor => {
            args.extend([
                "-p".into(),
                "--output-format".into(),
                "stream-json".into(),
                "--stream-partial-output".into(),
            ]);
            match mode {
                AgentMode::Plan => args.extend(["--mode".into(), "plan".into()]),
                AgentMode::Ask => args.extend(["--mode".into(), "ask".into()]),
                AgentMode::Agent => {}
            }
            if policy == PermissionPolicy::FullAuto && mode == AgentMode::Agent {
                args.push("-f".into());
            }
            if let Some(m) = model.filter(|m| !m.is_empty() && *m != "auto") {
                args.extend(["--model".into(), m.into()]);
            }
            if let Some(sid) = resume.filter(|s| !s.is_empty()) {
                args.extend(["--resume".into(), sid.into()]);
            }
            args.push(message.into());
        }
        BackendKind::OpenCode => {
            args.extend(["run".into(), "--format".into(), "json".into()]);
            if policy == PermissionPolicy::FullAuto {
                args.push("--auto".into());
            }
            if let Some(m) = model.filter(|m| !m.is_empty() && *m != "default") {
                let model_arg = opencode_model_with_effort(m, thinking);
                let show_thinking = thinking != Some("off")
                    || model_arg.contains("#low")
                    || model_arg.contains("#medium")
                    || model_arg.contains("#high");
                if show_thinking {
                    args.push("--thinking".into());
                }
                args.extend(["--model".into(), model_arg]);
            } else if thinking != Some("off") {
                args.push("--thinking".into());
            }
            if let Some(sid) = resume.filter(|s| !s.is_empty()) {
                args.extend(["--session".into(), sid.into()]);
            }
            args.push(message.into());
        }
        BackendKind::Claude => {
            args.extend([
                "-p".into(),
                "--output-format".into(),
                "stream-json".into(),
                "--verbose".into(),
                "--include-partial-messages".into(),
            ]);
            let perm_mode = if mode == AgentMode::Plan {
                "plan"
            } else {
                match policy {
                    PermissionPolicy::FullAuto => "bypassPermissions",
                    PermissionPolicy::Ask => "default",
                    PermissionPolicy::ReadOnly => "plan",
                }
            };
            args.extend(["--permission-mode".into(), perm_mode.into()]);
            if let Some(t) = thinking.filter(|t| !t.is_empty() && *t != "off") {
                args.extend(["--effort".into(), t.into()]);
            }
            if let Some(m) = model.filter(|m| !m.is_empty() && *m != "default") {
                args.extend(["--model".into(), m.into()]);
            }
            if let Some(sid) = resume.filter(|s| !s.is_empty()) {
                args.extend(["--resume".into(), sid.into()]);
            }
            args.push(message.into());
        }
        BackendKind::Codex => {
            if let Some(sid) = resume.filter(|s| !s.is_empty()) {
                args.extend(["exec".into(), "resume".into(), sid.into(), "--json".into()]);
            } else {
                args.extend(["exec".into(), "--json".into()]);
            }
            if mode != AgentMode::Agent || policy == PermissionPolicy::ReadOnly {
                args.extend(["--sandbox".into(), "read-only".into()]);
            } else if policy == PermissionPolicy::FullAuto {
                args.push("--full-auto".into());
            }
            if let Some(t) = thinking.filter(|t| !t.is_empty() && *t != "off") {
                args.extend(["-c".into(), format!("model_reasoning_effort={t}")]);
            }
            if let Some(m) = model.filter(|m| !m.is_empty() && *m != "default") {
                args.extend(["--model".into(), m.into()]);
            }
            args.push(message.into());
        }
        _ => anyhow::bail!("Unsupported stream CLI kind"),
    }
    Ok(args)
}

/// Parses streaming NDJSON events emitted by `cursor-agent --output-format stream-json`
/// and `opencode run --format json`.
pub fn parse_stream_json_line(val: &Value) -> Vec<RpcEvent> {
    let mut out = Vec::new();
    let t = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match t {
        // cursor-agent: {"type":"assistant","message":{"content":[{"type":"text","text":"..."}]}}
        // or {"type":"thinking","text":"..."}
        "thinking" | "reasoning" => {
            if let Some(txt) = val
                .get("text")
                .or_else(|| val.get("delta"))
                .or_else(|| val.get("part").and_then(|p| p.get("text")))
                .and_then(|v| v.as_str())
            {
                out.push(RpcEvent::ThinkingDelta(txt.to_string()));
            }
        }
        "text" => {
            if let Some(txt) = val
                .get("text")
                .or_else(|| val.get("part").and_then(|p| p.get("text")))
                .and_then(|v| v.as_str())
            {
                out.push(RpcEvent::TextDelta(txt.to_string()));
            }
        }
        "assistant" => {
            if let Some(arr) = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
            {
                for item in arr {
                    let it = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    if it == "text" {
                        if let Some(s) = item.get("text").and_then(|v| v.as_str()) {
                            out.push(RpcEvent::TextDelta(s.to_string()));
                        }
                    } else if it == "thinking" {
                        if let Some(s) = item
                            .get("thinking")
                            .or_else(|| item.get("text"))
                            .and_then(|v| v.as_str())
                        {
                            out.push(RpcEvent::ThinkingDelta(s.to_string()));
                        }
                    }
                }
            }
        }
        "tool_call" | "tool_use" => {
            let sub = val.get("subtype").and_then(|v| v.as_str()).unwrap_or("");
            let id = val
                .get("call_id")
                .or_else(|| val.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string();
            let name = val
                .get("tool")
                .or_else(|| val.get("name"))
                .or_else(|| val.get("part").and_then(|p| p.get("tool")))
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string();
            if sub == "completed" {
                let output = val.get("result").map(|r| r.to_string()).unwrap_or_default();
                out.push(RpcEvent::ToolEnd {
                    tool_call_id: id,
                    tool_name: name,
                    output,
                    is_error: false,
                    duration_ms: None,
                });
            } else {
                let args = val
                    .get("arguments")
                    .or_else(|| val.get("input"))
                    .or_else(|| val.get("part").and_then(|p| p.get("state")))
                    .cloned()
                    .unwrap_or(Value::Null);
                out.push(RpcEvent::ToolStart {
                    tool_call_id: id,
                    tool_name: name,
                    args,
                });
            }
        }
        // Claude Code partial stream_event wrapper
        "stream_event" => {
            if let Some(ev) = val.get("event") {
                if ev.get("type").and_then(|v| v.as_str()) == Some("content_block_delta") {
                    if let Some(delta) = ev.get("delta") {
                        let dt = delta.get("type").and_then(|v| v.as_str()).unwrap_or("");
                        if dt == "text_delta" {
                            if let Some(s) = delta.get("text").and_then(|v| v.as_str()) {
                                out.push(RpcEvent::TextDelta(s.to_string()));
                            }
                        } else if dt == "thinking_delta" {
                            if let Some(s) = delta.get("thinking").and_then(|v| v.as_str()) {
                                out.push(RpcEvent::ThinkingDelta(s.to_string()));
                            }
                        }
                    }
                }
            }
        }
        // OpenAI Codex exec --json events
        "item.started" => {
            if let Some(item) = val.get("item") {
                let it = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if it == "command_execution" {
                    let id = item
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("cmd")
                        .to_string();
                    let cmd = item.get("command").cloned().unwrap_or(Value::Null);
                    out.push(RpcEvent::ToolStart {
                        tool_call_id: id,
                        tool_name: "bash".to_string(),
                        args: json!({ "command": cmd }),
                    });
                }
            }
        }
        "item.completed" => {
            if let Some(item) = val.get("item") {
                let it = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match it {
                    "agent_message" => {
                        if let Some(s) = item.get("text").and_then(|v| v.as_str()) {
                            out.push(RpcEvent::TextDelta(s.to_string()));
                        }
                    }
                    "reasoning" => {
                        if let Some(s) = item.get("text").and_then(|v| v.as_str()) {
                            out.push(RpcEvent::ThinkingDelta(s.to_string()));
                        }
                    }
                    "command_execution" => {
                        let id = item
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("cmd")
                            .to_string();
                        let output = item
                            .get("aggregated_output")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let exit_code = item.get("exit_code").and_then(|v| v.as_i64()).unwrap_or(0);
                        out.push(RpcEvent::ToolEnd {
                            tool_call_id: id,
                            tool_name: "bash".to_string(),
                            output,
                            is_error: exit_code != 0,
                            duration_ms: None,
                        });
                    }
                    _ => {}
                }
            }
        }
        "error" => {
            let msg = val
                .get("message")
                .or_else(|| val.get("error"))
                .and_then(|v| v.as_str())
                .unwrap_or("CLI error")
                .to_string();
            out.push(RpcEvent::Stderr(msg));
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_kind_roundtrip_and_cycle() {
        assert_eq!(BackendKind::parse_name("pi"), Some(BackendKind::Pi));
        assert_eq!(BackendKind::parse_name("agy-cli"), Some(BackendKind::Agy));
        assert_eq!(
            BackendKind::parse_name("opencode"),
            Some(BackendKind::OpenCode)
        );
        assert_eq!(
            BackendKind::parse_name("cursor-agent"),
            Some(BackendKind::Cursor)
        );
        assert_eq!(BackendKind::parse_name("claude"), Some(BackendKind::Claude));
        assert_eq!(BackendKind::parse_name("codex"), Some(BackendKind::Codex));
        let subset = [BackendKind::Pi, BackendKind::Cursor];
        assert_eq!(
            cycle_available_backend(BackendKind::Pi, &subset, true),
            BackendKind::Cursor
        );
        assert_eq!(
            cycle_available_backend(BackendKind::Cursor, &subset, true),
            BackendKind::Pi
        );
        assert_eq!(
            cycle_available_backend(BackendKind::Pi, &subset, false),
            BackendKind::Cursor
        );
    }

    #[test]
    fn parses_acp_thought_message_and_tool_updates() {
        let th = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": { "type": "text", "text": "thinking..." }
                }
            }
        });
        assert!(matches!(
            parse_acp_message(&th).as_slice(),
            [RpcEvent::ThinkingDelta(s)] if s == "thinking..."
        ));

        let msg = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "hello from agy" }
                }
            }
        });
        assert!(matches!(
            parse_acp_message(&msg).as_slice(),
            [RpcEvent::TextDelta(s)] if s == "hello from agy"
        ));

        let done = json!({ "jsonrpc": "2.0", "id": 3, "result": { "stopReason": "end_turn" } });
        let evs = parse_acp_message(&done);
        assert_eq!(evs.len(), 2);
        assert!(matches!(evs[1], RpcEvent::AgentEnd));
    }

    #[test]
    fn parses_cursor_and_opencode_stream_json() {
        let cur = json!({
            "type": "assistant",
            "message": { "content": [{ "type": "text", "text": "delta!" }] }
        });
        assert!(matches!(
            parse_stream_json_line(&cur).as_slice(),
            [RpcEvent::TextDelta(s)] if s == "delta!"
        ));

        let oc = json!({
            "type": "text",
            "part": { "text": "opencode chunk" }
        });
        assert!(matches!(
            parse_stream_json_line(&oc).as_slice(),
            [RpcEvent::TextDelta(s)] if s == "opencode chunk"
        ));

        let cld = json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_delta",
                "delta": { "type": "text_delta", "text": "hello from claude" }
            }
        });
        assert!(matches!(
            parse_stream_json_line(&cld).as_slice(),
            [RpcEvent::TextDelta(s)] if s == "hello from claude"
        ));

        let cdx = json!({
            "type": "item.completed",
            "item": { "type": "agent_message", "text": "hello from codex" }
        });
        assert!(matches!(
            parse_stream_json_line(&cdx).as_slice(),
            [RpcEvent::TextDelta(s)] if s == "hello from codex"
        ));
    }

    #[test]
    fn builds_stream_cli_args_with_permission_policies_and_resume() {
        // Claude: FullAuto -> bypassPermissions, Ask -> default, ReadOnly -> plan
        let cld_auto = build_stream_cli_args(
            BackendKind::Claude,
            PermissionPolicy::FullAuto,
            Some("claude-sonnet"),
            Some("sid-1"),
            "fix bug",
        )
        .unwrap();
        assert!(cld_auto
            .windows(2)
            .any(|w| w == ["--permission-mode", "bypassPermissions"]));
        assert!(cld_auto.windows(2).any(|w| w == ["--resume", "sid-1"]));
        assert!(cld_auto
            .windows(2)
            .any(|w| w == ["--model", "claude-sonnet"]));

        let cld_ro = build_stream_cli_args(
            BackendKind::Claude,
            PermissionPolicy::ReadOnly,
            None,
            None,
            "inspect",
        )
        .unwrap();
        assert!(cld_ro
            .windows(2)
            .any(|w| w == ["--permission-mode", "plan"]));

        // Codex: FullAuto -> --full-auto, ReadOnly -> --sandbox read-only, resume -> exec resume <id>
        let cdx_auto = build_stream_cli_args(
            BackendKind::Codex,
            PermissionPolicy::FullAuto,
            None,
            Some("th-9"),
            "go",
        )
        .unwrap();
        assert!(cdx_auto.contains(&"--full-auto".to_string()));
        assert_eq!(&cdx_auto[..3], &["exec", "resume", "th-9"]);

        let cdx_ro = build_stream_cli_args(
            BackendKind::Codex,
            PermissionPolicy::ReadOnly,
            None,
            None,
            "read",
        )
        .unwrap();
        assert!(cdx_ro.windows(2).any(|w| w == ["--sandbox", "read-only"]));
        assert!(!cdx_ro.contains(&"--full-auto".to_string()));

        // Cursor & OpenCode toggle -f / --auto only in FullAuto
        let cur_auto = build_stream_cli_args(
            BackendKind::Cursor,
            PermissionPolicy::FullAuto,
            None,
            None,
            "hi",
        )
        .unwrap();
        assert!(cur_auto.contains(&"-f".to_string()));
        let cur_ask =
            build_stream_cli_args(BackendKind::Cursor, PermissionPolicy::Ask, None, None, "hi")
                .unwrap();
        assert!(!cur_ask.contains(&"-f".to_string()));

        let oc_auto = build_stream_cli_args(
            BackendKind::OpenCode,
            PermissionPolicy::FullAuto,
            None,
            Some("oc-1"),
            "hi",
        )
        .unwrap();
        assert!(oc_auto.contains(&"--auto".to_string()));
        assert!(oc_auto.windows(2).any(|w| w == ["--session", "oc-1"]));
    }

    #[test]
    fn parses_acp_permission_request_and_ignores_regular_updates() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "session/request_permission",
            "params": {
                "toolCall": {
                    "title": "bash",
                    "rawInput": { "command": "rm -rf /tmp/foo" }
                },
                "options": [
                    { "optionId": "deny", "kind": "reject_once" },
                    { "optionId": "allow_1", "kind": "allow_once" }
                ]
            }
        });
        let (id, tool, detail, allow) = parse_acp_permission_request(&req).expect("parsed");
        assert_eq!(id, json!(42));
        assert_eq!(tool, "bash");
        assert_eq!(detail, "rm -rf /tmp/foo");
        assert_eq!(allow, "allow_1");

        let other = json!({ "jsonrpc": "2.0", "method": "session/update", "params": {} });
        assert!(parse_acp_permission_request(&other).is_none());
    }

    #[test]
    fn resolves_startup_backend_with_portable_auto_detection() {
        // Explicit flag always wins
        assert_eq!(
            resolve_startup_backend(
                Some(BackendKind::Codex),
                Some(BackendKind::Pi),
                BackendKind::Pi,
                &[BackendKind::Claude],
            )
            .unwrap(),
            BackendKind::Codex
        );
        // Env default wins if installed
        assert_eq!(
            resolve_startup_backend(
                None,
                Some(BackendKind::Pi),
                BackendKind::Claude,
                &[BackendKind::Pi, BackendKind::Claude],
            )
            .unwrap(),
            BackendKind::Pi
        );
        // External user without `pi`: auto-picks installed `claude` or `codex`
        assert_eq!(
            resolve_startup_backend(
                None,
                None,
                BackendKind::Pi,
                &[BackendKind::Codex, BackendKind::Claude],
            )
            .unwrap(),
            BackendKind::Claude
        );
        // No CLIs installed returns a helpful error
        let err = resolve_startup_backend(None, None, BackendKind::Pi, &[]).unwrap_err();
        assert!(err.to_string().contains("No supported agent CLI found"));
    }

    #[test]
    fn capabilities_matrix_model_parsers_and_mode_thinking_flags() {
        // Pi: supports thinking & compact, no permission policies
        let pi = BackendKind::Pi.capabilities();
        assert!(!pi.supports_permissions());
        assert!(pi.supports_thinking());
        assert!(pi.supports_compact);
        assert!(pi.worktree_always_on);

        // Agy: supports all 3 permissions, no separate thinking knob (encoded in model IDs), no compact
        let agy = BackendKind::Agy.capabilities();
        assert_eq!(agy.permissions.len(), 3);
        assert!(!agy.supports_thinking());
        assert!(!agy.supports_compact);
        assert!(agy.worktree_always_on);

        // Cursor: FullAuto + Ask only, no ReadOnly permission, no separate thinking knob
        let cur = BackendKind::Cursor.capabilities();
        assert!(cur.supports_permission(PermissionPolicy::FullAuto));
        assert!(cur.supports_permission(PermissionPolicy::Ask));
        assert!(!cur.supports_permission(PermissionPolicy::ReadOnly));
        assert!(!cur.supports_thinking());

        // Claude & Codex: permissions + thinking levels
        assert!(BackendKind::Claude.capabilities().supports_thinking());
        assert!(BackendKind::Codex.capabilities().supports_thinking());
        assert!(BackendKind::OpenCode.capabilities().supports_thinking());

        // Parse agy-cli models output (skips shell noise & header)
        let agy_raw = "bash: ml: line 1: syntax error\nFetching available models...\ngemini-4-neon-high\tGemini 4 Neon (High)\nclaude-opus-5-5-medium\tClaude Opus 5.5 (Medium)\n";
        let agy_models = parse_agy_models_output(agy_raw);
        assert_eq!(agy_models.len(), 2);
        assert_eq!(agy_models[0].id, "gemini-4-neon-high");
        let collapsed = parse_agy_models_output(
            "gemini-4-neon-low\tGemini 4 Neon (Low)\ngemini-4-neon-high\tGemini 4 Neon (High)\ngpt-oss-120b-medium\tGPT-OSS 120B (Medium)\n",
        );
        assert_eq!(collapsed.len(), 2);
        assert_eq!(collapsed[0].id, "gemini-4-neon");
        assert_eq!(collapsed[0].name, "Gemini 4 Neon");
        assert_eq!(collapsed[1].id, "gpt-oss-120b-medium");
        assert_eq!(agy_models[0].name, "Gemini 4 Neon (High)");

        // Parse cursor-agent --list-models output (strips zero-width chars & header)
        let cur_raw = "Available models\n\nauto - Auto (current, default)\ngrok-4.7-low-fast - Grok 4.7 Low Fast\u{200b}\n";
        let cur_models = parse_cursor_models_output(cur_raw);
        assert_eq!(cur_models.len(), 2);
        assert_eq!(cur_models[0].id, "auto");
        assert_eq!(cur_models[1].name, "Grok 4.7 Low Fast");

        // Mode & thinking CLI flag translation
        let cur_plan = build_stream_cli_args_with_options(
            BackendKind::Cursor,
            PermissionPolicy::FullAuto,
            AgentMode::Plan,
            None,
            Some("composer-2.5"),
            None,
            "plan it",
        )
        .unwrap();
        assert!(cur_plan.windows(2).any(|w| w == ["--mode", "plan"]));
        assert!(!cur_plan.contains(&"-f".to_string()));

        let cld_effort = build_stream_cli_args_with_options(
            BackendKind::Claude,
            PermissionPolicy::FullAuto,
            AgentMode::Plan,
            Some("high"),
            Some("opus"),
            None,
            "analyze",
        )
        .unwrap();
        assert!(cld_effort
            .windows(2)
            .any(|w| w == ["--permission-mode", "plan"]));
        assert!(cld_effort.windows(2).any(|w| w == ["--effort", "high"]));

        let cdx_effort = build_stream_cli_args_with_options(
            BackendKind::Codex,
            PermissionPolicy::FullAuto,
            AgentMode::Agent,
            Some("xhigh"),
            None,
            None,
            "solve",
        )
        .unwrap();
        assert!(cdx_effort
            .windows(2)
            .any(|w| w == ["-c", "model_reasoning_effort=xhigh"]));

        let oc_no_think = build_stream_cli_args_with_options(
            BackendKind::OpenCode,
            PermissionPolicy::Ask,
            AgentMode::Agent,
            Some("off"),
            None,
            None,
            "hi",
        )
        .unwrap();
        assert!(!oc_no_think.contains(&"--thinking".to_string()));

        let qwen = build_stream_cli_args_with_options(
            BackendKind::OpenCode,
            PermissionPolicy::Ask,
            AgentMode::Agent,
            Some("medium"),
            Some("ihub/ihub/qwen3.8-27b"),
            None,
            "hi",
        )
        .unwrap();
        assert!(qwen.iter().any(|a| a == "ihub/ihub/qwen3.8-27b#medium"));
        assert_eq!(
            BackendKind::Pi.thinking_levels_for("ihub/qwen3.8-27b"),
            &["low", "medium", "high"][..]
        );
        assert_eq!(
            BackendKind::OpenCode.thinking_levels_for("ihub/sg/qwen3.8-27b"),
            &["off", "low", "medium", "high"][..]
        );
        assert!(BackendKind::Pi
            .thinking_levels_for("claude-sonnet")
            .contains(&"minimal"));
        assert_eq!(
            BackendKind::Agy.thinking_levels_for("gemini-4-neon"),
            &["low", "medium", "high", "xhigh"][..]
        );
        assert!(BackendKind::Agy
            .thinking_levels_for("ihub/qwen3.8-27b")
            .is_empty());

        let agy_msg = json!({
            "result": {
                "configOptions": [{
                    "id": "thought_level",
                    "currentValue": "high",
                    "options": [
                        {"value": "low"},
                        {"value": "medium"},
                        {"value": "high"},
                        {"value": "xhigh"}
                    ]
                }]
            }
        });
        let (levels, current) = thought_levels_from_acp(&agy_msg).unwrap();
        assert_eq!(levels, ["low", "medium", "high", "xhigh"]);
        assert_eq!(current, "high");
        assert_eq!(AcpClient::agy_mode_id(AgentMode::Agent), Some("auto"));
        assert_eq!(AcpClient::agy_mode_id(AgentMode::Plan), Some("plan"));
        assert_eq!(AcpClient::agy_mode_id(AgentMode::Ask), None);
        let mode_msg = json!({
            "result": {
                "configOptions": [{"id": "mode", "currentValue": "plan"}]
            }
        });
        assert_eq!(agy_mode_from_acp(&mode_msg).as_deref(), Some("plan"));
        let qwen_msg = json!({
            "params": {
                "update": {
                    "sessionUpdate": "config_option_update",
                    "configOptions": [{"id": "model", "currentValue": "ihub/qwen3.8-27b"}]
                }
            }
        });
        let (levels, _) = thought_levels_from_acp(&qwen_msg).unwrap();
        assert!(levels.is_empty());
    }

    #[test]
    fn resolves_ssm_lazy_stubs_to_package_binaries() {
        let root = std::env::temp_dir().join(format!(
            "agent-tui-stubs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let pi_bin = root.join("pi-pkg/all/bin");
        let agy_bin = root.join("agy-pkg/bin");
        std::fs::create_dir_all(&pi_bin).unwrap();
        std::fs::create_dir_all(&agy_bin).unwrap();
        std::fs::write(pi_bin.join("pi"), "#!/bin/sh\n").unwrap();
        std::fs::write(agy_bin.join("agy"), "#!/bin/sh\n").unwrap();
        std::fs::write(agy_bin.join("agy-cli"), "#!/bin/sh\n").unwrap();

        let src = format!(
            r#"
_SSM_PI="{pi}"
_SSM_AGY="{agy}"
_SSM=(
    [pi]=". r.load.dot $_SSM_PI"
    [agy]=". r.load.dot $_SSM_AGY"
    [agy-cli]=". r.load.dot $_SSM_AGY"
    [missing]=". r.load.dot /no/such/pkg"
)
"#,
            pi = root.join("pi-pkg").display(),
            agy = root.join("agy-pkg").display(),
        );
        let found = resolve_ssm_stub_bins(&src);
        let pi = found.iter().find(|(c, _)| c == "pi").map(|(_, p)| p);
        let agy = found.iter().find(|(c, _)| c == "agy").map(|(_, p)| p);
        let agy_cli = found.iter().find(|(c, _)| c == "agy-cli").map(|(_, p)| p);
        assert_eq!(pi, Some(&pi_bin.join("pi")));
        assert_eq!(agy, Some(&agy_bin.join("agy")));
        assert_eq!(agy_cli, Some(&agy_bin.join("agy-cli")));
        assert!(!found.iter().any(|(c, _)| c == "missing"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
