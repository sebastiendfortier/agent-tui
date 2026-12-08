use crate::backend::BackendKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemePreset {
    #[default]
    CursorDark,
    AntigravityMidnight,
    TokyoNight,
    GruvboxDark,
}

impl ThemePreset {
    pub fn next(self) -> Self {
        match self {
            Self::CursorDark => Self::AntigravityMidnight,
            Self::AntigravityMidnight => Self::TokyoNight,
            Self::TokyoNight => Self::GruvboxDark,
            Self::GruvboxDark => Self::CursorDark,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CursorDark => "Cursor Dark",
            Self::AntigravityMidnight => "Antigravity Midnight",
            Self::TokyoNight => "Tokyo Night",
            Self::GruvboxDark => "Gruvbox Dark",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PermissionPolicy {
    /// Turbo / Full Auto: approve all tool calls & commands automatically (default).
    #[default]
    FullAuto,
    /// Interactive confirmation before executing tool calls where supported.
    Ask,
    /// Read-only / inspect-only safety mode.
    ReadOnly,
}

impl PermissionPolicy {
    pub fn next(self) -> Self {
        match self {
            Self::FullAuto => Self::Ask,
            Self::Ask => Self::ReadOnly,
            Self::ReadOnly => Self::FullAuto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::FullAuto => "Turbo (Full Auto)",
            Self::Ask => "Ask (Confirm)",
            Self::ReadOnly => "Read-Only (Safe)",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::FullAuto => "⚡Turbo",
            Self::Ask => "🛡Ask",
            Self::ReadOnly => "🔒RO",
        }
    }

    #[allow(dead_code)]
    pub fn parse_name(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "turbo" | "full" | "auto" | "full_auto" | "full-auto" | "yolo" => Some(Self::FullAuto),
            "ask" | "confirm" | "prompt" | "safe" => Some(Self::Ask),
            "ro" | "readonly" | "read_only" | "read-only" | "plan" => Some(Self::ReadOnly),
            _ => None,
        }
    }
}

pub fn default_model_from_env() -> String {
    std::env::var("AGENT_TUI_DEFAULT_MODEL")
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub fn default_pi_extra_args_from_env() -> String {
    std::env::var("AGENT_TUI_PI_EXTRA_ARGS")
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Split a whitespace-separated pi extra-args string into CLI tokens,
/// expanding a leading `~` / `~/` per token to the home dir.
pub fn parse_pi_extra_args(raw: &str) -> Vec<String> {
    raw.split_whitespace()
        .map(|token| {
            if token == "~" {
                dirs::home_dir()
                    .unwrap_or_else(|| std::path::PathBuf::from("~"))
                    .to_string_lossy()
                    .to_string()
            } else if let Some(rest) = token.strip_prefix("~/") {
                let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("~"));
                home.join(rest).to_string_lossy().to_string()
            } else {
                token.to_string()
            }
        })
        .collect()
}

/// Resolve the pi extra args to spawn with: config value when non-empty,
/// else the `AGENT_TUI_PI_EXTRA_ARGS` env fallback; parsed and tilde-expanded.
pub fn resolve_pi_extra_args(config_value: &str) -> Vec<String> {
    let raw = if config_value.trim().is_empty() {
        default_pi_extra_args_from_env()
    } else {
        config_value.to_string()
    };
    parse_pi_extra_args(&raw)
}

pub fn default_backend_from_env() -> Option<BackendKind> {
    std::env::var("AGENT_TUI_DEFAULT_BACKEND")
        .ok()
        .and_then(|s| BackendKind::parse_name(&s))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub default_backend: BackendKind,
    pub default_model: String,
    pub theme: ThemePreset,
    pub show_sidebar: bool,
    pub show_inspector: bool,
    pub auto_expand_thinking: bool,
    pub auto_expand_tools: bool,
    /// Default to creating an isolated Git worktree for new parallel agents.
    pub auto_worktree: bool,
    /// Default execution permission policy for new sessions (defaults to Turbo / FullAuto).
    pub permission_policy: PermissionPolicy,
    /// Send desktop notification via OSC 9 when an agent finishes a turn.
    pub notify_on_complete: bool,
    /// Extra CLI args appended when spawning the pi backend (whitespace-separated, `~` expanded).
    pub pi_extra_args: String,
    /// Explicitly added workspaces shown in the left sidebar (Antigravity-style clean list).
    pub pinned_workspaces: Vec<PathBuf>,
    /// Archived conversation keys (session IDs or file paths) hidden from the sidebar.
    pub archived_sessions: Vec<String>,
    /// Custom user-assigned conversation titles keyed by session ID or file path.
    pub custom_titles: BTreeMap<String, String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            default_backend: default_backend_from_env().unwrap_or(BackendKind::Pi),
            default_model: default_model_from_env(),
            theme: ThemePreset::CursorDark,
            show_sidebar: true,
            show_inspector: true,
            auto_expand_thinking: false,
            auto_expand_tools: false,
            auto_worktree: false,
            permission_policy: PermissionPolicy::FullAuto,
            notify_on_complete: true,
            pi_extra_args: default_pi_extra_args_from_env(),
            pinned_workspaces: Vec::new(),
            archived_sessions: Vec::new(),
            custom_titles: BTreeMap::new(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        #[cfg(test)]
        {
            use std::sync::atomic::{AtomicU64, Ordering};
            static THREAD_SEQ: AtomicU64 = AtomicU64::new(0);
            thread_local! {
                static TEST_CFG_PATH: PathBuf = {
                    let seq = THREAD_SEQ.fetch_add(1, Ordering::Relaxed);
                    std::env::temp_dir()
                        .join(format!("agent-tui-test-cfg-{}-{seq}", std::process::id()))
                        .join("config.json")
                };
            }
            TEST_CFG_PATH.with(|p| p.clone())
        }
        #[cfg(not(test))]
        {
            if let Ok(p) = std::env::var("AGENT_TUI_CONFIG_PATH") {
                if !p.trim().is_empty() {
                    return crate::external::expand_tilde(&p);
                }
            }
            dirs::config_dir()
                .unwrap_or_else(|| {
                    dirs::home_dir()
                        .unwrap_or_else(|| PathBuf::from("."))
                        .join(".config")
                })
                .join("agent-tui")
                .join("config.json")
        }
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&raw) {
            Ok(mut cfg) => {
                if cfg.default_model.trim().is_empty() {
                    cfg.default_model = default_model_from_env();
                }
                if !cfg.default_model.trim().is_empty() {
                    if let Some(replacement) =
                        crate::backend::resolve_retired_model(&cfg.default_model)
                    {
                        cfg.default_model = replacement;
                        cfg.save();
                    }
                }
                cfg
            }
            Err(_) => {
                // Preserve corrupt config so subsequent saves do not silently destroy it
                let backup =
                    path.with_extension(format!("json.corrupt.{}", chrono::Utc::now().timestamp()));
                let _ = fs::copy(&path, &backup);
                Self::default()
            }
        }
    }

    pub fn save(&self) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);

        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let Ok(json) = serde_json::to_string_pretty(self) else {
            return;
        };
        let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
        if fs::write(&tmp, &json).is_ok() {
            if fs::rename(&tmp, &path).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        } else {
            let _ = fs::remove_file(&tmp);
        }
    }
}

#[derive(Debug, Clone)]
pub struct CustomizationItem {
    pub title: String,
    pub subtitle: String,
    pub path: Option<PathBuf>,
    pub badge: String,
}

#[derive(Debug, Clone, Default)]
pub struct CustomizationsSnapshot {
    pub rules: Vec<CustomizationItem>,
    pub mcp_servers: Vec<CustomizationItem>,
    pub extensions: Vec<CustomizationItem>,
}

pub fn pi_agent_dir() -> PathBuf {
    if let Ok(d) = std::env::var("PI_CODING_AGENT_DIR") {
        let trimmed = d.trim();
        if !trimmed.is_empty() {
            return crate::external::expand_tilde(trimmed);
        }
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".pi/agent")
}

pub fn scan_customizations(cwd: &Path) -> CustomizationsSnapshot {
    let agent_dir = pi_agent_dir();
    let mut snap = CustomizationsSnapshot::default();

    // 1. Rules: workspace AGENTS.md / CLAUDE.md + global ~/.pi/agent/AGENTS.md
    let rule_candidates = [
        ("Workspace AGENTS.md", cwd.join("AGENTS.md"), "workspace"),
        ("Workspace CLAUDE.md", cwd.join("CLAUDE.md"), "workspace"),
        (
            "Global AGENTS.md",
            agent_dir.join("AGENTS.md"),
            "global (~/.pi/agent)",
        ),
    ];
    for (label, path, scope) in rule_candidates {
        let exists = path.is_file();
        let size = fs::metadata(&path)
            .map(|m| format!("{} B", m.len()))
            .unwrap_or_else(|_| "create on edit".to_string());
        snap.rules.push(CustomizationItem {
            title: label.to_string(),
            subtitle: format!("{scope} • {size}"),
            path: Some(path),
            badge: if exists {
                "active".to_string()
            } else {
                "missing".to_string()
            },
        });
    }

    // 2. MCP Servers from ~/.pi/agent/mcp.json
    let mcp_path = agent_dir.join("mcp.json");
    if let Ok(raw) = fs::read_to_string(&mcp_path) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if let Some(servers) = val.get("mcpServers").and_then(|v| v.as_object()) {
                for (name, cfg) in servers {
                    let target = cfg
                        .get("url")
                        .or_else(|| cfg.get("command"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("configured");
                    let disabled = cfg
                        .get("disabled")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    snap.mcp_servers.push(CustomizationItem {
                        title: name.clone(),
                        subtitle: target.to_string(),
                        path: Some(mcp_path.clone()),
                        badge: if disabled {
                            "disabled".to_string()
                        } else {
                            "enabled".to_string()
                        },
                    });
                }
            }
        }
    }
    if snap.mcp_servers.is_empty() {
        snap.mcp_servers.push(CustomizationItem {
            title: "mcp.json".to_string(),
            subtitle: "No MCP servers found — press e to edit".to_string(),
            path: Some(mcp_path),
            badge: "config".to_string(),
        });
    }

    // 3. Extensions in ~/.pi/agent/extensions/
    let ext_dir = agent_dir.join("extensions");
    if let Ok(entries) = fs::read_dir(&ext_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let name = entry.file_name().to_string_lossy().to_string();
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("file")
                    .to_string();
                snap.extensions.push(CustomizationItem {
                    title: name,
                    subtitle: path.display().to_string(),
                    path: Some(path),
                    badge: ext,
                });
            }
        }
    }
    snap.extensions.sort_by(|a, b| a.title.cmp(&b.title));

    snap
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Removes the named env var on drop so parallel tests don't leak env state.
    struct EnvGuard(&'static str);
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            std::env::remove_var(self.0);
        }
    }
    fn env_guard(name: &'static str) -> EnvGuard {
        EnvGuard(name)
    }

    #[test]
    fn parse_pi_extra_args_splits_and_expands_tilde() {
        assert_eq!(parse_pi_extra_args(""), Vec::<String>::new());
        assert_eq!(parse_pi_extra_args("   "), Vec::<String>::new());
        let home = dirs::home_dir().unwrap();
        assert_eq!(
            parse_pi_extra_args("-e ~/ss/superpowers"),
            vec![
                "-e".to_string(),
                home.join("ss/superpowers").to_string_lossy().to_string()
            ]
        );
        // bare tilde token
        assert_eq!(
            parse_pi_extra_args("~"),
            vec![home.to_string_lossy().to_string()]
        );
        // mid-string ~ untouched; pure whitespace split, no flag inspection
        assert_eq!(
            parse_pi_extra_args("--dir a~b x y"),
            vec![
                "--dir".to_string(),
                "a~b".to_string(),
                "x".to_string(),
                "y".to_string()
            ]
        );
    }

    #[test]
    fn pi_extra_args_env_fallback_and_roundtrip() {
        let _g = env_guard("AGENT_TUI_PI_EXTRA_ARGS");
        std::env::remove_var("AGENT_TUI_PI_EXTRA_ARGS");
        assert_eq!(default_pi_extra_args_from_env(), "");

        // legacy config without the field loads as empty (no env set)
        let legacy: AppConfig = serde_json::from_str(
            r#"{"default_backend":"pi","default_model":"example/qwen-coder"}"#,
        )
        .unwrap();
        assert_eq!(legacy.pi_extra_args, "");

        std::env::set_var("AGENT_TUI_PI_EXTRA_ARGS", "-e ~/x");
        assert_eq!(default_pi_extra_args_from_env(), "-e ~/x");

        // resolve: empty config falls back to env; non-empty config wins over env
        let home = dirs::home_dir().unwrap();
        assert_eq!(
            resolve_pi_extra_args(""),
            vec![
                "-e".to_string(),
                home.join("x").to_string_lossy().to_string()
            ]
        );
        assert_eq!(
            resolve_pi_extra_args("--flag a"),
            vec!["--flag".to_string(), "a".to_string()]
        );

        let cfg = AppConfig {
            pi_extra_args: "-e ~/ss/superpowers".into(),
            ..AppConfig::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.pi_extra_args, cfg.pi_extra_args);
    }

    #[test]
    fn default_config_is_portable_and_roundtrips() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.theme, ThemePreset::CursorDark);
        assert_eq!(cfg.theme.next(), ThemePreset::AntigravityMidnight);
        assert_eq!(ThemePreset::GruvboxDark.next(), ThemePreset::CursorDark);

        let json = serde_json::to_string(&cfg).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.default_model, cfg.default_model);
        assert_eq!(parsed.theme, ThemePreset::CursorDark);
        assert!(!parsed.auto_worktree);

        // Backwards compatibility: legacy config JSON without new fields loads cleanly
        let legacy = r#"{"default_backend":"pi","default_model":"example/qwen-coder"}"#;
        let legacy_parsed: AppConfig = serde_json::from_str(legacy).unwrap();
        assert!(!legacy_parsed.auto_worktree);
        assert_eq!(legacy_parsed.permission_policy, PermissionPolicy::FullAuto);
        assert!(legacy_parsed.notify_on_complete);
        assert!(legacy_parsed.show_sidebar);

        // PermissionPolicy cycle & alias parsing
        assert_eq!(PermissionPolicy::FullAuto.next(), PermissionPolicy::Ask);
        assert_eq!(PermissionPolicy::Ask.next(), PermissionPolicy::ReadOnly);
        assert_eq!(
            PermissionPolicy::ReadOnly.next(),
            PermissionPolicy::FullAuto
        );
        assert_eq!(
            PermissionPolicy::parse_name("turbo"),
            Some(PermissionPolicy::FullAuto)
        );
        assert_eq!(
            PermissionPolicy::parse_name("ask"),
            Some(PermissionPolicy::Ask)
        );
        assert_eq!(
            PermissionPolicy::parse_name("ro"),
            Some(PermissionPolicy::ReadOnly)
        );
        assert_eq!(PermissionPolicy::parse_name("unknown"), None);
    }

    #[test]
    fn scans_workspace_rules() {
        let dir = std::env::temp_dir().join(format!("agent-tui-cust-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        fs::write(dir.join("AGENTS.md"), "# Rules").unwrap();
        let snap = scan_customizations(&dir);
        assert!(snap
            .rules
            .iter()
            .any(|r| r.title == "Workspace AGENTS.md" && r.badge == "active"));
        assert!(snap
            .rules
            .iter()
            .any(|r| r.title == "Workspace CLAUDE.md" && r.badge == "missing"));
        let _ = fs::remove_dir_all(&dir);
    }
}
