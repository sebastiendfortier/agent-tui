use crate::config::PermissionPolicy;
use crate::pi::rpc::{find_pi_binary, is_shell_env_noise, ModelInfo, PiClient, PiState, RpcEvent};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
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
}

pub fn find_backend_binary(kind: BackendKind, explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if p.exists() {
            return Ok(p.to_path_buf());
        }
        anyhow::bail!("Specified binary does not exist: {}", p.display());
    }

    match kind {
        BackendKind::Pi => find_pi_binary(None),
        BackendKind::Agy => find_in_path_or_extra(&["agy-cli", "agy"])
            .context("Could not find `agy-cli` or `agy` on PATH"),
        BackendKind::OpenCode => {
            find_in_path_or_extra(&["opencode"]).context("Could not find `opencode` on PATH")
        }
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
    None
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
            Self::Acp(_) | Self::StreamCli(_) => Ok(()),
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
        let sid_bg = Arc::clone(&session_id);
        let stdin_bg = Arc::clone(&stdin);
        let policy_bg = Arc::clone(&policy_arc);
        let tx_bg = event_tx.clone();
        let sk_bg = session_key.clone();

        tokio::spawn(async move {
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

    pub async fn set_model(&self, model_id: &str) -> Result<()> {
        let sid = self.session_id.lock().await.clone().unwrap_or_default();
        self.send_rpc(
            "session/set_model",
            json!({ "sessionId": sid, "modelId": model_id }),
        )
        .await?;
        Ok(())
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
            permission_policy: Arc::new(Mutex::new(permission_policy)),
            active_child: Arc::new(Mutex::new(None)),
            session_key,
            event_tx,
        }
    }

    pub async fn set_permission_policy(&self, policy: PermissionPolicy) {
        *self.permission_policy.lock().await = policy;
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
                thinking_level: "medium".to_string(),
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

        let args = build_stream_cli_args(
            self.kind,
            policy,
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
/// translating `PermissionPolicy` into each CLI's native permission/sandbox flags.
pub fn build_stream_cli_args(
    kind: BackendKind,
    policy: PermissionPolicy,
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
            if policy == PermissionPolicy::FullAuto {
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
            args.extend([
                "run".into(),
                "--format".into(),
                "json".into(),
                "--thinking".into(),
            ]);
            if policy == PermissionPolicy::FullAuto {
                args.push("--auto".into());
            }
            if let Some(m) = model.filter(|m| !m.is_empty() && *m != "default") {
                args.extend(["--model".into(), m.into()]);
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
            let perm_mode = match policy {
                PermissionPolicy::FullAuto => "bypassPermissions",
                PermissionPolicy::Ask => "default",
                PermissionPolicy::ReadOnly => "plan",
            };
            args.extend(["--permission-mode".into(), perm_mode.into()]);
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
            match policy {
                PermissionPolicy::FullAuto => args.push("--full-auto".into()),
                PermissionPolicy::ReadOnly => args.extend(["--sandbox".into(), "read-only".into()]),
                PermissionPolicy::Ask => {}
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
}
