use crate::app::AgentMode;
use crate::config::PermissionPolicy;
use crate::pi::rpc::{find_pi_binary, is_shell_env_noise, ModelInfo, PiClient, PiState, RpcEvent};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, watch, Mutex};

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
    pub supports_backend_commands: bool,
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

    #[allow(dead_code)]
    pub fn supports_thinking(&self) -> bool {
        !self.thinking_levels.is_empty()
    }

    #[allow(dead_code)]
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
        const AGY_THINKING: &[&str] = &["low", "medium", "high", "xhigh"];
        const CLAUDE_THINKING: &[&str] = &["off", "low", "medium", "high"];
        const CODEX_THINKING: &[&str] = &["low", "medium", "high", "xhigh"];
        const OPENCODE_THINKING: &[&str] = &["default", "low", "medium", "high"];

        match self {
            Self::Pi => BackendCapabilities {
                permissions: &[],
                modes: ALL_MODES,
                thinking_levels: PI_THINKING,
                supports_compact: true,
                supports_steer: true,
                supports_session_rename: true,
                supports_backend_commands: true,
                worktree_always_on: true,
            },
            Self::Agy => BackendCapabilities {
                permissions: ALL_PERMS,
                // Antigravity sessions expose `auto` and `plan`. There is no `ask` mode.
                modes: &[AgentMode::Agent, AgentMode::Plan],
                thinking_levels: AGY_THINKING,
                supports_compact: false,
                supports_steer: false,
                supports_session_rename: false,
                supports_backend_commands: true,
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
                supports_backend_commands: false,
                worktree_always_on: true,
            },
            Self::Claude => BackendCapabilities {
                permissions: ALL_PERMS,
                modes: &[AgentMode::Agent, AgentMode::Plan],
                thinking_levels: CLAUDE_THINKING,
                supports_compact: false,
                supports_steer: false,
                supports_session_rename: false,
                supports_backend_commands: true,
                worktree_always_on: true,
            },
            Self::Codex => BackendCapabilities {
                permissions: ALL_PERMS,
                modes: ALL_MODES,
                thinking_levels: CODEX_THINKING,
                supports_compact: false,
                supports_steer: false,
                supports_session_rename: false,
                supports_backend_commands: false,
                worktree_always_on: true,
            },
            Self::OpenCode => BackendCapabilities {
                permissions: ALL_PERMS,
                // OpenCode ACP exposes `build` (Agent) and `plan`.
                modes: &[AgentMode::Agent, AgentMode::Plan],
                thinking_levels: OPENCODE_THINKING,
                supports_compact: false,
                supports_steer: false,
                supports_session_rename: false,
                supports_backend_commands: true,
                worktree_always_on: true,
            },
        }
    }

    /// Human-readable translation of how `policy` is enforced by this backend.
    pub fn permission_translation(self, policy: PermissionPolicy) -> &'static str {
        match (self, policy) {
            (Self::Agy | Self::OpenCode, PermissionPolicy::FullAuto) => "ACP auto-approve",
            (Self::Agy | Self::OpenCode, PermissionPolicy::Ask) => "ACP confirm prompt",
            (Self::Agy | Self::OpenCode, PermissionPolicy::ReadOnly) => "ACP deny tools",
            (Self::Cursor, PermissionPolicy::FullAuto) => "--force",
            (Self::Cursor, PermissionPolicy::Ask) => "default",
            (Self::Claude, PermissionPolicy::FullAuto) => "--permission-mode bypassPermissions",
            (Self::Claude, PermissionPolicy::Ask) => "--permission-mode default",
            (Self::Claude, PermissionPolicy::ReadOnly) => "--permission-mode plan",
            (Self::Codex, PermissionPolicy::FullAuto) => "--full-auto",
            (Self::Codex, PermissionPolicy::Ask) => "default",
            (Self::Codex, PermissionPolicy::ReadOnly) => "--sandbox read-only",
            _ => "not supported",
        }
    }

    /// Thinking levels the active model actually accepts.
    /// Qwen3.8 on iHub/SG rejects Pi's `minimal` and expects `off`, `low`, `medium`, or `high`.
    /// Qwen4 supports `off`, `low`, `high`, `xhigh` on Pi and `default`, `low`, `high`, `xhigh` on OpenCode.
    pub fn thinking_levels_for(self, model_id: &str) -> &'static [&'static str] {
        if let Some(levels) = lookup_thinking_levels(&catalog_data().models, self, model_id) {
            return levels;
        }
        const PI_QWEN: &[&str] = &["off", "low", "medium", "high"];
        const PI_QWEN4: &[&str] = &["off", "low", "high", "xhigh"];
        const OPENCODE_EFFORT: &[&str] = &["default", "low", "medium", "high"];
        const OPENCODE_QWEN4_EFFORT: &[&str] = &["default", "low", "high", "xhigh"];
        const AGY: &[&str] = &["low", "medium", "high", "xhigh"];
        let id = model_id.to_ascii_lowercase();
        if self == Self::Agy {
            // iHub Qwen and North Mini do not advertise `thought_level`.
            if id.contains("qwen") || id.contains("north-mini") {
                return &[];
            }
            return AGY;
        }
        if self == Self::OpenCode {
            if id.contains("qwen4") {
                return OPENCODE_QWEN4_EFFORT;
            }
            return OPENCODE_EFFORT;
        }
        if self == Self::Pi {
            if id.contains("qwen4") {
                return PI_QWEN4;
            }
            if id.contains("qwen") {
                return PI_QWEN;
            }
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

fn catalog_file_candidates(spec: &str) -> Vec<PathBuf> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let path = Path::new(trimmed);
    if trimmed.to_ascii_lowercase().ends_with(".json") || path.is_file() {
        return vec![path.to_path_buf()];
    }
    vec![
        path.join("rendered/agent-tui-thinking.json"),
        path.join("agent-tui-thinking.json"),
    ]
}

#[derive(Debug, Clone, Deserialize)]
struct CatalogThinkingRaw {
    #[serde(default)]
    pi: Option<Vec<String>>,
    #[serde(default)]
    opencode: Option<Vec<String>>,
    #[serde(default)]
    agy: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
struct CatalogThinkingFile {
    #[serde(default)]
    default_model: Option<String>,
    #[serde(default)]
    models: HashMap<String, CatalogThinkingRaw>,
    #[serde(default)]
    retired: HashMap<String, String>,
}

#[derive(Debug, Clone, Copy)]
struct CatalogThinkingSlices {
    pi: Option<&'static [&'static str]>,
    opencode: Option<&'static [&'static str]>,
    agy: Option<&'static [&'static str]>,
}

#[derive(Debug, Default)]
struct CatalogData {
    models: HashMap<String, CatalogThinkingSlices>,
    retired: HashMap<String, String>,
    default_model: Option<&'static str>,
}

fn leak_str_slice(items: Vec<String>) -> &'static [&'static str] {
    let leaked_items: Vec<&'static str> = items
        .into_iter()
        .map(|s| Box::leak(s.into_boxed_str()) as &'static str)
        .collect();
    Box::leak(leaked_items.into_boxed_slice())
}

fn parse_catalog_data(raw: &str) -> Option<CatalogData> {
    let parsed: CatalogThinkingFile = serde_json::from_str(raw).ok()?;
    let mut models = HashMap::with_capacity(parsed.models.len());
    for (k, v) in parsed.models {
        models.insert(
            k.to_ascii_lowercase(),
            CatalogThinkingSlices {
                pi: v.pi.map(leak_str_slice),
                opencode: v.opencode.map(leak_str_slice),
                agy: v.agy.map(leak_str_slice),
            },
        );
    }
    let mut retired = HashMap::with_capacity(parsed.retired.len());
    for (k, v) in parsed.retired {
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim().to_string();
        if !key.is_empty() && !val.is_empty() {
            retired.insert(key, val);
        }
    }
    let default_model = parsed
        .default_model
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|s| Box::leak(s.into_boxed_str()) as &'static str);
    Some(CatalogData {
        models,
        retired,
        default_model,
    })
}

#[cfg(test)]
fn parse_catalog_thinking(raw: &str) -> Option<HashMap<String, CatalogThinkingSlices>> {
    parse_catalog_data(raw).map(|d| d.models)
}

fn catalog_data() -> &'static CatalogData {
    static CATALOG: OnceLock<CatalogData> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut candidates: Vec<PathBuf> = Vec::new();
        for var in ["AGENT_TUI_MODELS_DIR", "CMDS_IHUB_MODELS_DIR"] {
            if let Ok(val) = std::env::var(var) {
                let trimmed = val.trim();
                if trimmed.eq_ignore_ascii_case("none") {
                    return CatalogData::default();
                }
                if !trimmed.is_empty() {
                    candidates.extend(catalog_file_candidates(trimmed));
                }
            }
        }
        if let Ok(root) = std::env::var("CMDS_IHUB_MODELS_ROOT") {
            let trimmed = root.trim();
            if !trimmed.is_empty() {
                candidates.push(
                    Path::new(trimmed).join("share/ihub-models/rendered/agent-tui-thinking.json"),
                );
            }
        }
        if let Some(default_spec) = option_env!("AGENT_TUI_DEFAULT_MODELS_DIR") {
            candidates.extend(catalog_file_candidates(default_spec));
        }
        if let Some(cfg_dir) = dirs::config_dir() {
            candidates.push(cfg_dir.join("agent-tui/models-catalog.json"));
        }

        for path in candidates {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Some(parsed) = parse_catalog_data(&raw) {
                    return parsed;
                }
            }
        }
        CatalogData::default()
    })
}

fn resolve_retired_in(retired: &HashMap<String, String>, model_id: &str) -> Option<String> {
    let original = model_id.trim();
    if original.is_empty() || retired.is_empty() {
        return None;
    }
    let mut current = original.to_string();
    let mut remapped = false;
    for _ in 0..8 {
        let lower = current.to_ascii_lowercase();
        let mut key = lower.as_str();
        let next = loop {
            if let Some(target) = retired.get(key) {
                break Some(target);
            }
            if let Some(rest) = key.strip_prefix("ihub/") {
                key = rest;
            } else {
                break None;
            }
        };
        match next {
            Some(target) if !target.eq_ignore_ascii_case(&current) => {
                current = target.clone();
                remapped = true;
            }
            _ => break,
        }
    }
    if remapped {
        Some(current)
    } else {
        None
    }
}

pub fn resolve_retired_model(model_id: &str) -> Option<String> {
    resolve_retired_in(&catalog_data().retired, model_id)
}

#[allow(dead_code)]
pub fn catalog_default_model() -> Option<&'static str> {
    catalog_data().default_model
}

fn lookup_thinking_levels(
    catalog: &HashMap<String, CatalogThinkingSlices>,
    kind: BackendKind,
    model_id: &str,
) -> Option<&'static [&'static str]> {
    let id = model_id.to_ascii_lowercase();
    let mut cur = id.as_str();
    let entry = loop {
        if let Some(e) = catalog.get(cur) {
            break Some(e);
        }
        if let Some(rest) = cur.strip_prefix("ihub/") {
            cur = rest;
        } else {
            break None;
        }
    }?;
    match kind {
        BackendKind::Pi => entry.pi,
        BackendKind::OpenCode => entry.opencode,
        BackendKind::Agy => entry.agy,
        _ => None,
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

/// Pull ACP's `thought_level` (Antigravity) or `effort` (OpenCode) select from a session result
/// or config update. `None` means this message does not change thinking levels (e.g. a mode-only
/// update). `Some` with an empty list means a full/model snapshot shows the model has no thinking knob.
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
    let mut has_model_opt = false;
    for opt in arr {
        let id = opt.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if id == "model" {
            has_model_opt = true;
            continue;
        }
        if id != "thought_level" && id != "effort" {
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
    // Only wipe thinking levels when this payload carries a full snapshot (with `model`),
    // not a partial response to a `mode`-only config update.
    if has_model_opt {
        Some((Vec::new(), String::new()))
    } else {
        None
    }
}

/// Current ACP session mode (`auto`/`plan` for Agy, `build`/`plan` for OpenCode).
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

/// Current active ACP model id from `configOptions[id="model"].currentValue` or `models.currentModelId`.
pub fn acp_model_from_acp(val: &Value) -> Option<String> {
    if let Some(arr) = val
        .get("result")
        .and_then(|r| r.get("configOptions"))
        .or_else(|| val.pointer("/params/update/configOptions"))
        .and_then(|v| v.as_array())
    {
        for opt in arr {
            if opt.get("id").and_then(|v| v.as_str()) == Some("model") {
                if let Some(cur) = opt
                    .get("currentValue")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    return Some(cur.to_string());
                }
            }
        }
    }
    val.pointer("/result/models/currentModelId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Available models advertised by ACP `configOptions[id="model"].options`.
pub fn acp_models_from_acp(kind: BackendKind, val: &Value) -> Option<Vec<ModelInfo>> {
    let arr = val
        .get("result")
        .and_then(|r| r.get("configOptions"))
        .or_else(|| val.pointer("/params/update/configOptions"))
        .and_then(|v| v.as_array())?;
    for opt in arr {
        if opt.get("id").and_then(|v| v.as_str()) != Some("model") {
            continue;
        }
        let opts = opt.get("options").and_then(|v| v.as_array())?;
        let models: Vec<ModelInfo> = opts
            .iter()
            .filter_map(|o| {
                let id = o.get("value").and_then(|v| v.as_str())?.trim();
                if id.is_empty() {
                    return None;
                }
                let name = o
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(id)
                    .trim()
                    .to_string();
                let lower = id.to_ascii_lowercase();
                Some(ModelInfo {
                    id: id.to_string(),
                    name,
                    provider: kind.badge().to_string(),
                    reasoning: !lower.contains("north-mini"),
                    context_window: 0,
                    max_tokens: 0,
                })
            })
            .collect();
        if !models.is_empty() {
            return Some(models);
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
    let lower = base.to_ascii_lowercase();
    if lower.contains("qwen4") {
        return match thinking {
            Some(level @ ("low" | "high" | "xhigh")) => format!("{base}#{level}"),
            _ => base.to_string(),
        };
    }
    let qwen = lower.contains("qwen");
    match thinking {
        Some(level @ ("low" | "medium" | "high")) if qwen => format!("{base}#{level}"),
        _ => base.to_string(),
    }
}

fn run_cmd_with_timeout(bin: &Path, args: &[&str], timeout: std::time::Duration) -> Option<String> {
    let mut child = std::process::Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut s = stdout;
        let _ = s.read_to_end(&mut buf);
        buf
    });
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(_) => break None,
        }
    }?;
    let bytes = reader.join().ok()?;
    if status.success() {
        Some(String::from_utf8_lossy(&bytes).into_owned())
    } else {
        None
    }
}

/// Discover models supported by a given backend CLI (blocking; call from `spawn_blocking`).
pub fn discover_backend_models(kind: BackendKind) -> Vec<ModelInfo> {
    let timeout = std::time::Duration::from_secs(12);
    match kind {
        BackendKind::Agy => {
            if let Ok(bin) = find_backend_binary(BackendKind::Agy, None) {
                if let Some(stdout) = run_cmd_with_timeout(&bin, &["models"], timeout) {
                    let parsed = parse_agy_models_output(&stdout);
                    if !parsed.is_empty() {
                        return parsed;
                    }
                }
            }
            default_models_for_backend(BackendKind::Agy)
        }
        BackendKind::Cursor => {
            if let Ok(bin) = find_backend_binary(BackendKind::Cursor, None) {
                if let Some(stdout) = run_cmd_with_timeout(&bin, &["--list-models"], timeout) {
                    let parsed = parse_cursor_models_output(&stdout);
                    if !parsed.is_empty() {
                        return parsed;
                    }
                }
            }
            default_models_for_backend(BackendKind::Cursor)
        }
        BackendKind::OpenCode => {
            if let Ok(bin) = find_backend_binary(BackendKind::OpenCode, None) {
                if let Some(stdout) = run_cmd_with_timeout(&bin, &["models"], timeout) {
                    let configured = configured_opencode_model_ids(&bin);
                    let mut list = Vec::new();
                    for line in stdout.lines() {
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
            default_models_for_backend(BackendKind::OpenCode)
        }
        BackendKind::Claude | BackendKind::Codex | BackendKind::Pi => {
            default_models_for_backend(kind)
        }
    }
}

pub fn find_backend_binary(kind: BackendKind, explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if crate::pi::rpc::is_executable_file(p) {
            return Ok(p.to_path_buf());
        }
        anyhow::bail!(
            "Specified binary is not an executable file: {}",
            p.display()
        );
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
                if crate::pi::rpc::is_executable_file(&p) {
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
        let mut scripts: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("sh"))
            .collect();
        scripts.sort();
        let mut combined = String::new();
        for path in scripts {
            if let Ok(text) = std::fs::read_to_string(&path) {
                combined.push_str(&text);
                combined.push('\n');
            }
        }
        for (cmd, bin) in resolve_ssm_stub_bins(&combined) {
            map.insert(cmd, bin);
        }
        map
    })
}

/// Parse SSM-style lazy stubs and return `(command, executable)` pairs whose
/// package `bin/` or `all/bin/` actually contains an executable command.
pub(crate) fn resolve_ssm_stub_bins(src: &str) -> Vec<(String, PathBuf)> {
    let mut vars: HashMap<String, String> = HashMap::new();
    let mut loads: Vec<(String, String)> = Vec::new();
    for raw in src.lines() {
        let mut line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("export ") {
            line = rest.trim_start();
        } else if let Some(rest) = line.strip_prefix("readonly ") {
            line = rest.trim_start();
        }
        if let Some((name, value)) = parse_quoted_assign(line) {
            if name.starts_with('[') {
                let cmd = name
                    .trim_matches(|c| c == '[' || c == ']')
                    .trim_matches(|c| c == '"' || c == '\'')
                    .to_string();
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
        for pkg_str in r_load_dot_paths(&expanded) {
            let pkg = PathBuf::from(pkg_str);
            let mut found = None;
            for candidate in [
                pkg.join("bin").join(&cmd),
                pkg.join("all").join("bin").join(&cmd),
            ] {
                if crate::pi::rpc::is_executable_file(&candidate) {
                    found = Some(candidate);
                    break;
                }
            }
            if let Some(bin) = found {
                out.push((cmd, bin));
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

/// `NAME="value"`, `NAME='value'`, or `[cmd]="value"`, with simple backslash escapes inside double quotes.
fn parse_quoted_assign(line: &str) -> Option<(String, String)> {
    let eq = line.find('=')?;
    let name = line[..eq].trim();
    let rest = line[eq + 1..].trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &rest[1..];
    let mut value = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        if quote == '"' && c == '\\' {
            if let Some(n) = chars.next() {
                value.push(n);
            }
            continue;
        }
        if c == quote {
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
            } else if let Ok(v) = std::env::var(&name) {
                out.push_str(&v);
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
        } else if let Ok(v) = std::env::var(&name) {
            out.push_str(&v);
        }
    }
    out
}

fn r_load_dot_paths(load: &str) -> Vec<&str> {
    let tokens: Vec<&str> = load.split_whitespace().collect();
    let mut paths = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "r.load.dot" {
            let mut j = i + 1;
            while j < tokens.len() && tokens[j].starts_with('-') {
                j += 1;
            }
            if let Some(raw) = tokens.get(j) {
                let path = raw.trim_matches(|c| c == '"' || c == '\'' || c == ';');
                if !path.is_empty() && !path.starts_with('$') {
                    paths.push(path);
                }
            }
            i = j + 1;
        } else {
            i += 1;
        }
    }
    paths
}

fn find_user_or_path_bins(bins: &[&str], home_rel: &[&str]) -> Option<PathBuf> {
    if let Some(p) = find_in_path_or_extra(bins) {
        return Some(p);
    }
    if let Some(home) = dirs::home_dir() {
        for rel in home_rel {
            let p = home.join(rel);
            if crate::pi::rpc::is_executable_file(&p) {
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
        .find(|p| crate::pi::rpc::is_executable_file(p))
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
        mode: AgentMode,
        permission_policy: PermissionPolicy,
        session_key: String,
        event_tx: mpsc::UnboundedSender<(String, RpcEvent)>,
        pi_extra_args: &[String],
    ) -> Result<(Self, PathBuf)> {
        let bin = find_backend_binary(kind, explicit_bin)?;
        let clamped_policy = kind.capabilities().clamp_permission(permission_policy);
        let clamped_mode = kind.capabilities().clamp_mode(mode);
        match kind {
            BackendKind::Pi => {
                let (client, mut rx) =
                    PiClient::spawn(bin.clone(), cwd, session, model, thinking, pi_extra_args)
                        .await?;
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
            BackendKind::Agy | BackendKind::OpenCode => {
                let client = AcpClient::spawn(
                    kind,
                    bin.clone(),
                    cwd,
                    session,
                    model,
                    thinking,
                    clamped_mode,
                    clamped_policy,
                    session_key,
                    event_tx,
                )
                .await?;
                Ok((AgentHandle::Acp(client), bin))
            }
            BackendKind::Cursor | BackendKind::Claude | BackendKind::Codex => {
                let client = StreamCliClient::new(
                    kind,
                    bin.clone(),
                    cwd.to_path_buf(),
                    model.map(|s| s.to_string()),
                    session.map(|s| s.to_string()),
                    thinking.map(|s| s.to_string()),
                    clamped_mode,
                    clamped_policy,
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
// ACP JSON-RPC 2.0 Client (`agy-cli acp` and `opencode acp`)
// ============================================================================

pub struct AcpClient {
    kind: BackendKind,
    stdin: Arc<Mutex<ChildStdin>>,
    child: Arc<Mutex<Child>>,
    next_id: Arc<AtomicU64>,
    shutting_down: Arc<AtomicBool>,
    session_id: Arc<Mutex<Option<String>>>,
    session_watch: watch::Receiver<Option<Result<String, String>>>,
    active_prompt_id: Arc<Mutex<Option<u64>>>,
    permission_policy: Arc<Mutex<PermissionPolicy>>,
    pending_reject_opts: Arc<Mutex<HashMap<String, Option<String>>>>,
    session_key: String,
    event_tx: mpsc::UnboundedSender<(String, RpcEvent)>,
}

async fn write_acp_json(stdin: &Arc<Mutex<ChildStdin>>, payload: &Value) -> Result<()> {
    let mut line = serde_json::to_string(payload)?;
    line.push('\n');
    let mut guard = stdin.lock().await;
    guard.write_all(line.as_bytes()).await?;
    guard.flush().await?;
    Ok(())
}

impl AcpClient {
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn(
        kind: BackendKind,
        bin: PathBuf,
        cwd: &Path,
        resume_session: Option<&str>,
        model: Option<&str>,
        thinking: Option<&str>,
        mode: AgentMode,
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
        let child_arc = Arc::new(Mutex::new(child));
        let next_id = Arc::new(AtomicU64::new(1));
        let shutting_down = Arc::new(AtomicBool::new(false));

        let session_id = Arc::new(Mutex::new(None));
        let (session_watch_tx, session_watch) = watch::channel(None);
        let active_prompt_id = Arc::new(Mutex::new(None));
        let policy_arc = Arc::new(Mutex::new(permission_policy));
        let pending_reject_opts: Arc<Mutex<HashMap<String, Option<String>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let initial_model = model
            .map(str::trim)
            .filter(|m| !m.is_empty() && *m != "agy-default" && *m != "default")
            .map(str::to_string);
        let initial_thinking = thinking
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        let resume_sid = resume_session
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let cwd_str = cwd.display().to_string();

        // Send `initialize` first (id = 1); reader task sequences session/load or session/new
        // and initial model/mode/thinking options once `initialize` responds.
        let init_id = next_id.fetch_add(1, Ordering::Relaxed);
        write_acp_json(
            &stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": init_id,
                "method": "initialize",
                "params": {
                    "protocolVersion": 1,
                    "clientCapabilities": {},
                    "clientInfo": { "name": "agent-tui", "version": env!("CARGO_PKG_VERSION") }
                }
            }),
        )
        .await?;

        let sid_bg = Arc::clone(&session_id);
        let stdin_bg = Arc::clone(&stdin);
        let child_bg = Arc::clone(&child_arc);
        let next_id_bg = Arc::clone(&next_id);
        let prompt_id_bg = Arc::clone(&active_prompt_id);
        let policy_bg = Arc::clone(&policy_arc);
        let reject_bg = Arc::clone(&pending_reject_opts);
        let tx_bg = event_tx.clone();
        let sk_bg = session_key.clone();
        let shutdown_out = Arc::clone(&shutting_down);

        tokio::spawn(async move {
            let mut initial_model_pending = initial_model;
            let mut initial_mode_pending = Some(mode);
            let mut initial_thinking_pending = initial_thinking;
            let mut resume_pending = resume_sid;
            let mut session_req_id: Option<u64> = None;
            let mut session_req_was_load = false;
            let mut loaded_session_id: Option<String> = None;
            let mut loading_session_in_flight = false;

            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if !trimmed.starts_with('{') {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };

                let resp_id = val.get("id").and_then(|v| v.as_u64());

                // 1. Handle `initialize` response -> send `session/load` (if resuming & supported) or `session/new`
                if resp_id == Some(init_id) {
                    if let Some(err) = val.get("error") {
                        let msg = err
                            .get("message")
                            .and_then(|m| m.as_str())
                            .unwrap_or("ACP initialize failed")
                            .to_string();
                        let _ = session_watch_tx.send(Some(Err(msg.clone())));
                        let _ = tx_bg.send((sk_bg.clone(), RpcEvent::Stderr(msg)));
                        continue;
                    }
                    let supports_load = val
                        .pointer("/result/agentCapabilities/loadSession")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                        || val
                            .pointer("/result/agentCapabilities/sessionCapabilities/load")
                            .is_some();
                    let rid = next_id_bg.fetch_add(1, Ordering::Relaxed);
                    session_req_id = Some(rid);
                    if let Some(rsid) = resume_pending.take().filter(|_| supports_load) {
                        session_req_was_load = true;
                        loaded_session_id = Some(rsid.clone());
                        loading_session_in_flight = true;
                        let _ = write_acp_json(
                            &stdin_bg,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": rid,
                                "method": "session/load",
                                "params": {
                                    "sessionId": rsid,
                                    "cwd": cwd_str,
                                    "mcpServers": []
                                }
                            }),
                        )
                        .await;
                    } else {
                        session_req_was_load = false;
                        let _ = write_acp_json(
                            &stdin_bg,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": rid,
                                "method": "session/new",
                                "params": {
                                    "cwd": cwd_str,
                                    "mcpServers": []
                                }
                            }),
                        )
                        .await;
                    }
                    continue;
                }

                // 2. Handle `session/load` failure -> gracefully fall back to `session/new`
                let is_session_req_resp = resp_id.is_some() && resp_id == session_req_id;
                if is_session_req_resp {
                    if let Some(err) = val.get("error") {
                        if session_req_was_load {
                            session_req_was_load = false;
                            loading_session_in_flight = false;
                            loaded_session_id = None;
                            let rid = next_id_bg.fetch_add(1, Ordering::Relaxed);
                            session_req_id = Some(rid);
                            let _ = write_acp_json(
                                &stdin_bg,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": rid,
                                    "method": "session/new",
                                    "params": {
                                        "cwd": cwd_str,
                                        "mcpServers": []
                                    }
                                }),
                            )
                            .await;
                            continue;
                        } else {
                            let msg = err
                                .get("message")
                                .and_then(|m| m.as_str())
                                .unwrap_or("ACP session/new failed")
                                .to_string();
                            let _ = session_watch_tx.send(Some(Err(msg.clone())));
                            let _ = tx_bg.send((sk_bg.clone(), RpcEvent::Stderr(msg)));
                            continue;
                        }
                    } else if session_req_was_load {
                        loading_session_in_flight = false;
                    }
                }

                // 3. Capture sessionId from session/new or session/load response
                let captured_sid = val
                    .get("result")
                    .and_then(|r| r.get("sessionId"))
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        if is_session_req_resp && session_req_was_load && val.get("error").is_none()
                        {
                            loaded_session_id.clone()
                        } else {
                            None
                        }
                    });
                if let Some(sid) = captured_sid {
                    session_req_id = None;
                    let sid = sid.as_str();
                    // Apply initial model, mode, and thinking sequentially BEFORE unblocking
                    // prompt() / external calls so there is zero race between set_model and thought_level.
                    if let Some(m) = initial_model_pending.take() {
                        let rid = next_id_bg.fetch_add(1, Ordering::Relaxed);
                        let _ = write_acp_json(
                            &stdin_bg,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": rid,
                                "method": "session/set_model",
                                "params": { "sessionId": sid, "modelId": m }
                            }),
                        )
                        .await;
                    }
                    if let Some(init_mode) = initial_mode_pending.take() {
                        if let Some(mode_val) = Self::acp_mode_id(kind, init_mode) {
                            let rid = next_id_bg.fetch_add(1, Ordering::Relaxed);
                            let _ = write_acp_json(
                                &stdin_bg,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": rid,
                                    "method": "session/set_config_option",
                                    "params": {
                                        "sessionId": sid,
                                        "configId": "mode",
                                        "value": mode_val
                                    }
                                }),
                            )
                            .await;
                        }
                    }
                    if let Some(lvl) = initial_thinking_pending.take() {
                        let rid = next_id_bg.fetch_add(1, Ordering::Relaxed);
                        let _ = write_acp_json(
                            &stdin_bg,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": rid,
                                "method": "session/set_config_option",
                                "params": {
                                    "sessionId": sid,
                                    "configId": Self::acp_thinking_config_id(kind),
                                    "value": lvl
                                }
                            }),
                        )
                        .await;
                    }
                    *sid_bg.lock().await = Some(sid.to_string());
                    let _ = session_watch_tx.send(Some(Ok(sid.to_string())));
                    let _ =
                        tx_bg.send((sk_bg.clone(), RpcEvent::BackendSessionId(sid.to_string())));
                }

                // 4. Sync ACP models, active model, thinking levels, and mode from configOptions
                if let Some(models) = acp_models_from_acp(kind, &val) {
                    let _ = tx_bg.send((sk_bg.clone(), RpcEvent::Models(models)));
                }
                if let Some(model_id) = acp_model_from_acp(&val) {
                    let _ = tx_bg.send((sk_bg.clone(), RpcEvent::BackendModel(model_id)));
                }
                if let Some((levels, current)) = thought_levels_from_acp(&val) {
                    let _ =
                        tx_bg.send((sk_bg.clone(), RpcEvent::ThoughtLevels { levels, current }));
                }
                if let Some(mode_str) = agy_mode_from_acp(&val) {
                    let _ = tx_bg.send((sk_bg.clone(), RpcEvent::BackendMode(mode_str)));
                }

                // 5. Handle bidirectional ACP permission requests
                if let Some((req_id, tool_name, detail, allow_opt, reject_opt)) =
                    parse_acp_permission_request_full(&val)
                {
                    let pol = *policy_bg.lock().await;
                    match pol {
                        PermissionPolicy::FullAuto => {
                            let _ =
                                write_acp_permission_response(&stdin_bg, req_id, Some(&allow_opt))
                                    .await;
                        }
                        PermissionPolicy::ReadOnly => {
                            let _ = write_acp_permission_response(
                                &stdin_bg,
                                req_id,
                                reject_opt.as_deref(),
                            )
                            .await;
                            let _ = tx_bg.send((
                                sk_bg.clone(),
                                RpcEvent::Stderr(format!(
                                    "Read-Only policy denied tool: {tool_name}"
                                )),
                            ));
                        }
                        PermissionPolicy::Ask => {
                            reject_bg
                                .lock()
                                .await
                                .insert(req_id.to_string(), reject_opt);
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

                // 6. Route prompt responses vs non-prompt JSON-RPC errors cleanly
                let is_active_prompt = {
                    let cur = *prompt_id_bg.lock().await;
                    cur.is_some() && resp_id == cur
                };
                if val.get("error").is_some() && !is_active_prompt {
                    let msg = val
                        .pointer("/error/message")
                        .and_then(|m| m.as_str())
                        .unwrap_or("ACP error")
                        .to_string();
                    let _ = tx_bg.send((sk_bg.clone(), RpcEvent::Stderr(msg)));
                    continue;
                }
                if is_active_prompt && (val.get("result").is_some() || val.get("error").is_some()) {
                    *prompt_id_bg.lock().await = None;
                }

                if val.get("method").is_some() || is_active_prompt {
                    for ev in parse_acp_message(&val) {
                        if loading_session_in_flight
                            && matches!(
                                ev,
                                RpcEvent::ThinkingDelta(_)
                                    | RpcEvent::TextDelta(_)
                                    | RpcEvent::ToolStart { .. }
                                    | RpcEvent::ToolUpdate { .. }
                                    | RpcEvent::ToolEnd { .. }
                            )
                        {
                            continue;
                        }
                        let _ = tx_bg.send((sk_bg.clone(), ev));
                    }
                }
            }

            let code = child_bg
                .lock()
                .await
                .wait()
                .await
                .ok()
                .and_then(|s| s.code());
            if !shutdown_out.load(Ordering::SeqCst) {
                let _ = session_watch_tx.send(Some(Err(format!(
                    "{} ACP server exited ({code:?})",
                    kind.badge()
                ))));
                let _ = tx_bg.send((sk_bg, RpcEvent::ProcessExited(code)));
            }
        });

        let tx_err = event_tx.clone();
        let sk_err = session_key.clone();
        let shutdown_err = Arc::clone(&shutting_down);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if is_shell_env_noise(&line) || shutdown_err.load(Ordering::SeqCst) {
                    continue;
                }
                if !line.trim().is_empty() {
                    let _ =
                        tx_err.send((sk_err.clone(), RpcEvent::Stderr(line.trim().to_string())));
                }
            }
        });

        let default_m = if kind == BackendKind::OpenCode {
            "default"
        } else {
            "agy-default"
        };
        let model_name = model
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or(default_m)
            .to_string();
        let init_levels = kind.thinking_levels_for(&model_name);
        let init_thinking = thinking
            .and_then(|t| {
                init_levels
                    .iter()
                    .copied()
                    .find(|l| l.eq_ignore_ascii_case(t))
            })
            .or_else(|| {
                init_levels
                    .iter()
                    .copied()
                    .find(|&l| l == "medium" || l == "default")
            })
            .or_else(|| init_levels.first().copied())
            .unwrap_or("")
            .to_string();
        let _ = event_tx.send((
            session_key.clone(),
            RpcEvent::State(PiState {
                model: Some(ModelInfo {
                    id: model_name.clone(),
                    name: model_name,
                    provider: kind.badge().to_string(),
                    reasoning: !init_levels.is_empty(),
                    context_window: 0,
                    max_tokens: 0,
                }),
                thinking_level: init_thinking,
                ..Default::default()
            }),
        ));

        Ok(Self {
            kind,
            stdin,
            child: child_arc,
            next_id,
            shutting_down,
            session_id,
            session_watch,
            active_prompt_id,
            permission_policy: policy_arc,
            pending_reject_opts,
            session_key,
            event_tx,
        })
    }

    async fn send_rpc(&self, method: &str, params: Value) -> Result<u64> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        write_acp_json(&self.stdin, &payload).await?;
        Ok(id)
    }

    async fn send_notification(&self, method: &str, params: Value) -> Result<()> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        write_acp_json(&self.stdin, &payload).await
    }

    pub async fn prompt(&self, message: &str) -> Result<()> {
        let sid = self.wait_for_session_id().await?;
        let req_id = self
            .send_rpc(
                "session/prompt",
                json!({
                    "sessionId": sid,
                    "prompt": [{ "type": "text", "text": message }]
                }),
            )
            .await?;
        *self.active_prompt_id.lock().await = Some(req_id);
        let _ = self
            .event_tx
            .send((self.session_key.clone(), RpcEvent::AgentStart));
        let _ = self
            .event_tx
            .send((self.session_key.clone(), RpcEvent::AssistantMessageStart));
        Ok(())
    }

    pub async fn cancel(&self) -> Result<()> {
        let Some(sid) = self.session_id.lock().await.clone() else {
            return Ok(());
        };
        // Per ACP spec, `session/cancel` is a JSON-RPC notification (no `id`).
        self.send_notification("session/cancel", json!({ "sessionId": sid }))
            .await?;
        // Clear active_prompt_id and end turn cleanly if server does not reply immediately.
        if self.active_prompt_id.lock().await.take().is_some() {
            let _ = self
                .event_tx
                .send((self.session_key.clone(), RpcEvent::AgentEnd));
        }
        Ok(())
    }

    pub async fn set_mode(&self, mode: AgentMode) -> Result<()> {
        let Some(value) = Self::acp_mode_id(self.kind, mode) else {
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
    #[allow(dead_code)]
    pub fn agy_mode_id(mode: AgentMode) -> Option<&'static str> {
        Self::acp_mode_id(BackendKind::Agy, mode)
    }

    /// Backend-specific ACP mode ids (`agy`: `auto`/`plan`, `opencode`: `build`/`plan`).
    pub fn acp_mode_id(kind: BackendKind, mode: AgentMode) -> Option<&'static str> {
        match (kind, mode) {
            (BackendKind::OpenCode, AgentMode::Agent) => Some("build"),
            (BackendKind::OpenCode, AgentMode::Plan) => Some("plan"),
            (_, AgentMode::Agent) => Some("auto"),
            (_, AgentMode::Plan) => Some("plan"),
            (_, AgentMode::Ask) => None,
        }
    }

    pub fn acp_thinking_config_id(kind: BackendKind) -> &'static str {
        if kind == BackendKind::OpenCode {
            "effort"
        } else {
            "thought_level"
        }
    }

    pub async fn set_thinking_level(&self, level: &str) -> Result<()> {
        let sid = self.wait_for_session_id().await?;
        self.send_rpc(
            "session/set_config_option",
            json!({
                "sessionId": sid,
                "configId": Self::acp_thinking_config_id(self.kind),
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
        if let Some(sid) = self.session_id.lock().await.clone() {
            if !sid.is_empty() {
                return Ok(sid);
            }
        }
        let mut rx = self.session_watch.clone();
        let wait = async {
            loop {
                if let Some(res) = rx.borrow().clone() {
                    return res.map_err(|e| anyhow::anyhow!(e));
                }
                if rx.changed().await.is_err() {
                    anyhow::bail!("{} ACP session closed before ready", self.kind.badge());
                }
            }
        };
        match tokio::time::timeout(std::time::Duration::from_secs(10), wait).await {
            Ok(res) => res,
            Err(_) => anyhow::bail!(
                "{} ACP session is not ready yet; please try again in a moment",
                self.kind.badge()
            ),
        }
    }

    pub async fn set_permission_policy(&self, policy: PermissionPolicy) {
        *self.permission_policy.lock().await = policy;
    }

    pub async fn respond_permission(
        &self,
        request_id: Value,
        option_id: Option<&str>,
    ) -> Result<()> {
        let reject_fallback = self
            .pending_reject_opts
            .lock()
            .await
            .remove(&request_id.to_string())
            .flatten();
        let chosen = option_id.or(reject_fallback.as_deref());
        write_acp_permission_response(&self.stdin, request_id, chosen).await
    }

    pub async fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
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
    write_acp_json(stdin, &payload).await
}

/// Parse an ACP `session/request_permission` JSON-RPC request, returning
/// `(request_id, tool_name, detail, allow_option_id)`.
#[allow(dead_code)]
pub fn parse_acp_permission_request(val: &Value) -> Option<(Value, String, String, String)> {
    let (id, name, detail, allow, _reject) = parse_acp_permission_request_full(val)?;
    Some((id, name, detail, allow))
}

/// Parse an ACP `session/request_permission` JSON-RPC request including its optional reject optionId.
pub fn parse_acp_permission_request_full(
    val: &Value,
) -> Option<(Value, String, String, String, Option<String>)> {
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
    let opts = params.get("options").and_then(|o| o.as_array());
    let allow_opt = opts
        .and_then(|arr| {
            arr.iter()
                .find(|opt| {
                    opt.get("kind")
                        .and_then(|k| k.as_str())
                        .is_some_and(|k| k.starts_with("allow"))
                })
                .and_then(|opt| opt.get("optionId"))
                .and_then(|s| s.as_str())
        })
        .unwrap_or("allow_once")
        .to_string();
    let reject_opt = opts.and_then(|arr| {
        arr.iter()
            .find(|opt| {
                opt.get("kind")
                    .and_then(|k| k.as_str())
                    .is_some_and(|k| k.starts_with("reject") || k.starts_with("deny"))
            })
            .and_then(|opt| opt.get("optionId"))
            .and_then(|s| s.as_str())
            .map(str::to_string)
    });
    Some((req_id, tool_name, detail, allow_opt, reject_opt))
}

fn extract_acp_tool_output(upd: &Value) -> String {
    if let Some(v) = upd.get("rawOutput") {
        if let Some(s) = v.as_str() {
            if !s.is_empty() {
                return s.to_string();
            }
        } else if !v.is_null() {
            return v.to_string();
        }
    }
    if let Some(arr) = upd.get("content").and_then(|c| c.as_array()) {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(t) = item
                .pointer("/content/text")
                .or_else(|| item.get("text"))
                .and_then(|s| s.as_str())
            {
                parts.push(t.to_string());
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    if let Some(v) = upd.pointer("/rawInput/output") {
        if let Some(s) = v.as_str() {
            if !s.is_empty() {
                return s.to_string();
            }
        } else if !v.is_null() {
            return v.to_string();
        }
    }
    String::new()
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
                        .or_else(|| upd.get("id"))
                        .or_else(|| upd.get("callId"))
                        .and_then(|s| s.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let name = upd
                        .get("title")
                        .or_else(|| upd.get("kind"))
                        .and_then(|s| s.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let raw_input = upd.get("rawInput");
                    let args = raw_input
                        .and_then(|ri| ri.get("input"))
                        .cloned()
                        .or_else(|| raw_input.cloned())
                        .unwrap_or(Value::Null);
                    let status = upd
                        .get("status")
                        .or_else(|| raw_input.and_then(|ri| ri.get("status")))
                        .and_then(|s| s.as_str())
                        .unwrap_or("");
                    out.push(RpcEvent::ToolStart {
                        tool_call_id: id.clone(),
                        tool_name: name.clone(),
                        args,
                    });
                    if matches!(status, "completed" | "failed" | "cancelled") {
                        let output = extract_acp_tool_output(upd);
                        out.push(RpcEvent::ToolEnd {
                            tool_call_id: id,
                            tool_name: name,
                            output,
                            is_error: status == "failed" || status == "cancelled",
                            duration_ms: None,
                        });
                    }
                }
                "tool_call_update" => {
                    let id = upd
                        .get("toolCallId")
                        .or_else(|| upd.get("id"))
                        .or_else(|| upd.get("callId"))
                        .and_then(|s| s.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let name = upd
                        .get("title")
                        .or_else(|| upd.get("kind"))
                        .and_then(|s| s.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let status = upd.get("status").and_then(|s| s.as_str()).unwrap_or("");
                    let output = extract_acp_tool_output(upd);
                    if status == "completed" || status == "failed" || status == "cancelled" {
                        out.push(RpcEvent::ToolEnd {
                            tool_call_id: id,
                            tool_name: name,
                            output,
                            is_error: status == "failed" || status == "cancelled",
                            duration_ms: None,
                        });
                    } else if !output.is_empty() {
                        out.push(RpcEvent::ToolUpdate {
                            tool_call_id: id,
                            tool_name: name,
                            output,
                        });
                    }
                }
                "available_commands_update" => {
                    if let Some(arr) = upd.get("availableCommands").and_then(|v| v.as_array()) {
                        let cmds: Vec<crate::pi::rpc::PiCommandInfo> = arr
                            .iter()
                            .filter_map(|c| {
                                let name = c.get("name")?.as_str()?.trim();
                                if name.is_empty() {
                                    return None;
                                }
                                let description = c
                                    .get("description")
                                    .and_then(|d| d.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                Some(crate::pi::rpc::PiCommandInfo {
                                    name: name.trim_start_matches('/').to_string(),
                                    description,
                                    source: "acp".to_string(),
                                })
                            })
                            .collect();
                        out.push(RpcEvent::Commands(cmds));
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
// Streaming NDJSON CLI Client (`cursor-agent`, `claude`, `codex`)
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
    turn_id: Arc<AtomicU64>,
    active_child: Arc<Mutex<Option<(u64, Child)>>>,
    session_key: String,
    event_tx: mpsc::UnboundedSender<(String, RpcEvent)>,
}

impl Drop for StreamCliClient {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.active_child.try_lock() {
            if let Some((_, mut child)) = guard.take() {
                let _ = child.start_kill();
            }
        }
    }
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
            turn_id: Arc::new(AtomicU64::new(0)),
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
        let levels = self.kind.thinking_levels_for(&name);
        let thinking_level = self
            .thinking
            .try_lock()
            .ok()
            .and_then(|t| t.clone())
            .filter(|t| levels.iter().any(|l| l.eq_ignore_ascii_case(t)))
            .or_else(|| {
                levels
                    .iter()
                    .copied()
                    .find(|&l| l == "medium" || l == "default")
                    .or_else(|| levels.first().copied())
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let _ = self.event_tx.send((
            self.session_key.clone(),
            RpcEvent::State(PiState {
                model: Some(ModelInfo {
                    id: name.clone(),
                    name,
                    provider: self.kind.badge().to_string(),
                    reasoning: !levels.is_empty(),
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

        let my_turn = self.turn_id.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut slot = self.active_child.lock().await;
            if let Some((_, mut prev)) = slot.take() {
                let _ = prev.kill().await;
            }
            *slot = Some((my_turn, child));
        }

        let kind = self.kind;
        let tx = self.event_tx.clone();
        let sk = self.session_key.clone();
        let resume_arc = Arc::clone(&self.resume_id);
        let child_arc = Arc::clone(&self.active_child);
        let turn_arc = Arc::clone(&self.turn_id);

        let _ = tx.send((sk.clone(), RpcEvent::AgentStart));
        let _ = tx.send((sk.clone(), RpcEvent::AssistantMessageStart));

        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let mut saw_partial_delta = false;
            let mut non_json_lines: Vec<String> = Vec::new();
            while let Ok(Some(line)) = lines.next_line().await {
                if turn_arc.load(Ordering::SeqCst) != my_turn {
                    break;
                }
                let trimmed = line.trim();
                if trimmed.is_empty() || is_shell_env_noise(trimmed) {
                    continue;
                }
                if !trimmed.starts_with('{') {
                    if non_json_lines.len() < 8 {
                        non_json_lines.push(trimmed.to_string());
                    }
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                    if let Some(sid) = val
                        .get("session_id")
                        .or_else(|| val.get("sessionId"))
                        .or_else(|| val.get("sessionID"))
                        .or_else(|| val.get("thread_id"))
                        .and_then(|s| s.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        let mut guard = resume_arc.lock().await;
                        if guard.as_deref() != Some(sid) {
                            *guard = Some(sid.to_string());
                            drop(guard);
                            let _ =
                                tx.send((sk.clone(), RpcEvent::BackendSessionId(sid.to_string())));
                        }
                    }
                    for ev in parse_stream_json_line_for(kind, &val, &mut saw_partial_delta) {
                        let _ = tx.send((sk.clone(), ev));
                    }
                }
            }
            // Wait for exit only if our turn is still the active turn (never steal a newer child!)
            let mut exit_status = None;
            {
                let mut slot = child_arc.lock().await;
                if slot.as_ref().is_some_and(|(id, _)| *id == my_turn) {
                    if let Some((_, mut c)) = slot.take() {
                        exit_status = c.wait().await.ok();
                    }
                }
            }
            if turn_arc.load(Ordering::SeqCst) == my_turn {
                let err_msg = match exit_status {
                    Some(st) if !st.success() => {
                        let detail = if non_json_lines.is_empty() {
                            format!("{} exited with {st}", kind.badge())
                        } else {
                            format!(
                                "{} exited with {st}: {}",
                                kind.badge(),
                                non_json_lines.join(" | ")
                            )
                        };
                        Some(detail)
                    }
                    _ => None,
                };
                let _ = tx.send((
                    sk.clone(),
                    RpcEvent::AssistantMessageEnd {
                        usage: None,
                        error_message: err_msg,
                    },
                ));
                let _ = tx.send((sk, RpcEvent::AgentEnd));
            }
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
        // Advance turn_id so any in-flight reader task stops without emitting a second AgentEnd.
        self.turn_id.fetch_add(1, Ordering::SeqCst);
        let had_child = if let Some((_, mut c)) = self.active_child.lock().await.take() {
            let _ = c.kill().await;
            let _ = c.wait().await;
            true
        } else {
            false
        };
        if had_child {
            let _ = self
                .event_tx
                .send((self.session_key.clone(), RpcEvent::AgentEnd));
        }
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
                "--trust".into(),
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
            args.push("--".into());
            args.push(message.into());
        }
        BackendKind::OpenCode => {
            args.extend(["run".into(), "--format".into(), "json".into()]);
            if policy == PermissionPolicy::FullAuto && mode == AgentMode::Agent {
                args.push("--auto".into());
            }
            if mode == AgentMode::Plan {
                args.extend(["--agent".into(), "plan".into()]);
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
            args.push("--".into());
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
            let perm_mode = if mode != AgentMode::Agent {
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
            args.push("--".into());
            args.push(message.into());
        }
        BackendKind::Codex => {
            let resume_sid = resume.filter(|s| !s.is_empty());
            if resume_sid.is_some() {
                args.extend(["exec".into(), "resume".into(), "--json".into()]);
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
            if let Some(sid) = resume_sid {
                args.push(sid.into());
            }
            args.push("--".into());
            args.push(message.into());
        }
        _ => anyhow::bail!("Unsupported stream CLI kind"),
    }
    Ok(args)
}

/// Parses streaming NDJSON events emitted by `cursor-agent`, `opencode`, `claude`, and `codex`.
#[allow(dead_code)]
pub fn parse_stream_json_line(val: &Value) -> Vec<RpcEvent> {
    let mut saw_partial = false;
    parse_stream_json_line_for(BackendKind::Cursor, val, &mut saw_partial)
}

/// Backend-aware NDJSON stream parser with partial-delta deduplication.
pub fn parse_stream_json_line_for(
    kind: BackendKind,
    val: &Value,
    saw_partial_delta: &mut bool,
) -> Vec<RpcEvent> {
    let mut out = Vec::new();
    let t = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match t {
        // Claude Code system init carries real `slash_commands`
        "system" => {
            if val.get("subtype").and_then(|v| v.as_str()) == Some("init") {
                if let Some(arr) = val.get("slash_commands").and_then(|v| v.as_array()) {
                    let cmds: Vec<crate::pi::rpc::PiCommandInfo> = arr
                        .iter()
                        .filter_map(|v| v.as_str())
                        .map(|s| s.trim().trim_start_matches('/'))
                        .filter(|s| !s.is_empty())
                        .map(|s| crate::pi::rpc::PiCommandInfo {
                            name: s.to_string(),
                            description: "Claude Code command".to_string(),
                            source: "claude".to_string(),
                        })
                        .collect();
                    if !cmds.is_empty() {
                        out.push(RpcEvent::Commands(cmds));
                    }
                }
            }
        }
        // cursor-agent / opencode thinking chunks
        "thinking" | "reasoning" => {
            // Cursor emits subtype:"delta" while streaming and subtype:"completed" at the end.
            if val.get("subtype").and_then(|v| v.as_str()) == Some("completed") {
                return out;
            }
            if let Some(txt) = val
                .get("text")
                .or_else(|| val.get("delta"))
                .or_else(|| val.get("part").and_then(|p| p.get("text")))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                *saw_partial_delta = true;
                out.push(RpcEvent::ThinkingDelta(txt.to_string()));
            }
        }
        "text" => {
            if let Some(txt) = val
                .get("text")
                .or_else(|| val.get("part").and_then(|p| p.get("text")))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                *saw_partial_delta = true;
                out.push(RpcEvent::TextDelta(txt.to_string()));
            }
        }
        "assistant" => {
            // Cursor emits incremental `assistant` chunks with `--stream-partial-output` and a
            // final assembled `assistant` message with a `timestamp_ms` absent or matching full text.
            // Claude emits `stream_event` deltas AND a final assembled `assistant` message.
            let is_claude_assembled = kind == BackendKind::Claude && *saw_partial_delta;
            if let Some(arr) = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
            {
                for item in arr {
                    let it = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    match it {
                        "text" if !is_claude_assembled => {
                            if let Some(s) = item.get("text").and_then(|v| v.as_str()) {
                                out.push(RpcEvent::TextDelta(s.to_string()));
                            }
                        }
                        "thinking" if !is_claude_assembled => {
                            if let Some(s) = item
                                .get("thinking")
                                .or_else(|| item.get("text"))
                                .and_then(|v| v.as_str())
                            {
                                out.push(RpcEvent::ThinkingDelta(s.to_string()));
                            }
                        }
                        "tool_use" => {
                            let id = item
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("tool")
                                .to_string();
                            let name = item
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("tool")
                                .to_string();
                            let args = item.get("input").cloned().unwrap_or(Value::Null);
                            out.push(RpcEvent::ToolStart {
                                tool_call_id: id,
                                tool_name: name,
                                args,
                            });
                        }
                        _ => {}
                    }
                }
            }
        }
        // Claude Code emits tool results inside `user` messages
        "user" => {
            if let Some(arr) = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
            {
                for item in arr {
                    if item.get("type").and_then(|v| v.as_str()) == Some("tool_result") {
                        let id = item
                            .get("tool_use_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("tool")
                            .to_string();
                        let is_error = item
                            .get("is_error")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let output = item
                            .get("content")
                            .map(|c| {
                                if let Some(s) = c.as_str() {
                                    s.to_string()
                                } else if let Some(blocks) = c.as_array() {
                                    blocks
                                        .iter()
                                        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                } else {
                                    c.to_string()
                                }
                            })
                            .unwrap_or_default();
                        out.push(RpcEvent::ToolEnd {
                            tool_call_id: id,
                            tool_name: "tool".to_string(),
                            output,
                            is_error,
                            duration_ms: None,
                        });
                    }
                }
            }
        }
        "tool_call" | "tool_use" => {
            let sub = val.get("subtype").and_then(|v| v.as_str()).unwrap_or("");
            // Handle Cursor nested `val["tool_call"][<toolKey>]` schema
            if let Some(tc_obj) = val.get("tool_call").and_then(|v| v.as_object()) {
                let id = val
                    .get("call_id")
                    .or_else(|| val.get("id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                if let Some((tool_key, payload)) = tc_obj.iter().next() {
                    let clean_name = tool_key
                        .strip_suffix("ToolCall")
                        .unwrap_or(tool_key)
                        .to_string();
                    if sub == "completed" {
                        let res = payload.get("result");
                        let is_error = res
                            .and_then(|r| r.get("error").or_else(|| r.get("rejected")))
                            .is_some();
                        let output = res.map(|r| r.to_string()).unwrap_or_default();
                        out.push(RpcEvent::ToolEnd {
                            tool_call_id: id,
                            tool_name: clean_name,
                            output,
                            is_error,
                            duration_ms: None,
                        });
                    } else {
                        let args = payload.get("args").cloned().unwrap_or(Value::Null);
                        out.push(RpcEvent::ToolStart {
                            tool_call_id: id,
                            tool_name: clean_name,
                            args,
                        });
                    }
                    return out;
                }
            }

            // Handle OpenCode `part.callID` / `part.state.{status,input,output,error}` schema
            if let Some(part) = val.get("part") {
                let id = part
                    .get("callID")
                    .or_else(|| val.get("call_id"))
                    .or_else(|| val.get("id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let name = part
                    .get("tool")
                    .or_else(|| val.get("tool"))
                    .or_else(|| val.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let state = part.get("state");
                let status = state
                    .and_then(|s| s.get("status"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if status == "completed" || status == "error" || sub == "completed" {
                    let is_error = status == "error";
                    let output = state
                        .and_then(|s| s.get("output").or_else(|| s.get("error")))
                        .map(|v| {
                            v.as_str()
                                .map(str::to_string)
                                .unwrap_or_else(|| v.to_string())
                        })
                        .unwrap_or_default();
                    out.push(RpcEvent::ToolEnd {
                        tool_call_id: id,
                        tool_name: name,
                        output,
                        is_error,
                        duration_ms: None,
                    });
                } else {
                    let args = state
                        .and_then(|s| s.get("input"))
                        .cloned()
                        .or_else(|| state.cloned())
                        .unwrap_or(Value::Null);
                    out.push(RpcEvent::ToolStart {
                        tool_call_id: id,
                        tool_name: name,
                        args,
                    });
                }
                return out;
            }

            // Generic flat `tool_call` / `tool_use` fallback
            let id = val
                .get("call_id")
                .or_else(|| val.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string();
            let name = val
                .get("tool")
                .or_else(|| val.get("name"))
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
                                *saw_partial_delta = true;
                                out.push(RpcEvent::TextDelta(s.to_string()));
                            }
                        } else if dt == "thinking_delta" {
                            if let Some(s) = delta.get("thinking").and_then(|v| v.as_str()) {
                                *saw_partial_delta = true;
                                out.push(RpcEvent::ThinkingDelta(s.to_string()));
                            }
                        }
                    }
                }
            }
        }
        // Claude Code / Cursor final result event (usage & errors)
        "result" => {
            let is_err = val
                .get("is_error")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if is_err {
                if let Some(msg) = val
                    .get("result")
                    .or_else(|| val.get("error"))
                    .and_then(|v| v.as_str())
                {
                    out.push(RpcEvent::Stderr(msg.to_string()));
                }
            }
            if let Some(u) = val.get("usage") {
                let input = u
                    .get("input_tokens")
                    .or_else(|| u.get("input"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let output = u
                    .get("output_tokens")
                    .or_else(|| u.get("output"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let total = input.saturating_add(output);
                if total > 0 {
                    out.push(RpcEvent::AssistantMessageEnd {
                        usage: Some(crate::pi::rpc::TokenUsage {
                            input,
                            output,
                            total,
                        }),
                        error_message: None,
                    });
                }
            }
        }
        // OpenAI Codex exec --json events
        "item.started" => {
            if let Some(item) = val.get("item") {
                let it = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("cmd")
                    .to_string();
                match it {
                    "command_execution" => {
                        let cmd = item.get("command").cloned().unwrap_or(Value::Null);
                        out.push(RpcEvent::ToolStart {
                            tool_call_id: id,
                            tool_name: "bash".to_string(),
                            args: json!({ "command": cmd }),
                        });
                    }
                    "file_change" => {
                        out.push(RpcEvent::ToolStart {
                            tool_call_id: id,
                            tool_name: "edit".to_string(),
                            args: item.get("changes").cloned().unwrap_or(Value::Null),
                        });
                    }
                    "mcp_tool_call" | "web_search" => {
                        let name = item
                            .get("tool")
                            .and_then(|v| v.as_str())
                            .unwrap_or(it)
                            .to_string();
                        let args = item
                            .get("arguments")
                            .or_else(|| item.get("query"))
                            .cloned()
                            .unwrap_or(Value::Null);
                        out.push(RpcEvent::ToolStart {
                            tool_call_id: id,
                            tool_name: name,
                            args,
                        });
                    }
                    _ => {}
                }
            }
        }
        "item.completed" => {
            if let Some(item) = val.get("item") {
                let it = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("cmd")
                    .to_string();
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
                    "file_change" => {
                        let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("");
                        let output = item
                            .get("changes")
                            .map(|c| c.to_string())
                            .unwrap_or_default();
                        out.push(RpcEvent::ToolEnd {
                            tool_call_id: id,
                            tool_name: "edit".to_string(),
                            output,
                            is_error: status == "failed",
                            duration_ms: None,
                        });
                    }
                    "mcp_tool_call" | "web_search" => {
                        let name = item
                            .get("tool")
                            .and_then(|v| v.as_str())
                            .unwrap_or(it)
                            .to_string();
                        let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("");
                        let output = item
                            .get("result")
                            .or_else(|| item.get("error"))
                            .map(|v| v.to_string())
                            .unwrap_or_default();
                        out.push(RpcEvent::ToolEnd {
                            tool_call_id: id,
                            tool_name: name,
                            output,
                            is_error: status == "failed" || item.get("error").is_some(),
                            duration_ms: None,
                        });
                    }
                    _ => {}
                }
            }
        }
        "turn.failed" | "error" => {
            let msg = val
                .get("message")
                .or_else(|| val.pointer("/error/data/message"))
                .or_else(|| val.pointer("/error/message"))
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

        // Codex: FullAuto -> --full-auto, ReadOnly -> --sandbox read-only, resume -> exec resume [flags] <id> -- <msg>
        let cdx_auto = build_stream_cli_args(
            BackendKind::Codex,
            PermissionPolicy::FullAuto,
            None,
            Some("th-9"),
            "go",
        )
        .unwrap();
        assert!(cdx_auto.contains(&"--full-auto".to_string()));
        assert_eq!(&cdx_auto[..2], &["exec", "resume"]);
        assert!(cdx_auto.contains(&"th-9".to_string()));
        assert!(cdx_auto.windows(2).any(|w| w == ["--", "go"]));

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

        // Agy: supports all 3 permissions, thought_level thinking levels, ACP native commands
        let agy = BackendKind::Agy.capabilities();
        assert_eq!(agy.permissions.len(), 3);
        assert!(agy.supports_thinking());
        assert!(!agy.supports_compact);
        assert!(agy.supports_backend_commands);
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
            &["off", "low", "medium", "high"][..]
        );
        assert_eq!(
            BackendKind::OpenCode.thinking_levels_for("ihub/sg/qwen3.8-27b"),
            &["default", "low", "medium", "high"][..]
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
        assert_eq!(
            BackendKind::Pi.thinking_levels_for("qwen4-35b-a3b"),
            &["off", "low", "high", "xhigh"][..]
        );
        assert_eq!(
            BackendKind::OpenCode.thinking_levels_for("ihub/qwen4-35b-a3b"),
            &["default", "low", "high"][..]
        );
        assert!(BackendKind::Agy
            .thinking_levels_for("qwen4-35b-a3b")
            .is_empty());

        let qwen4_med = build_stream_cli_args_with_options(
            BackendKind::OpenCode,
            PermissionPolicy::Ask,
            AgentMode::Agent,
            Some("medium"),
            Some("ihub/qwen4-35b-a3b"),
            None,
            "hi",
        )
        .unwrap();
        assert!(qwen4_med.iter().any(|a| a == "ihub/qwen4-35b-a3b"));

        let custom_json = r#"{
            "models": {
                "qwen5-next": {
                    "pi": ["off", "xhigh"],
                    "opencode": ["default", "high"],
                    "agy": []
                }
            }
        }"#;
        let parsed = parse_catalog_thinking(custom_json).expect("valid catalog json");
        assert_eq!(
            lookup_thinking_levels(&parsed, BackendKind::Pi, "ihub/qwen5-next"),
            Some(&["off", "xhigh"][..])
        );
        assert_eq!(
            lookup_thinking_levels(&parsed, BackendKind::OpenCode, "ihub/qwen5-next"),
            Some(&["default", "high"][..])
        );
        assert_eq!(
            lookup_thinking_levels(&parsed, BackendKind::Agy, "qwen5-next"),
            Some(&[][..])
        );
        assert!(!qwen4_med.iter().any(|a| a == "ihub/qwen4-35b-a3b#medium"));

        let qwen4_high = build_stream_cli_args_with_options(
            BackendKind::OpenCode,
            PermissionPolicy::Ask,
            AgentMode::Agent,
            Some("high"),
            Some("ihub/qwen4-35b-a3b"),
            None,
            "hi",
        )
        .unwrap();
        assert!(qwen4_high.iter().any(|a| a == "ihub/qwen4-35b-a3b#high"));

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
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [
                pi_bin.join("pi"),
                agy_bin.join("agy"),
                agy_bin.join("agy-cli"),
            ] {
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }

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

    #[tokio::test]
    async fn acp_protocol_replay_over_real_pipes_for_agy_and_opencode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "agent-tui-acp-replay-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("requests.jsonl");
        let fake_bin = dir.join("fake-acp");
        let script = format!(
            r#"#!/usr/bin/env python3
import sys, json

log_file = open({log:?}, "a", buffering=1)
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    log_file.write(raw + "\n")
    msg = json.loads(raw)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"protocolVersion":1,"agentCapabilities":{{"loadSession":True}}}}}}), flush=True)
    elif m == "session/new":
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"sessionId":"acp-ses-1","configOptions":[
            {{"id":"model","currentValue":"gemini-4-neon","options":[{{"value":"gemini-4-neon","name":"Gemini 4 Neon"}}]}},
            {{"id":"thought_level","currentValue":"high","options":[{{"value":"low"}},{{"value":"high"}}]}},
            {{"id":"mode","currentValue":"auto","options":[{{"value":"auto"}},{{"value":"plan"}}]}}
        ]}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"acp-ses-1","update":{{"sessionUpdate":"available_commands_update","availableCommands":[
            {{"name":"goal","description":"Run until finished"}},
            {{"name":"compact","description":"Compact context"}}
        ]}}}}}}), flush=True)
    elif m == "session/load":
        sid = msg["params"]["sessionId"]
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"sessionId":sid}}}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"acp-ses-1","update":{{"sessionUpdate":"agent_thought_chunk","content":{{"type":"text","text":"thinking..."}}}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"acp-ses-1","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"hello acp"}}}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"stopReason":"end_turn"}}}}), flush=True)
"#,
            log = log_path.display().to_string()
        );
        std::fs::write(&fake_bin, script).unwrap();
        std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let (handle, _) = {
            let mut attempt = 0;
            loop {
                match AgentHandle::spawn(
                    BackendKind::Agy,
                    Some(&fake_bin),
                    &dir,
                    None,
                    Some("gemini-4-neon"),
                    Some("high"),
                    AgentMode::Plan,
                    PermissionPolicy::FullAuto,
                    "s1".into(),
                    tx.clone(),
                    &[],
                )
                .await
                {
                    Ok(res) => break res,
                    Err(e) if attempt < 10 && format!("{e:#}").contains("Text file busy") => {
                        attempt += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    }
                    Err(e) => panic!("Failed to spawn fake ACP server: {e:#}"),
                }
            }
        };

        handle.prompt("hello").await.unwrap();

        let mut saw_commands = Vec::new();
        let mut saw_text = String::new();
        let mut saw_end = false;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && !saw_end {
            if let Ok(Some((_, ev))) =
                tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await
            {
                match ev {
                    RpcEvent::Commands(cmds) => {
                        saw_commands = cmds.into_iter().map(|c| c.name).collect();
                    }
                    RpcEvent::TextDelta(t) => saw_text.push_str(&t),
                    RpcEvent::AgentEnd => saw_end = true,
                    _ => {}
                }
            }
        }
        assert_eq!(saw_commands, vec!["goal", "compact"]);
        assert_eq!(saw_text, "hello acp");
        assert!(saw_end);

        // Verify cancel is sent as JSON-RPC notification (no "id")
        handle.abort().await.unwrap();
        let cancel_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while tokio::time::Instant::now() < cancel_deadline {
            if std::fs::read_to_string(&log_path)
                .map(|s| {
                    s.contains("\"session/cancel\"")
                        && s.contains("\"method\":\"session/set_model\"")
                        && s.contains("\"configId\":\"mode\"")
                        && s.contains("\"configId\":\"thought_level\"")
                })
                .unwrap_or(false)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        handle.shutdown().await;

        let logged = std::fs::read_to_string(&log_path).unwrap();
        assert!(logged.contains("\"method\":\"session/set_model\""));
        assert!(logged.contains("\"configId\":\"mode\""));
        assert!(logged.contains("\"configId\":\"thought_level\""));
        let cancel_line = logged
            .lines()
            .find(|l| l.contains("\"session/cancel\""))
            .expect("session/cancel sent");
        let cancel_val: Value = serde_json::from_str(cancel_line).unwrap();
        assert!(
            cancel_val.get("id").is_none(),
            "session/cancel must be a JSON-RPC notification without id"
        );
        assert!(
            !logged.contains("\"id\":9999"),
            "must not hardcode JSON-RPC id 9999"
        );

        // Verify session/load is sent when resuming a saved ACP session
        let (tx2, mut rx2) = mpsc::unbounded_channel();
        let (handle2, _) = {
            let mut attempt = 0;
            loop {
                match AgentHandle::spawn(
                    BackendKind::OpenCode,
                    Some(&fake_bin),
                    &dir,
                    Some("existing-oc-sid"),
                    None,
                    None,
                    AgentMode::Agent,
                    PermissionPolicy::FullAuto,
                    "s2".into(),
                    tx2.clone(),
                    &[],
                )
                .await
                {
                    Ok(res) => break res,
                    Err(e) if attempt < 10 && format!("{e:#}").contains("Text file busy") => {
                        attempt += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    }
                    Err(e) => panic!("Failed to spawn fake ACP server for resume: {e:#}"),
                }
            }
        };
        let mut resumed_sid = None;
        let deadline2 = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline2 {
            if let Ok(Some((_, RpcEvent::BackendSessionId(sid)))) =
                tokio::time::timeout(std::time::Duration::from_millis(50), rx2.recv()).await
            {
                resumed_sid = Some(sid);
            }
            if resumed_sid.is_some()
                && std::fs::read_to_string(&log_path)
                    .map(|s| s.contains("\"value\":\"build\""))
                    .unwrap_or(false)
            {
                break;
            }
        }
        handle2.shutdown().await;
        assert_eq!(resumed_sid.as_deref(), Some("existing-oc-sid"));
        let logged2 = std::fs::read_to_string(&log_path).unwrap();
        assert!(logged2.contains("\"method\":\"session/load\""));
        assert!(logged2.contains("\"value\":\"build\""));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stream_cli_replay_dedups_session_id_and_handles_dash_prompt() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "agent-tui-stream-replay-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let fake_bin = dir.join("fake-cursor");
        let script = r#"#!/usr/bin/env python3
import sys, json
assert "--" in sys.argv, f"missing -- in {sys.argv}"
assert "--trust" in sys.argv, f"missing --trust in {sys.argv}"
prompt = sys.argv[sys.argv.index("--") + 1]
for i in range(4):
    print(json.dumps({"type":"text","session_id":"cur-123","text":f"chunk{i} "}), flush=True)
print(json.dumps({"type":"tool_call","subtype":"started","call_id":"tc1","tool_call":{"shellToolCall":{"args":{"command":"ls"}}}}), flush=True)
print(json.dumps({"type":"tool_call","subtype":"completed","call_id":"tc1","tool_call":{"shellToolCall":{"result":{"stdout":"ok"}}}}), flush=True)
print(json.dumps({"type":"text","session_id":"cur-123","text":prompt}), flush=True)
"#;
        std::fs::write(&fake_bin, script).unwrap();
        std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let (handle, _) = AgentHandle::spawn(
            BackendKind::Cursor,
            Some(&fake_bin),
            &dir,
            None,
            None,
            None,
            AgentMode::Agent,
            PermissionPolicy::FullAuto,
            "s1".into(),
            tx,
            &[],
        )
        .await
        .unwrap();

        {
            let mut attempt = 0;
            loop {
                match handle.prompt("- fix bullet list prompt").await {
                    Ok(()) => break,
                    Err(e) if attempt < 10 && format!("{e:#}").contains("Text file busy") => {
                        attempt += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    }
                    Err(e) => panic!("Failed to run fake cursor prompt: {e:#}"),
                }
            }
        }

        let mut sid_events = 0usize;
        let mut saw_tool_start = false;
        let mut saw_tool_end = false;
        let mut text = String::new();
        let mut ended = false;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && !ended {
            if let Ok(Some((_, ev))) =
                tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await
            {
                match ev {
                    RpcEvent::BackendSessionId(_) => sid_events += 1,
                    RpcEvent::TextDelta(t) => text.push_str(&t),
                    RpcEvent::ToolStart { tool_name, .. } if tool_name == "shell" => {
                        saw_tool_start = true
                    }
                    RpcEvent::ToolEnd { tool_name, .. } if tool_name == "shell" => {
                        saw_tool_end = true
                    }
                    RpcEvent::AgentEnd => ended = true,
                    _ => {}
                }
            }
        }
        assert_eq!(sid_events, 1, "BackendSessionId must be deduplicated");
        assert!(saw_tool_start && saw_tool_end);
        assert!(text.contains("- fix bullet list prompt"));
        assert!(ended);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn catalog_remaps_retired_models_and_strips_double_ihub_prefix() {
        let json = r#"{
          "default_model": "qwen4-35b-a3b",
          "models": {
            "qwen4-35b-a3b": { "pi": ["off", "low", "high", "xhigh"], "opencode": ["default", "low", "high"] },
            "ihub/north-mini-code-1.0": { "agy": [] }
          },
          "retired": {
            "sg/qwen3.8-27b": "qwen4-35b-a3b",
            "old/alias": "sg/qwen3.8-27b",
            "cycle-a": "cycle-b",
            "cycle-b": "cycle-a"
          }
        }"#;
        let data = parse_catalog_data(json).expect("valid catalog json");
        assert_eq!(data.default_model, Some("qwen4-35b-a3b"));
        assert_eq!(
            resolve_retired_in(&data.retired, "sg/qwen3.8-27b").as_deref(),
            Some("qwen4-35b-a3b")
        );
        assert_eq!(
            resolve_retired_in(&data.retired, "ihub/sg/qwen3.8-27b").as_deref(),
            Some("qwen4-35b-a3b")
        );
        assert_eq!(
            resolve_retired_in(&data.retired, "old/alias").as_deref(),
            Some("qwen4-35b-a3b")
        );
        assert_eq!(resolve_retired_in(&data.retired, "qwen4-35b-a3b"), None);
        // Loop guard terminates cleanly
        let _ = resolve_retired_in(&data.retired, "cycle-a");

        // Double `ihub/` prefix from OpenCode resolves to catalog entries
        assert_eq!(
            lookup_thinking_levels(
                &data.models,
                BackendKind::OpenCode,
                "ihub/ihub/qwen4-35b-a3b"
            ),
            Some(&["default", "low", "high"][..])
        );
        assert_eq!(
            lookup_thinking_levels(
                &data.models,
                BackendKind::Agy,
                "ihub/ihub/north-mini-code-1.0"
            ),
            Some(&[][..])
        );
        assert!(!BackendKind::OpenCode.capabilities().supports_steer);
    }

    #[test]
    fn catalog_file_candidates_supports_file_and_dir_paths() {
        assert!(catalog_file_candidates("   ").is_empty());
        assert_eq!(
            catalog_file_candidates("/tmp/custom-models.json"),
            vec![PathBuf::from("/tmp/custom-models.json")]
        );
        assert_eq!(
            catalog_file_candidates("/tmp/models-dir"),
            vec![
                PathBuf::from("/tmp/models-dir/rendered/agent-tui-thinking.json"),
                PathBuf::from("/tmp/models-dir/agent-tui-thinking.json"),
            ]
        );
    }

    #[test]
    fn acp_parses_opencode_raw_input_output_and_call_id() {
        let upd = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "tool_call",
                    "id": "call_99",
                    "title": "bash",
                    "status": "completed",
                    "rawInput": {
                        "input": { "command": "pwd" },
                        "status": "completed",
                        "output": "/tmp/demo\n"
                    }
                }
            }
        });
        let evs = parse_acp_message(&upd);
        assert_eq!(evs.len(), 2);
        assert!(matches!(
            &evs[0],
            RpcEvent::ToolStart { tool_call_id, tool_name, .. }
            if tool_call_id == "call_99" && tool_name == "bash"
        ));
        assert!(matches!(
            &evs[1],
            RpcEvent::ToolEnd { tool_call_id, output, is_error, .. }
            if tool_call_id == "call_99" && output == "/tmp/demo\n" && !is_error
        ));
    }

    #[tokio::test]
    async fn acp_session_load_without_result_sid_unblocks_and_shutdown_suppresses_exit() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "agent-tui-acp-load-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let fake_acp = dir.join("fake-acp-load");
        let script = r#"#!/usr/bin/env python3
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    m = req.get("method")
    rid = req.get("id")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":True}}}), flush=True)
    elif m == "session/load":
        # Replay historical update BEFORE responding to session/load
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"stale replay"}}}}), flush=True)
        # Omit sessionId from session/load result (valid per ACP spec)
        print(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"configOptions":[]}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"fresh reply"}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"stopReason":"end_turn"}}), flush=True)
"#;
        std::fs::write(&fake_acp, script).unwrap();
        std::fs::set_permissions(&fake_acp, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let (handle, _) = {
            let mut attempt = 0;
            loop {
                match AgentHandle::spawn(
                    BackendKind::OpenCode,
                    Some(&fake_acp),
                    &dir,
                    Some("existing-sid-42"),
                    None,
                    None,
                    AgentMode::Agent,
                    PermissionPolicy::FullAuto,
                    "s1".into(),
                    tx.clone(),
                    &[],
                )
                .await
                {
                    Ok(res) => break res,
                    Err(e) if attempt < 10 && format!("{e:#}").contains("Text file busy") => {
                        attempt += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    }
                    Err(e) => panic!("Failed to spawn fake ACP: {e:#}"),
                }
            }
        };

        // Wait briefly for session/load to complete, then prompt (must not hang 10s!)
        let mut saw_sid = false;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && !saw_sid {
            if let Ok(Some((_, RpcEvent::BackendSessionId(sid)))) =
                tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await
            {
                assert_eq!(sid, "existing-sid-42");
                saw_sid = true;
            }
        }
        assert!(
            saw_sid,
            "session/load without result.sessionId must resolve session"
        );

        handle.prompt("hi").await.unwrap();
        let mut text = String::new();
        let mut ended = false;
        let deadline2 = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline2 && !ended {
            if let Ok(Some((_, ev))) =
                tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await
            {
                match ev {
                    RpcEvent::TextDelta(t) => text.push_str(&t),
                    RpcEvent::AgentEnd => ended = true,
                    _ => {}
                }
            }
        }
        assert!(ended);
        assert!(
            !text.contains("stale replay"),
            "history replay during session/load must be suppressed"
        );
        assert!(text.contains("fresh reply"));

        // Intentional shutdown must NOT emit ProcessExited
        handle.shutdown().await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        while let Ok((_, ev)) = rx.try_recv() {
            assert!(
                !matches!(ev, RpcEvent::ProcessExited(_)),
                "intentional shutdown must not emit ProcessExited"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opencode_qwen4_preserves_xhigh_effort() {
        assert_eq!(
            opencode_model_with_effort("ihub/qwen4-35b-a3b", Some("xhigh")),
            "ihub/qwen4-35b-a3b#xhigh"
        );
        assert_eq!(
            opencode_model_with_effort("ihub/qwen4-35b-a3b", Some("high")),
            "ihub/qwen4-35b-a3b#high"
        );
        assert_eq!(
            opencode_model_with_effort("ihub/qwen4-35b-a3b", Some("default")),
            "ihub/qwen4-35b-a3b"
        );
        assert!(
            BackendKind::OpenCode
                .thinking_levels_for("ihub/qwen4-35b-a3b")
                .contains(&"xhigh")
        );
    }
}
