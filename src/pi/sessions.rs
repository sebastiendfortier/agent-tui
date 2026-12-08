use crate::backend::BackendKind;
use crate::session_store;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub id: String,
    pub path: PathBuf,
    pub cwd: PathBuf,
    pub title: String,
    pub modified: DateTime<Utc>,
    pub message_count: usize,
    pub backend: BackendKind,
    pub is_unified: bool,
    pub backend_session_id: Option<String>,
    pub worktree_path: Option<PathBuf>,
    pub model_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkspaceGroup {
    pub cwd: PathBuf,
    pub label: String,
    pub sessions: Vec<SessionSummary>,
    pub collapsed: bool,
}

#[derive(Debug, Clone)]
pub enum LoadedItem {
    User {
        text: String,
    },
    Assistant {
        thinking: String,
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        args: Value,
        output: String,
        is_error: bool,
    },
}

pub fn sessions_root_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("PI_CODING_AGENT_SESSION_DIR") {
        return PathBuf::from(dir);
    }
    if let Ok(agent_dir) = std::env::var("PI_CODING_AGENT_DIR") {
        return PathBuf::from(agent_dir).join("sessions");
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".pi/agent/sessions")
}

pub fn shorten_path(path: &Path) -> String {
    if let Some(home) = dirs::home_dir() {
        if let Ok(stripped) = path.strip_prefix(&home) {
            return format!("~/{}", stripped.display());
        }
    }
    path.display().to_string()
}

/// Scan sessions ONLY for explicitly pinned/opened workspaces (Antigravity-style clean sidebar).
/// Starts empty if `pinned` is empty — adding a workspace via `+ New Conversation` adds it here.
/// Non-existent directories are skipped, archived sessions are hidden, and custom titles are applied.
pub fn scan_workspace_groups(
    pinned: &[PathBuf],
    archived: &[String],
    custom_titles: &BTreeMap<String, String>,
) -> Vec<WorkspaceGroup> {
    if pinned.is_empty() {
        return Vec::new();
    }

    let root = sessions_root_dir();
    let mut canonical_pinned: Vec<PathBuf> = Vec::new();
    for p in pinned {
        let canon = fs::canonicalize(p).unwrap_or_else(|_| p.clone());
        if !canon.is_dir() {
            continue;
        }
        if !canonical_pinned.contains(&canon) {
            canonical_pinned.push(canon);
        }
    }
    if canonical_pinned.is_empty() {
        return Vec::new();
    }

    let is_archived = |id: &str, path: &Path| {
        let pstr = path.display().to_string();
        archived.iter().any(|a| a == id || a == &pstr)
    };
    let resolve_title = |id: &str, path: &Path, fallback: String| {
        let pstr = path.display().to_string();
        custom_titles
            .get(id)
            .or_else(|| custom_titles.get(&pstr))
            .cloned()
            .unwrap_or(fallback)
    };

    let mut by_cwd: BTreeMap<PathBuf, Vec<SessionSummary>> = BTreeMap::new();
    for p in &canonical_pinned {
        by_cwd.entry(p.clone()).or_default();
    }

    if let Ok(entries) = fs::read_dir(&root) {
        for dir_entry in entries.flatten() {
            let dir_path = dir_entry.path();
            if !dir_path.is_dir() {
                continue;
            }
            if let Ok(files) = fs::read_dir(&dir_path) {
                for file_entry in files.flatten() {
                    let fpath = file_entry.path();
                    if fpath.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                        continue;
                    }
                    if let Some(mut summary) = parse_session_summary(&fpath) {
                        if is_archived(&summary.id, &summary.path) {
                            continue;
                        }
                        summary.title =
                            resolve_title(&summary.id, &summary.path, summary.title.clone());
                        let canon =
                            fs::canonicalize(&summary.cwd).unwrap_or_else(|_| summary.cwd.clone());
                        if let Some(slot) = by_cwd.get_mut(&canon) {
                            slot.push(summary);
                        } else if let Some(main_root) = crate::git::git_main_repo_root(&canon) {
                            let canon_main = fs::canonicalize(&main_root).unwrap_or(main_root);
                            if let Some(slot) = by_cwd.get_mut(&canon_main) {
                                summary.worktree_path = Some(canon);
                                summary.cwd = canon_main;
                                slot.push(summary);
                            }
                        }
                    }
                }
            }
        }
    }

    // Merge unified multi-backend sessions (claude, codex, cursor, opencode, agy, pi)
    for (fpath, sess) in session_store::scan_unified_sessions() {
        if sess.archived || is_archived(&sess.id, &fpath) {
            continue;
        }
        let has_real_content = sess
            .items
            .iter()
            .any(|it| !matches!(it, session_store::SavedChatItem::System { .. }));
        if !has_real_content {
            continue;
        }
        let canon = fs::canonicalize(&sess.cwd).unwrap_or_else(|_| sess.cwd.clone());
        if let Some(slot) = by_cwd.get_mut(&canon) {
            // Avoid duplicating a Pi session if its native JSONL is already listed
            let dup_pi = sess.backend == BackendKind::Pi
                && sess.backend_session_id.as_ref().is_some_and(|bsid| {
                    slot.iter().any(|existing| {
                        existing.path.display().to_string() == *bsid || existing.id == *bsid
                    })
                });
            if dup_pi {
                continue;
            }
            let derived = if sess.title.trim().is_empty() {
                session_store::derive_session_title(&sess.items, sess.backend)
            } else {
                sess.title
            };
            let title = resolve_title(&sess.id, &fpath, derived);
            slot.push(SessionSummary {
                id: sess.id,
                path: fpath,
                cwd: sess.cwd,
                title,
                modified: sess.updated_at,
                message_count: sess.items.len(),
                backend: sess.backend,
                is_unified: true,
                backend_session_id: sess.backend_session_id,
                worktree_path: sess.worktree_path,
                model_id: sess.model_id,
            });
        }
    }

    // Preserve pinned order (newest added first), expanded by default so conversations show under each folder!
    let mut groups = Vec::with_capacity(canonical_pinned.len());
    for p in canonical_pinned {
        let mut sessions = by_cwd.remove(&p).unwrap_or_default();
        sessions.sort_by_key(|a| std::cmp::Reverse(a.modified));
        let label = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| shorten_path(&p));
        groups.push(WorkspaceGroup {
            cwd: p,
            label,
            sessions,
            collapsed: false,
        });
    }
    groups
}

fn parse_session_summary(path: &Path) -> Option<SessionSummary> {
    let meta = fs::metadata(path).ok()?;
    let modified: DateTime<Utc> = meta
        .modified()
        .ok()
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(Utc::now);

    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);

    let mut id = String::new();
    let mut cwd = PathBuf::new();
    let mut custom_name: Option<String> = None;
    let mut first_user_text: Option<String> = None;
    let mut message_count = 0usize;

    for (idx, line) in reader.lines().enumerate() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let t = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match t {
            "session" => {
                id = val
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if let Some(c) = val.get("cwd").and_then(|v| v.as_str()) {
                    cwd = PathBuf::from(c);
                }
            }
            "session_info" => {
                if let Some(name) = val.get("name").and_then(|v| v.as_str()) {
                    if !name.trim().is_empty() {
                        custom_name = Some(name.trim().to_string());
                    }
                }
            }
            "message" => {
                message_count += 1;
                if first_user_text.is_none() {
                    let msg = val.get("message");
                    let role = msg
                        .and_then(|m| m.get("role"))
                        .and_then(|r| r.as_str())
                        .unwrap_or("");
                    if role == "user" {
                        if let Some(txt) = msg.and_then(extract_message_text) {
                            let one_line = txt
                                .lines()
                                .find(|l| !l.trim().is_empty())
                                .unwrap_or("")
                                .trim();
                            if !one_line.is_empty() {
                                first_user_text = Some(truncate_chars(one_line, 48));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        // Only scan the first 250 lines per file for fast sidebar startup
        if idx > 250 && custom_name.is_some() {
            break;
        }
    }

    if id.is_empty() {
        id = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "session".to_string());
    }
    if cwd.as_os_str().is_empty() {
        return None;
    }

    let title = custom_name
        .or(first_user_text)
        .unwrap_or_else(|| format!("Session {}", truncate_chars(&id, 8)));

    Some(SessionSummary {
        id,
        path: path.to_path_buf(),
        cwd,
        title,
        modified,
        message_count,
        backend: BackendKind::Pi,
        is_unified: false,
        backend_session_id: None,
        worktree_path: None,
        model_id: None,
    })
}

pub fn load_session_items(path: &Path) -> Vec<LoadedItem> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut items: Vec<LoadedItem> = Vec::new();

    for line in reader.lines().map_while(Result::ok) {
        let Ok(val) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if val.get("type").and_then(|v| v.as_str()) != Some("message") {
            continue;
        }
        let Some(msg) = val.get("message") else {
            continue;
        };
        let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
        match role {
            "user" => {
                if let Some(text) = extract_message_text(msg) {
                    items.push(LoadedItem::User { text });
                }
            }
            "assistant" => {
                let mut thinking = String::new();
                let mut text = String::new();
                let mut tool_calls: Vec<(String, String, Value)> = Vec::new();

                if let Some(arr) = msg.get("content").and_then(|c| c.as_array()) {
                    for part in arr {
                        let pt = part.get("type").and_then(|v| v.as_str()).unwrap_or("");
                        match pt {
                            "thinking" => {
                                if let Some(t) = part.get("thinking").and_then(|v| v.as_str()) {
                                    thinking.push_str(t);
                                }
                            }
                            "text" => {
                                if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                                    let (th, body) = split_inline_think_tags(t);
                                    if !th.is_empty() {
                                        if !thinking.is_empty() {
                                            thinking.push('\n');
                                        }
                                        thinking.push_str(&th);
                                    }
                                    text.push_str(&body);
                                }
                            }
                            "toolCall" => {
                                let id = part
                                    .get("id")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let name = part
                                    .get("name")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("tool")
                                    .to_string();
                                let args = part.get("arguments").cloned().unwrap_or(Value::Null);
                                tool_calls.push((id, name, args));
                            }
                            _ => {}
                        }
                    }
                }
                if !thinking.trim().is_empty() || !text.trim().is_empty() {
                    items.push(LoadedItem::Assistant {
                        thinking: thinking.trim().to_string(),
                        text: text.trim().to_string(),
                    });
                }
                for (id, name, args) in tool_calls {
                    items.push(LoadedItem::ToolCall {
                        id,
                        name,
                        args,
                        output: String::new(),
                        is_error: false,
                    });
                }
            }
            "toolResult" => {
                let call_id = msg.get("toolCallId").and_then(|v| v.as_str()).unwrap_or("");
                let is_error = msg
                    .get("isError")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let out = extract_message_text(msg).unwrap_or_default();
                if let Some(LoadedItem::ToolCall {
                    output,
                    is_error: err,
                    ..
                }) = items.iter_mut().rev().find(|it| match it {
                    LoadedItem::ToolCall { id, .. } => id == call_id,
                    _ => false,
                }) {
                    *output = out;
                    *err = is_error;
                }
            }
            _ => {}
        }
    }

    items
}

fn extract_message_text(msg: &Value) -> Option<String> {
    if let Some(s) = msg.get("content").and_then(|c| c.as_str()) {
        return Some(s.to_string());
    }
    let arr = msg.get("content").and_then(|c| c.as_array())?;
    let mut parts = Vec::new();
    for item in arr {
        if item.get("type").and_then(|v| v.as_str()) == Some("text") {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                parts.push(t.to_string());
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

fn split_inline_think_tags(input: &str) -> (String, String) {
    if let (Some(start), Some(end)) = (input.find("<think>"), input.find("</think>")) {
        if end > start {
            let think = input[start + 7..end].trim().to_string();
            let mut rest = String::new();
            rest.push_str(&input[..start]);
            rest.push_str(&input[end + 8..]);
            return (think, rest);
        }
    }
    (String::new(), input.to_string())
}

#[allow(dead_code)]
pub fn format_relative_time(dt: DateTime<Utc>) -> String {
    let secs = (Utc::now() - dt).num_seconds().max(0);
    if secs < 60 {
        "now".to_string()
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        format!("{}h", secs / 3600)
    } else if secs < 86400 * 7 {
        format!("{}d", secs / 86400)
    } else {
        dt.format("%b %d").to_string()
    }
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use std::io::Write;

    #[test]
    fn loads_session_jsonl_with_think_tags_and_tool_results() {
        let tmp = std::env::temp_dir().join(format!(
            "agent-tui-test-session-{}.jsonl",
            std::process::id()
        ));
        let mut f = File::create(&tmp).unwrap();
        writeln!(
            f,
            r#"{{"type":"session","version":3,"id":"sess-1","cwd":"/tmp/demo"}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"type":"message","message":{{"role":"user","content":[{{"type":"text","text":"Fix calc.py"}}]}}}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"type":"message","message":{{"role":"assistant","content":[{{"type":"text","text":"<think>check file</think>Reading now."}},{{"type":"toolCall","id":"tc1","name":"read","arguments":{{"path":"calc.py"}}}}]}}}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"type":"message","message":{{"role":"toolResult","toolCallId":"tc1","isError":false,"content":[{{"type":"text","text":"def add(a,b): return a+b"}}]}}}}"#
        )
        .unwrap();
        drop(f);

        let summary = parse_session_summary(&tmp).expect("summary parsed");
        assert_eq!(summary.id, "sess-1");
        assert_eq!(summary.cwd, PathBuf::from("/tmp/demo"));
        assert_eq!(summary.title, "Fix calc.py");

        let items = load_session_items(&tmp);
        assert_eq!(items.len(), 3);
        match &items[1] {
            LoadedItem::Assistant { thinking, text } => {
                assert_eq!(thinking, "check file");
                assert_eq!(text, "Reading now.");
            }
            other => panic!("unexpected: {other:?}"),
        }
        match &items[2] {
            LoadedItem::ToolCall {
                id,
                name,
                output,
                is_error,
                ..
            } => {
                assert_eq!(id, "tc1");
                assert_eq!(name, "read");
                assert_eq!(output, "def add(a,b): return a+b");
                assert!(!is_error);
            }
            other => panic!("unexpected: {other:?}"),
        }
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn truncates_unicode_safely_and_formats_relative_time() {
        assert_eq!(truncate_chars("hello", 10), "hello");
        assert_eq!(truncate_chars("héllo world", 5), "héllo…");
        assert_eq!(
            format_relative_time(Utc::now() - Duration::seconds(10)),
            "now"
        );
        assert_eq!(
            format_relative_time(Utc::now() - Duration::minutes(12)),
            "12m"
        );
        assert_eq!(format_relative_time(Utc::now() - Duration::hours(3)), "3h");
        assert_eq!(format_relative_time(Utc::now() - Duration::days(2)), "2d");
    }
}
