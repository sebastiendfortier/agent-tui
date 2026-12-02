use crate::backend::BackendKind;
use crate::pi::sessions::truncate_chars;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

/// Serializable chat item for unified multi-backend session persistence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SavedChatItem {
    User {
        text: String,
    },
    Assistant {
        #[serde(default)]
        thinking: String,
        #[serde(default)]
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        #[serde(default)]
        args: Value,
        #[serde(default)]
        output: String,
        #[serde(default)]
        is_error: bool,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    System {
        text: String,
        #[serde(default)]
        is_error: bool,
    },
}

/// Unified persisted session stored in `~/.config/agent-tui/sessions/<id>.json`.
/// Works identically across all 6 backends (`pi`, `agy`, `opencode`, `cursor`, `claude`, `codex`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedSession {
    pub id: String,
    pub backend: BackendKind,
    pub cwd: PathBuf,
    pub worktree_path: Option<PathBuf>,
    pub branch: Option<String>,
    pub model_id: Option<String>,
    pub title: String,
    /// Native CLI session/thread ID for seamless `--resume` / `--session` / `exec resume`.
    pub backend_session_id: Option<String>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub archived: bool,
    pub items: Vec<SavedChatItem>,
}

impl Default for SavedSession {
    fn default() -> Self {
        Self {
            id: String::new(),
            backend: BackendKind::Pi,
            cwd: PathBuf::new(),
            worktree_path: None,
            branch: None,
            model_id: None,
            title: String::new(),
            backend_session_id: None,
            updated_at: Utc::now(),
            archived: false,
            items: Vec::new(),
        }
    }
}

/// Default directory for unified `agent-tui` sessions: `~/.config/agent-tui/sessions`.
/// Honors `AGENT_TUI_SESSION_DIR` if set (useful for HPC custom paths & hermetic tests).
pub fn unified_sessions_dir() -> PathBuf {
    #[cfg(test)]
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static THREAD_SEQ: AtomicU64 = AtomicU64::new(0);
        thread_local! {
            static TEST_SESSIONS_DIR: PathBuf = {
                let seq = THREAD_SEQ.fetch_add(1, Ordering::Relaxed);
                std::env::temp_dir().join(format!(
                    "agent-tui-test-sessions-{}-{seq}",
                    std::process::id()
                ))
            };
        }
        TEST_SESSIONS_DIR.with(|p| p.clone())
    }
    #[cfg(not(test))]
    {
        if let Ok(dir) = std::env::var("AGENT_TUI_SESSION_DIR") {
            if !dir.trim().is_empty() {
                return crate::external::expand_tilde(&dir);
            }
        }
        dirs::config_dir()
            .unwrap_or_else(|| {
                dirs::home_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join(".config")
            })
            .join("agent-tui")
            .join("sessions")
    }
}

/// Sanitize a session ID into a safe single-segment filename stem.
pub fn safe_session_filename(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for ch in id.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "session".to_string()
    } else {
        out
    }
}

/// Derive a clean human-readable title from the first user prompt (or fallback to backend badge).
pub fn derive_session_title(items: &[SavedChatItem], backend: BackendKind) -> String {
    items
        .iter()
        .find_map(|it| match it {
            SavedChatItem::User { text } => {
                let first = text.lines().find(|l| !l.trim().is_empty())?.trim();
                if first.is_empty() {
                    None
                } else {
                    Some(truncate_chars(first, 48))
                }
            }
            _ => None,
        })
        .unwrap_or_else(|| format!("Session ({})", backend.badge()))
}

fn write_session_atomic(final_path: &Path, session: &SavedSession) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let parent = final_path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("Failed to create sessions dir {}", parent.display()))?;
    let stem = final_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("session");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{stem}.tmp.{}.{seq}", std::process::id()));

    let json = serde_json::to_string_pretty(session).context("Serialize unified session")?;
    if let Err(e) = fs::write(&tmp_path, json) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e).with_context(|| format!("Write temp session file {}", tmp_path.display()));
    }
    if let Err(e) = fs::rename(&tmp_path, final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e).with_context(|| {
            format!(
                "Rename temp session {} -> {}",
                tmp_path.display(),
                final_path.display()
            )
        });
    }
    Ok(())
}

/// Atomically persist a unified session to `<root>/<id>.json`.
pub fn save_session_to(root: &Path, session: &SavedSession) -> Result<PathBuf> {
    if session.id.trim().is_empty() {
        anyhow::bail!("Session id cannot be empty");
    }
    let stem = safe_session_filename(&session.id);
    let final_path = root.join(format!("{stem}.json"));
    write_session_atomic(&final_path, session)?;
    Ok(final_path)
}

pub fn save_session(session: &SavedSession) -> Result<PathBuf> {
    save_session_to(&unified_sessions_dir(), session)
}

/// Load a unified session file from disk.
pub fn load_session_file(path: &Path) -> Result<SavedSession> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("Failed to read session file {}", path.display()))?;
    let sess: SavedSession = serde_json::from_str(&raw)
        .with_context(|| format!("Failed to parse session file {}", path.display()))?;
    Ok(sess)
}

/// Scan all unified `.json` session files in `root`, sorted newest first.
pub fn scan_unified_sessions_in(root: &Path) -> Vec<(PathBuf, SavedSession)> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            if name.starts_with('.') {
                continue;
            }
        }
        if let Ok(sess) = load_session_file(&p) {
            if !sess.cwd.as_os_str().is_empty() {
                out.push((p, sess));
            }
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.1.updated_at));
    out
}

pub fn scan_unified_sessions() -> Vec<(PathBuf, SavedSession)> {
    scan_unified_sessions_in(&unified_sessions_dir())
}

/// Mark a unified session file on disk as archived so it disappears from the sidebar.
pub fn archive_session_file(path: &Path) -> Result<()> {
    let mut sess = load_session_file(path)?;
    sess.archived = true;
    write_session_atomic(path, &sess)?;
    Ok(())
}

/// Update the saved title of a unified session file on disk.
pub fn rename_session_file(path: &Path, new_title: &str) -> Result<()> {
    let mut sess = load_session_file(path)?;
    sess.title = new_title.trim().to_string();
    write_session_atomic(path, &sess)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_store_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-tui-store-test-{}-{}-{}",
            std::process::id(),
            tag,
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn saves_loads_and_scans_all_six_backends() {
        let root = temp_store_dir("all-backends");
        for (i, backend) in BackendKind::ALL.iter().enumerate() {
            let sess = SavedSession {
                id: format!("ut-{i}-{}", backend.badge()),
                backend: *backend,
                cwd: PathBuf::from("/tmp/project-alpha"),
                worktree_path: if i % 2 == 0 {
                    Some(PathBuf::from(format!("/tmp/.agent-worktrees/wt-{i}")))
                } else {
                    None
                },
                branch: Some(format!("agent/test-{i}")),
                model_id: Some("test-model".to_string()),
                title: format!("Task for {}", backend.badge()),
                backend_session_id: Some(format!("native-sid-{i}")),
                updated_at: Utc::now() + chrono::Duration::seconds(i as i64),
                archived: false,
                items: vec![
                    SavedChatItem::User {
                        text: format!("Hello {}", backend.badge()),
                    },
                    SavedChatItem::Assistant {
                        thinking: "checking".into(),
                        text: "Done!".into(),
                    },
                    SavedChatItem::ToolCall {
                        id: "tc1".into(),
                        name: "bash".into(),
                        args: json!({"command": "ls"}),
                        output: "ok".into(),
                        is_error: false,
                        duration_ms: Some(42),
                    },
                ],
            };
            let saved_path = save_session_to(&root, &sess).expect("save session");
            assert!(saved_path.is_file());

            let loaded = load_session_file(&saved_path).expect("load session");
            assert_eq!(loaded.id, sess.id);
            assert_eq!(loaded.backend, *backend);
            assert_eq!(loaded.backend_session_id, sess.backend_session_id);
            assert_eq!(loaded.worktree_path, sess.worktree_path);
            assert_eq!(loaded.items, sess.items);
        }

        let scanned = scan_unified_sessions_in(&root);
        assert_eq!(scanned.len(), BackendKind::ALL.len());
        // Sorted newest-first -> Codex (last in ALL) should be first
        assert_eq!(scanned[0].1.backend, BackendKind::Codex);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ignores_corrupt_and_hidden_temp_files_and_sanitizes_ids() {
        let root = temp_store_dir("corrupt");
        fs::write(root.join("broken.json"), "{not valid json").unwrap();
        fs::write(root.join(".hidden.json"), r#"{"id":"x","cwd":"/tmp"}"#).unwrap();
        fs::write(root.join("notes.txt"), "ignored").unwrap();

        let sess = SavedSession {
            id: "../weird/id:1".into(),
            backend: BackendKind::Claude,
            cwd: PathBuf::from("/tmp/demo"),
            title: "Safe".into(),
            items: vec![SavedChatItem::User { text: "hi".into() }],
            ..Default::default()
        };
        let path = save_session_to(&root, &sess).unwrap();
        assert!(path.starts_with(&root));
        assert!(!path.file_name().unwrap().to_string_lossy().contains(".."));

        let scanned = scan_unified_sessions_in(&root);
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].1.backend, BackendKind::Claude);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn derives_title_from_first_non_empty_user_line() {
        let items = vec![
            SavedChatItem::System {
                text: "sys".into(),
                is_error: false,
            },
            SavedChatItem::User {
                text: "\n  Fix memory leak in parser  \nsecond line".into(),
            },
        ];
        assert_eq!(
            derive_session_title(&items, BackendKind::Codex),
            "Fix memory leak in parser"
        );
        assert_eq!(
            derive_session_title(&[], BackendKind::Cursor),
            "Session (cur)"
        );
    }
}
