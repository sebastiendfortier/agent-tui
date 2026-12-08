use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, Mutex};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub context_window: u64,
    #[serde(default)]
    pub max_tokens: u64,
}

impl ModelInfo {
    pub fn display_name(&self) -> &str {
        if self.name.is_empty() {
            &self.id
        } else {
            &self.name
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PiState {
    pub model: Option<ModelInfo>,
    #[serde(default)]
    pub thinking_level: String,
    #[serde(default)]
    pub is_streaming: bool,
    #[serde(default)]
    pub is_compacting: bool,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub session_file: Option<String>,
    #[serde(default)]
    pub session_name: Option<String>,
    #[serde(default)]
    pub message_count: usize,
    #[serde(default)]
    pub pending_message_count: usize,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PiCommandInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub source: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub total: u64,
}

/// Filter harmless HPC `module`/`ml` bash function import noise from subprocess stderr/output.
pub fn is_shell_env_noise(line: &str) -> bool {
    line.contains("error importing function definition")
        || line.contains("syntax error: unexpected end of file")
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum RpcEvent {
    State(PiState),
    Models(Vec<ModelInfo>),
    Commands(Vec<PiCommandInfo>),
    CommandResponse {
        command: String,
        success: bool,
        error: Option<String>,
    },
    AgentStart,
    AgentEnd,
    TurnStart,
    TurnEnd,
    AssistantMessageStart,
    ThinkingDelta(String),
    TextDelta(String),
    AssistantMessageEnd {
        usage: Option<TokenUsage>,
        error_message: Option<String>,
    },
    ToolStart {
        tool_call_id: String,
        tool_name: String,
        args: Value,
    },
    ToolUpdate {
        tool_call_id: String,
        tool_name: String,
        output: String,
    },
    ToolEnd {
        tool_call_id: String,
        tool_name: String,
        output: String,
        is_error: bool,
        duration_ms: Option<u64>,
    },
    /// Native session/thread ID reported by non-Pi backends (`claude`, `codex`, `cursor`, `opencode`, `agy`).
    BackendSessionId(String),
    /// Active model ID reported by an ACP backend (`agy`, `opencode`).
    BackendModel(String),
    /// Thinking effort reported by ACP (`thought_level` for Agy, `effort` for OpenCode).
    /// An empty `levels` list means the current model does not offer it.
    ThoughtLevels {
        levels: Vec<String>,
        current: String,
    },
    /// ACP session mode id (`auto`/`plan` for Agy, `build`/`plan` for OpenCode).
    BackendMode(String),
    /// Interactive permission request from a bidirectional backend (e.g., ACP `session/request_permission`).
    PermissionRequest {
        request_id: Value,
        tool_name: String,
        detail: String,
        allow_option_id: String,
    },
    CompactionStart,
    CompactionEnd,
    Stderr(String),
    ProcessExited(Option<i32>),
}

pub struct PiClient {
    stdin: Mutex<ChildStdin>,
    child: Arc<Mutex<Child>>,
    next_id: AtomicU64,
    shutting_down: Arc<AtomicBool>,
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn find_pi_binary(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if is_executable_file(p) {
            return Ok(p.to_path_buf());
        }
        anyhow::bail!(
            "Specified --pi-bin is not an executable file: {}",
            p.display()
        );
    }

    if let Ok(env_bin) = std::env::var("PI_BIN") {
        let trimmed = env_bin.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if is_executable_file(&p) {
                return Ok(p);
            }
        }
    }

    // Check PATH and optional AGENT_TUI_EXTRA_BIN_DIRS for `pi`
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("pi");
            if is_executable_file(&candidate) {
                return Ok(candidate);
            }
        }
    }
    if let Ok(extra) = std::env::var("AGENT_TUI_EXTRA_BIN_DIRS") {
        for dir in std::env::split_paths(&extra) {
            let candidate = dir.join("pi");
            if is_executable_file(&candidate) {
                return Ok(candidate);
            }
        }
    }

    anyhow::bail!(
        "Could not locate `pi` binary on PATH. Install pi, pass --pi-bin /path/to/pi, or choose another backend with --backend (claude|codex|cursor|opencode|agy)."
    )
}

impl PiClient {
    pub async fn spawn(
        pi_bin: PathBuf,
        cwd: &Path,
        session: Option<&str>,
        model: Option<&str>,
        thinking: Option<&str>,
        pi_extra_args: &[String],
    ) -> Result<(Self, mpsc::UnboundedReceiver<RpcEvent>)> {
        let mut cmd = Command::new(&pi_bin);
        cmd.arg("--mode").arg("rpc");
        if let Some(s) = session.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg("--session").arg(s);
        }
        if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) {
            cmd.arg("--model").arg(m);
        }
        if let Some(t) = thinking.map(str::trim).filter(|t| !t.is_empty()) {
            cmd.arg("--thinking").arg(t);
        }
        for extra in pi_extra_args {
            cmd.arg(extra);
        }
        cmd.current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn pi RPC process: {}", pi_bin.display()))?;

        let stdin = child.stdin.take().context("Failed to capture pi stdin")?;
        let stdout = child.stdout.take().context("Failed to capture pi stdout")?;
        let stderr = child.stderr.take().context("Failed to capture pi stderr")?;
        let child_arc = Arc::new(Mutex::new(child));

        let (tx, rx) = mpsc::unbounded_channel();
        let shutting_down = Arc::new(AtomicBool::new(false));

        // Stdout JSON-lines reader
        let tx_out = tx.clone();
        let child_bg = Arc::clone(&child_arc);
        let shutdown_out = Arc::clone(&shutting_down);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !trimmed.starts_with('{') {
                    if !is_shell_env_noise(trimmed) && !shutdown_out.load(Ordering::SeqCst) {
                        let _ = tx_out.send(RpcEvent::Stderr(trimmed.to_string()));
                    }
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                    if let Some(ev) = parse_rpc_event(&val) {
                        let _ = tx_out.send(ev);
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
                let _ = tx_out.send(RpcEvent::ProcessExited(code));
            }
        });

        // Stderr reader (filter out harmless HPC module function import noise)
        let tx_err = tx;
        let shutdown_err = Arc::clone(&shutting_down);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if is_shell_env_noise(&line) || shutdown_err.load(Ordering::SeqCst) {
                    continue;
                }
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    let _ = tx_err.send(RpcEvent::Stderr(trimmed.to_string()));
                }
            }
        });

        Ok((
            Self {
                stdin: Mutex::new(stdin),
                child: child_arc,
                next_id: AtomicU64::new(1),
                shutting_down,
            },
            rx,
        ))
    }

    async fn send_raw(&self, mut payload: Value) -> Result<()> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("id".to_string(), Value::String(id));
        }
        let mut line = serde_json::to_string(&payload)?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }

    pub async fn get_state(&self) -> Result<()> {
        self.send_raw(json!({ "type": "get_state" })).await
    }

    pub async fn get_available_models(&self) -> Result<()> {
        self.send_raw(json!({ "type": "get_available_models" }))
            .await
    }

    pub async fn get_commands(&self) -> Result<()> {
        self.send_raw(json!({ "type": "get_commands" })).await
    }

    pub async fn prompt(&self, message: &str) -> Result<()> {
        self.send_raw(json!({ "type": "prompt", "message": message }))
            .await
    }

    pub async fn steer(&self, message: &str) -> Result<()> {
        self.send_raw(json!({ "type": "steer", "message": message }))
            .await
    }

    pub async fn abort(&self) -> Result<()> {
        self.send_raw(json!({ "type": "abort" })).await
    }

    pub async fn set_model(&self, provider: &str, model_id: &str) -> Result<()> {
        self.send_raw(json!({
            "type": "set_model",
            "provider": provider,
            "modelId": model_id
        }))
        .await
    }

    pub async fn set_thinking_level(&self, level: &str) -> Result<()> {
        self.send_raw(json!({
            "type": "set_thinking_level",
            "level": level
        }))
        .await
    }

    pub async fn compact(&self) -> Result<()> {
        self.send_raw(json!({ "type": "compact" })).await
    }

    pub async fn set_session_name(&self, name: &str) -> Result<()> {
        self.send_raw(json!({
            "type": "set_session_name",
            "name": name
        }))
        .await
    }

    pub async fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
    }
}

fn extract_tool_text(val: &Value) -> String {
    if let Some(content) = val.get("content").and_then(|c| c.as_array()) {
        let mut parts = Vec::new();
        for item in content {
            if let Some(t) = item.get("text").and_then(|x| x.as_str()) {
                parts.push(t.to_string());
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    if let Some(s) = val.as_str() {
        return s.to_string();
    }
    String::new()
}

pub fn parse_rpc_event(val: &Value) -> Option<RpcEvent> {
    let ev_type = val.get("type")?.as_str()?;
    match ev_type {
        "response" => {
            let command = val
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let success = val
                .get("success")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let error = val
                .get("error")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let data = val.get("data").cloned().unwrap_or(Value::Null);

            if success {
                match command.as_str() {
                    "get_state" => {
                        if let Ok(state) = serde_json::from_value::<PiState>(data.clone()) {
                            return Some(RpcEvent::State(state));
                        }
                    }
                    "get_available_models" => {
                        if let Some(models_val) = data.get("models") {
                            if let Ok(models) =
                                serde_json::from_value::<Vec<ModelInfo>>(models_val.clone())
                            {
                                return Some(RpcEvent::Models(models));
                            }
                        }
                    }
                    "get_commands" => {
                        if let Some(cmds_val) = data.get("commands") {
                            if let Ok(cmds) =
                                serde_json::from_value::<Vec<PiCommandInfo>>(cmds_val.clone())
                            {
                                return Some(RpcEvent::Commands(cmds));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some(RpcEvent::CommandResponse {
                command,
                success,
                error,
            })
        }
        "agent_start" => Some(RpcEvent::AgentStart),
        "agent_end" => Some(RpcEvent::AgentEnd),
        "turn_start" => Some(RpcEvent::TurnStart),
        "turn_end" => Some(RpcEvent::TurnEnd),
        "message_start" => {
            let role = val
                .get("message")
                .and_then(|m| m.get("role"))
                .and_then(|r| r.as_str())
                .unwrap_or("");
            if role == "assistant" {
                Some(RpcEvent::AssistantMessageStart)
            } else {
                None
            }
        }
        "message_update" => {
            let ame = val.get("assistantMessageEvent")?;
            let sub = ame.get("type")?.as_str()?;
            match sub {
                "thinking_delta" => {
                    let delta = ame.get("delta")?.as_str()?.to_string();
                    Some(RpcEvent::ThinkingDelta(delta))
                }
                "text_delta" => {
                    let delta = ame.get("delta")?.as_str()?.to_string();
                    Some(RpcEvent::TextDelta(delta))
                }
                _ => None,
            }
        }
        "message_end" => {
            let msg = val.get("message")?;
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
            if role != "assistant" {
                return None;
            }
            let usage = msg.get("usage").map(|u| {
                let input = u.get("input").and_then(|v| v.as_u64()).unwrap_or(0);
                let output = u.get("output").and_then(|v| v.as_u64()).unwrap_or(0);
                let total = u
                    .get("totalTokens")
                    .and_then(|v| v.as_u64())
                    .filter(|&t| t > 0)
                    .unwrap_or_else(|| input.saturating_add(output));
                TokenUsage {
                    input,
                    output,
                    total,
                }
            });
            let error_message = msg
                .get("errorMessage")
                .and_then(|e| e.as_str())
                .map(|s| s.to_string());
            Some(RpcEvent::AssistantMessageEnd {
                usage,
                error_message,
            })
        }
        "tool_execution_start" => Some(RpcEvent::ToolStart {
            tool_call_id: val
                .get("toolCallId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            tool_name: val
                .get("toolName")
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string(),
            args: val.get("args").cloned().unwrap_or(Value::Null),
        }),
        "tool_execution_update" => {
            let partial = val.get("partialResult").unwrap_or(&Value::Null);
            Some(RpcEvent::ToolUpdate {
                tool_call_id: val
                    .get("toolCallId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                tool_name: val
                    .get("toolName")
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string(),
                output: extract_tool_text(partial),
            })
        }
        "tool_execution_end" => {
            let result = val.get("result").unwrap_or(&Value::Null);
            Some(RpcEvent::ToolEnd {
                tool_call_id: val
                    .get("toolCallId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                tool_name: val
                    .get("toolName")
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string(),
                output: extract_tool_text(result),
                is_error: val
                    .get("isError")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                duration_ms: val.get("durationMs").and_then(|v| v.as_u64()),
            })
        }
        "auto_compaction_start" => Some(RpcEvent::CompactionStart),
        "auto_compaction_end" => Some(RpcEvent::CompactionEnd),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_text_and_thinking_deltas() {
        let ev = json!({
            "type": "message_update",
            "assistantMessageEvent": { "type": "text_delta", "delta": "hello" }
        });
        match parse_rpc_event(&ev) {
            Some(RpcEvent::TextDelta(s)) => assert_eq!(s, "hello"),
            other => panic!("unexpected: {other:?}"),
        }

        let ev2 = json!({
            "type": "message_update",
            "assistantMessageEvent": { "type": "thinking_delta", "delta": "hmm" }
        });
        match parse_rpc_event(&ev2) {
            Some(RpcEvent::ThinkingDelta(s)) => assert_eq!(s, "hmm"),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn parses_tool_execution_end() {
        let ev = json!({
            "type": "tool_execution_end",
            "toolCallId": "call_1",
            "toolName": "bash",
            "isError": false,
            "durationMs": 42,
            "result": { "content": [{ "type": "text", "text": "ok\n" }] }
        });
        match parse_rpc_event(&ev) {
            Some(RpcEvent::ToolEnd {
                tool_call_id,
                tool_name,
                output,
                is_error,
                duration_ms,
            }) => {
                assert_eq!(tool_call_id, "call_1");
                assert_eq!(tool_name, "bash");
                assert_eq!(output, "ok\n");
                assert!(!is_error);
                assert_eq!(duration_ms, Some(42));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn parses_get_state_and_models_and_errors() {
        let state_ev = json!({
            "type": "response",
            "command": "get_state",
            "success": true,
            "data": {
                "model": {
                    "id": "example/qwen-coder",
                    "name": "Qwen Coder",
                    "provider": "openai",
                    "reasoning": true,
                    "contextWindow": 229376,
                    "maxTokens": 32768
                },
                "thinkingLevel": "medium",
                "isStreaming": false,
                "isCompacting": false,
                "sessionId": "abc-123"
            }
        });
        match parse_rpc_event(&state_ev) {
            Some(RpcEvent::State(s)) => {
                assert_eq!(s.thinking_level, "medium");
                assert_eq!(s.model.as_ref().unwrap().id, "example/qwen-coder");
                assert_eq!(s.model.as_ref().unwrap().display_name(), "Qwen Coder");
            }
            other => panic!("unexpected: {other:?}"),
        }

        let models_ev = json!({
            "type": "response",
            "command": "get_available_models",
            "success": true,
            "data": {
                "models": [
                    { "id": "example/qwen-coder", "name": "Qwen Coder", "provider": "openai" },
                    { "id": "example/mini-code-1.0", "name": "", "provider": "openai" }
                ]
            }
        });
        match parse_rpc_event(&models_ev) {
            Some(RpcEvent::Models(ms)) => {
                assert_eq!(ms.len(), 2);
                assert_eq!(ms[1].display_name(), "example/mini-code-1.0");
            }
            other => panic!("unexpected: {other:?}"),
        }

        let err_ev = json!({
            "type": "response",
            "command": "set_model",
            "success": false,
            "error": "unknown model"
        });
        match parse_rpc_event(&err_ev) {
            Some(RpcEvent::CommandResponse {
                command,
                success,
                error,
                ..
            }) => {
                assert_eq!(command, "set_model");
                assert!(!success);
                assert_eq!(error.as_deref(), Some("unknown model"));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn parses_message_end_usage_and_compaction() {
        let msg_end = json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "usage": { "input": 1000, "output": 250, "totalTokens": 1250 },
                "errorMessage": "rate limited"
            }
        });
        match parse_rpc_event(&msg_end) {
            Some(RpcEvent::AssistantMessageEnd {
                usage: Some(u),
                error_message: Some(err),
            }) => {
                assert_eq!(u.total, 1250);
                assert_eq!(err, "rate limited");
            }
            other => panic!("unexpected: {other:?}"),
        }

        assert!(matches!(
            parse_rpc_event(&json!({"type": "auto_compaction_start"})),
            Some(RpcEvent::CompactionStart)
        ));
        assert!(matches!(
            parse_rpc_event(&json!({"type": "auto_compaction_end"})),
            Some(RpcEvent::CompactionEnd)
        ));
    }

    #[tokio::test]
    async fn intentional_shutdown_suppresses_process_exited() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("agent-tui-pi-shutdown-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake_pi = dir.join("fake-pi");
        std::fs::write(
            &fake_pi,
            "#!/usr/bin/env python3\nimport sys, time\ntime.sleep(5)\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_pi, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (client, mut rx) = {
            let mut attempt = 0;
            loop {
                match PiClient::spawn(fake_pi.clone(), &dir, None, None, None, &[]).await {
                    Ok(res) => break res,
                    Err(e) if attempt < 10 && format!("{e:#}").contains("Text file busy") => {
                        attempt += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    }
                    Err(e) => panic!("Failed to spawn fake pi: {e:#}"),
                }
            }
        };
        client.shutdown().await;
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        while let Ok(ev) = rx.try_recv() {
            assert!(
                !matches!(ev, RpcEvent::ProcessExited(_)),
                "intentional shutdown must suppress ProcessExited"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
