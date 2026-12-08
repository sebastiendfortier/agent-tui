mod app;
mod backend;
mod config;
mod external;
mod git;
mod markdown;
mod pi;
mod preview;
mod scheduler;
mod session_store;
mod terminal;
mod theme;
mod ui;

use anyhow::Result;
use app::{
    ActiveModal, App, ChatItem, CustomTab, DragTarget, ExternalTool, FocusPane, FolderBrowserState,
    InspectorTab, PendingAction,
};
use backend::{
    cycle_available_backend, detect_installed_backends, resolve_startup_backend, AgentHandle,
    BackendKind,
};
use clap::Parser;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use futures::StreamExt;
use pi::rpc::RpcEvent;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::time::Duration;
use theme::set_theme_preset;
use tokio::sync::mpsc;

#[derive(Parser, Debug)]
#[command(
    name = "agent-tui",
    version,
    about = "Sleek Cursor/Antigravity-style Rust-musl TUI supporting pi, agy-cli, opencode, cursor-agent, claude & codex"
)]
struct Cli {
    /// Workspace directory (defaults to current directory)
    #[arg(long, short = 'C')]
    cwd: Option<PathBuf>,

    /// Agent CLI backend: pi (default), agy, opencode, cursor, claude, codex
    #[arg(long, short = 'b')]
    backend: Option<String>,

    /// Explicit path to backend binary (auto-discovers by default)
    #[arg(long)]
    pi_bin: Option<PathBuf>,

    /// Initial model ID or pattern (optional; uses backend default or AGENT_TUI_DEFAULT_MODEL)
    #[arg(long, short = 'm')]
    model: Option<String>,

    /// Initial thinking level (off, minimal, low, medium, high)
    #[arg(long, short = 't')]
    thinking: Option<String>,

    /// Resume a specific session file or ID
    #[arg(long, short = 's')]
    session: Option<String>,
}

fn restore_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(
        io::stdout(),
        crossterm::cursor::Show,
        LeaveAlternateScreen,
        DisableMouseCapture,
        DisableBracketedPaste
    );
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let cwd = match cli.cwd {
        Some(p) => std::fs::canonicalize(&p).unwrap_or(p),
        None => std::env::current_dir()?,
    };
    let cfg = config::AppConfig::load();
    let explicit_backend = cli.backend.as_deref().and_then(BackendKind::parse_name);
    let initial_backend = if cli.pi_bin.is_some() {
        explicit_backend.unwrap_or(cfg.default_backend)
    } else {
        let installed = detect_installed_backends();
        resolve_startup_backend(
            explicit_backend,
            config::default_backend_from_env(),
            cfg.default_backend,
            &installed,
        )?
    };
    let initial_model = cli.model.or_else(|| {
        if initial_backend == BackendKind::Pi && !cfg.default_model.trim().is_empty() {
            Some(cfg.default_model.clone())
        } else {
            None
        }
    });
    let initial_policy = initial_backend
        .capabilities()
        .clamp_permission(cfg.permission_policy);
    let initial_mode = initial_backend
        .capabilities()
        .clamp_mode(app::AgentMode::Agent);

    let (event_tx, mut rpc_rx) = mpsc::unbounded_channel::<(String, RpcEvent)>();
    let initial_key = "s1".to_string();
    let initial_pi_extra = config::resolve_pi_extra_args(&cfg.pi_extra_args);

    let (initial_handle, bin_path) = AgentHandle::spawn(
        initial_backend,
        cli.pi_bin.as_deref(),
        &cwd,
        cli.session.as_deref(),
        initial_model.as_deref(),
        cli.thinking.as_deref(),
        initial_mode,
        initial_policy,
        initial_key.clone(),
        event_tx.clone(),
        &initial_pi_extra,
    )
    .await?;

    let mut clients: HashMap<String, AgentHandle> = HashMap::new();
    clients.insert(initial_key.clone(), initial_handle);

    // Track Pi spawns that specified `--model` so a startup crash (e.g. retired model)
    // automatically retries once without `--model` instead of trapping the user.
    let mut pi_startup_model: HashMap<String, (PathBuf, Option<String>, Option<String>, String)> =
        HashMap::new();
    if initial_backend == BackendKind::Pi {
        if let Some(ref m) = initial_model {
            if !m.trim().is_empty() {
                pi_startup_model.insert(
                    initial_key,
                    (
                        cwd.clone(),
                        cli.session.clone(),
                        cli.thinking.clone(),
                        m.clone(),
                    ),
                );
            }
        }
    }

    // Build App state (git/file/preview scans) BEFORE enabling raw mode & mouse capture
    // so slow startup probes don't queue stray terminal/mouse escape bytes before EventStream starts.
    let mut app = App::new(cwd, bin_path.display().to_string());
    app.backend = initial_backend;
    app.permission_policy = initial_policy;
    app.agent_mode = initial_mode;
    app.sync_active_backend_capabilities();

    // Install panic hook to always restore terminal cleanly
    let orig_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        orig_hook(info);
    }));

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    // Drain any pre-existing startup events (e.g. terminal replies or buffered mouse motion)
    while crossterm::event::poll(Duration::ZERO).unwrap_or(false) {
        let _ = crossterm::event::read();
    }

    // Background model discovery for all installed non-Pi backends so switching CLI in
    // "+ New Conversation" or ModelPicker immediately shows each agent's real models.
    let (models_tx, mut models_rx) =
        mpsc::unbounded_channel::<(BackendKind, Vec<pi::rpc::ModelInfo>)>();
    for &kind in &app.available_backends {
        if kind != BackendKind::Pi {
            let tx = models_tx.clone();
            tokio::task::spawn_blocking(move || {
                let discovered = backend::discover_backend_models(kind);
                let _ = tx.send((kind, discovered));
            });
        }
    }

    let mut events = Some(EventStream::new());
    let mut ticker = tokio::time::interval(Duration::from_millis(90));

    let run_res: Result<()> = loop {
        terminal.draw(|f| ui::render(f, &mut app))?;

        // Re-render rich file preview (lume/bat/chafa) at exact panel dimensions when resized
        if app.show_inspector
            && app.inspector_tab == InspectorTab::Files
            && app.dragging == DragTarget::None
            && app.hits.inspector_rect.width > 0
            && app.file_preview_needs_refresh()
        {
            app.load_selected_file_preview();
            terminal.draw(|f| ui::render(f, &mut app))?;
        }

        // Drain any pending actions triggered by UI events
        let actions: Vec<PendingAction> = std::mem::take(&mut app.pending_actions);
        for act in actions {
            match act {
                PendingAction::SendPrompt(msg) => {
                    if let Some(client) = clients.get(&app.active_session_key) {
                        if let Err(e) = client.prompt(&msg).await {
                            app.toast(format!("Send failed: {e}"));
                            app.is_streaming = false;
                        }
                    } else {
                        app.is_streaming = false;
                        app.toast(
                            "No active agent process — switch backend or start a new session",
                        );
                    }
                }
                PendingAction::Steer(msg) => {
                    if let Some(client) = clients.get(&app.active_session_key) {
                        if let Err(e) = client.steer(&msg).await {
                            app.toast(format!("Steer failed: {e}"));
                        }
                    } else {
                        app.is_streaming = false;
                        app.toast(
                            "No active agent process — switch backend or start a new session",
                        );
                    }
                }
                PendingAction::Abort => {
                    if let Some(client) = clients.get(&app.active_session_key) {
                        let _ = client.abort().await;
                    }
                }
                PendingAction::SetModel { provider, model_id } => {
                    if let Some(client) = clients.get(&app.active_session_key) {
                        if let Err(e) = client.set_model(&provider, &model_id).await {
                            app.toast(format!("Model switch failed: {e}"));
                        }
                    }
                }
                PendingAction::SetThinking(level) => {
                    if let Some(client) = clients.get(&app.active_session_key) {
                        let _ = client.set_thinking_level(&level).await;
                    }
                }
                PendingAction::SetMode(mode) => {
                    if let Some(client) = clients.get(&app.active_session_key) {
                        client.set_mode(mode).await;
                    }
                }
                PendingAction::NewSession => {
                    // Snapshot & persist the previous conversation BEFORE clearing items!
                    app.save_active_session();
                    app.persist_active_session();
                    let old_key = app.active_session_key.clone();
                    let new_key = app.alloc_session_key();
                    let default_model = if app.backend == BackendKind::Pi
                        && !app.config.default_model.trim().is_empty()
                    {
                        Some(app.config.default_model.as_str())
                    } else {
                        None
                    };
                    let caps = app.backend.capabilities();
                    let clamped_policy = caps.clamp_permission(app.permission_policy);
                    let clamped_mode = caps.clamp_mode(app.agent_mode);
                    let pi_extra = app.pi_extra_args();
                    match AgentHandle::spawn(
                        app.backend,
                        None,
                        &app.cwd,
                        None,
                        default_model,
                        None,
                        clamped_mode,
                        clamped_policy,
                        new_key.clone(),
                        event_tx.clone(),
                        &pi_extra,
                    )
                    .await
                    {
                        Ok((handle, _)) => {
                            // Shut down previous handle if it was empty / not kept in live_sessions
                            if !app.live_sessions.iter().any(|s| s.key == old_key) {
                                if let Some(old) = clients.remove(&old_key) {
                                    old.shutdown().await;
                                }
                            }
                            clients.insert(new_key.clone(), handle);
                            if app.backend == BackendKind::Pi {
                                if let Some(m) = default_model {
                                    pi_startup_model.insert(
                                        new_key.clone(),
                                        (app.cwd.clone(), None, None, m.to_string()),
                                    );
                                }
                            }
                            app.recent_stderr.remove(&old_key);
                            app.recent_stderr.remove(&new_key);
                            app.items.clear();
                            app.chat_scroll = 0;
                            app.chat_auto_scroll = true;
                            app.chat_select = None;
                            app.is_streaming = false;
                            app.turn_may_edit = false;
                            app.provisional_session_retired = false;
                            app.agy_thought_levels = None;
                            app.pi_commands.clear();
                            app.pi_state = pi::rpc::PiState::default();
                            app.total_tokens = pi::rpc::TokenUsage::default();
                            app.active_session_path = None;
                            app.active_unified_id = app.alloc_unified_id(&new_key);
                            app.active_backend_session_id = None;
                            app.backend_sessions.clear();
                            app.last_backend_item_idx.clear();
                            app.pending_handoff = None;
                            app.checkpoints.clear();
                            app.active_session_key = new_key;
                            app.permission_policy = clamped_policy;
                            app.agent_mode = clamped_mode;
                            app.sync_active_backend_capabilities();
                            app.focus = FocusPane::Composer;
                            app.toast("Started new agent session");
                        }
                        Err(e) => app.toast(format!("New session failed: {e}")),
                    }
                }
                PendingAction::StartNewAgent {
                    backend: target_backend,
                    cwd: target_cwd,
                    branch,
                    use_worktree: _,
                    model_id,
                    permission_policy,
                    mode,
                    thinking,
                } => {
                    let dir = std::fs::canonicalize(&target_cwd).unwrap_or(target_cwd);
                    if !dir.is_dir() {
                        app.toast(format!("Folder does not exist: {}", dir.display()));
                        continue;
                    }
                    // Keep the previous session alive & running in background!
                    app.save_active_session();
                    app.persist_active_session();
                    let old_key = app.active_session_key.clone();
                    let new_key = app.alloc_session_key();

                    // Worktree isolation is ALWAYS enabled in git repos regardless of backend.
                    let (spawn_dir, worktree_repo, wt_branch) = if git::git_repo_root(&dir)
                        .is_some()
                    {
                        match git::create_session_worktree(&dir, branch.as_deref(), &new_key) {
                            Ok(wt) => (wt.path, Some(wt.repo_root), Some(wt.branch)),
                            Err(e) => {
                                app.toast(format!("Worktree failed ({e}), using shared folder"));
                                (dir.clone(), None, None)
                            }
                        }
                    } else {
                        (dir.clone(), None, None)
                    };

                    let caps = target_backend.capabilities();
                    let clamped_policy = caps.clamp_permission(permission_policy);
                    let clamped_mode = caps.clamp_mode(mode);
                    let thinking_levels =
                        target_backend.thinking_levels_for(model_id.as_deref().unwrap_or(""));
                    let thinking_arg = if !thinking.is_empty() && !thinking_levels.is_empty() {
                        Some(thinking.as_str())
                    } else {
                        None
                    };
                    let pi_extra = app.pi_extra_args();

                    match AgentHandle::spawn(
                        target_backend,
                        None,
                        &spawn_dir,
                        None,
                        model_id.as_deref(),
                        thinking_arg,
                        clamped_mode,
                        clamped_policy,
                        new_key.clone(),
                        event_tx.clone(),
                        &pi_extra,
                    )
                    .await
                    {
                        Ok((new_handle, new_bin)) => {
                            if !app.live_sessions.iter().any(|s| s.key == old_key) {
                                if let Some(old) = clients.remove(&old_key) {
                                    old.shutdown().await;
                                }
                            }
                            clients.insert(new_key.clone(), new_handle);
                            if target_backend == BackendKind::Pi {
                                if let Some(ref m) = model_id {
                                    if !m.trim().is_empty() {
                                        pi_startup_model.insert(
                                            new_key.clone(),
                                            (
                                                spawn_dir.clone(),
                                                None,
                                                thinking_arg.map(str::to_string),
                                                m.clone(),
                                            ),
                                        );
                                    }
                                }
                            }
                            app.recent_stderr.remove(&old_key);
                            app.recent_stderr.remove(&new_key);
                            app.active_unified_id = app.alloc_unified_id(&new_key);
                            app.active_backend_session_id = None;
                            app.backend_sessions.clear();
                            app.last_backend_item_idx.clear();
                            app.pending_handoff = None;
                            app.checkpoints.clear();
                            app.active_session_key = new_key;
                            app.backend = target_backend;
                            app.agy_thought_levels = None;
                            app.pi_commands.clear();
                            app.pi_state = pi::rpc::PiState::default();
                            app.total_tokens = pi::rpc::TokenUsage::default();
                            app.pi_bin_label = new_bin.display().to_string();
                            app.active_worktree_repo = worktree_repo;
                            app.cwd = spawn_dir.clone();
                            app.permission_policy = clamped_policy;
                            app.agent_mode = clamped_mode;
                            if let Some(mid) = model_id.as_deref() {
                                if let Some(m) = app
                                    .models_for_backend(target_backend)
                                    .iter()
                                    .find(|m| m.id == mid)
                                    .cloned()
                                {
                                    app.pi_state.model = Some(m);
                                }
                            }
                            app.pi_state.thinking_level = thinking_arg.unwrap_or("").to_string();
                            app.sync_active_backend_capabilities();
                            app.items.clear();
                            app.is_streaming = false;
                            app.turn_may_edit = false;
                            app.provisional_session_retired = false;
                            app.chat_scroll = 0;
                            app.chat_auto_scroll = true;
                            app.chat_select = None;
                            app.active_session_path = None;
                            app.terminal = None;
                            app.pin_workspace(dir.clone());
                            app.refresh_git_and_files();
                            app.focus = FocusPane::Composer;
                            if let Some(ref b) = wt_branch {
                                app.toast(format!(
                                    "Started {} in isolated worktree [{}]",
                                    target_backend.label(),
                                    b
                                ));
                            } else {
                                app.toast(format!(
                                    "Started {} in {}",
                                    target_backend.label(),
                                    spawn_dir.display()
                                ));
                            }
                        }
                        Err(e) => {
                            // Roll back freshly created worktree on spawn failure!
                            if let Some(repo) = worktree_repo {
                                let _ = git::remove_session_worktree(&repo, &spawn_dir, true);
                            }
                            app.toast(format!("Failed to start {}: {e}", target_backend.label()))
                        }
                    }
                }
                PendingAction::CopyText(text) => {
                    app.clipboard = text.clone();
                    let _ = external::copy_to_clipboard_osc52(&text);
                    app.toast("Copied. Ctrl+V or right-click pastes into the composer");
                }
                PendingAction::ToggleMouseCapture => {
                    app.mouse_capture = !app.mouse_capture;
                    if app.mouse_capture {
                        let _ = execute!(io::stdout(), EnableMouseCapture);
                        app.toast("Mouse capture ON (drag borders, hover tooltips, click)");
                    } else {
                        let _ = execute!(io::stdout(), DisableMouseCapture);
                        app.toast("Mouse capture OFF (native click-drag select & right-click paste; F9 to restore)");
                    }
                }
                PendingAction::SetPermissionPolicy(pol) => {
                    if let Some(client) = clients.get(&app.active_session_key) {
                        client.set_permission_policy(pol).await;
                    }
                }
                PendingAction::RespondPermission {
                    request_id,
                    option_id,
                } => {
                    if let Some(client) = clients.get(&app.active_session_key) {
                        let _ = client
                            .respond_permission(request_id, option_id.as_deref())
                            .await;
                    }
                }
                PendingAction::RewindCheckpoint(idx) => {
                    app.rewind_to_checkpoint(idx);
                }
                PendingAction::Notify(msg) => {
                    let _ = external::send_terminal_notification(&msg);
                }
                PendingAction::SwitchSession {
                    path,
                    cwd,
                    backend: target_backend,
                    is_unified,
                    backend_session_id,
                    worktree_path,
                    model_id,
                } => {
                    // The conversation being left was snapshotted in `activate_sidebar_row`
                    // before its transcript was replaced.
                    let old_key = app.active_session_key.clone();
                    let new_key = app.alloc_session_key();
                    let spawn_dir = worktree_path.filter(|p| p.is_dir()).unwrap_or(cwd);
                    let resume_arg = if is_unified {
                        backend_session_id.clone()
                    } else {
                        Some(path.display().to_string())
                    };
                    let caps = target_backend.capabilities();
                    let clamped_policy = caps.clamp_permission(app.permission_policy);
                    let clamped_mode = caps.clamp_mode(app.agent_mode);
                    let pi_extra = app.pi_extra_args();
                    match AgentHandle::spawn(
                        target_backend,
                        None,
                        &spawn_dir,
                        resume_arg.as_deref(),
                        model_id.as_deref(),
                        None,
                        clamped_mode,
                        clamped_policy,
                        new_key.clone(),
                        event_tx.clone(),
                        &pi_extra,
                    )
                    .await
                    {
                        Ok((new_handle, new_bin)) => {
                            if !app.live_sessions.iter().any(|s| s.key == old_key) {
                                if let Some(old) = clients.remove(&old_key) {
                                    old.shutdown().await;
                                }
                            }
                            clients.insert(new_key.clone(), new_handle);
                            if target_backend == BackendKind::Pi {
                                if let Some(ref m) = model_id {
                                    if !m.trim().is_empty() {
                                        pi_startup_model.insert(
                                            new_key.clone(),
                                            (
                                                spawn_dir.clone(),
                                                resume_arg.clone(),
                                                None,
                                                m.clone(),
                                            ),
                                        );
                                    }
                                }
                            }
                            app.recent_stderr.remove(&old_key);
                            app.recent_stderr.remove(&new_key);
                            app.active_session_key = new_key;
                            app.backend = target_backend;
                            app.is_streaming = false;
                            app.agy_thought_levels = None;
                            app.pi_commands.clear();
                            app.backend_sessions.clear();
                            app.last_backend_item_idx.clear();
                            app.pending_handoff = None;
                            app.checkpoints.clear();
                            app.permission_policy = clamped_policy;
                            app.agent_mode = clamped_mode;
                            app.pi_bin_label = new_bin.display().to_string();
                            if let Some(mid) = model_id.as_deref() {
                                if let Some(m) = app
                                    .models_for_backend(target_backend)
                                    .iter()
                                    .find(|m| m.id == mid)
                                    .cloned()
                                {
                                    app.pi_state.model = Some(m);
                                }
                            }
                            app.sync_active_backend_capabilities();
                        }
                        Err(e) => {
                            app.active_session_key = new_key;
                            app.is_streaming = false;
                            app.items.push(app::ChatItem::System {
                                text: format!("Could not resume {}: {e}", target_backend.label()),
                                is_error: true,
                            });
                            app.toast(format!("Resume {} failed: {e}", target_backend.label()));
                        }
                    }
                }
                PendingAction::SwitchActiveBackend(kind) => {
                    let old_backend = app.backend;
                    if let Some(ref sid) = app.active_backend_session_id {
                        app.backend_sessions.insert(old_backend, sid.clone());
                    }
                    app.last_backend_item_idx
                        .insert(old_backend, app.items.len());
                    let resume_sid = app.backend_sessions.get(&kind).cloned();
                    let from_idx = if resume_sid.is_some() {
                        app.last_backend_item_idx.get(&kind).copied().unwrap_or(0)
                    } else {
                        0
                    };
                    let caps = kind.capabilities();
                    let first_model = app.models_for_backend(kind).first().cloned();
                    let model = first_model
                        .as_ref()
                        .map(|m| m.id.clone())
                        .filter(|id| !id.is_empty());
                    let valid_levels = kind.thinking_levels_for(model.as_deref().unwrap_or(""));
                    let thinking = if valid_levels.is_empty() {
                        None
                    } else {
                        let cur = app.pi_state.thinking_level.as_str();
                        valid_levels
                            .iter()
                            .copied()
                            .find(|l| l.eq_ignore_ascii_case(cur))
                            .or_else(|| {
                                valid_levels
                                    .iter()
                                    .copied()
                                    .find(|&l| l == "medium" || l == "default" || l == "low")
                            })
                            .or_else(|| valid_levels.first().copied())
                            .map(str::to_string)
                    };
                    let policy = caps.clamp_permission(app.permission_policy);
                    let mode = caps.clamp_mode(app.agent_mode);
                    let pi_extra = app.pi_extra_args();
                    let old_key = app.active_session_key.clone();
                    let new_key = app.alloc_session_key();
                    match AgentHandle::spawn(
                        kind,
                        None,
                        &app.cwd,
                        resume_sid.as_deref(),
                        model.as_deref(),
                        thinking.as_deref(),
                        mode,
                        policy,
                        new_key.clone(),
                        event_tx.clone(),
                        &pi_extra,
                    )
                    .await
                    {
                        Ok((handle, bin)) => {
                            // Explicitly shut down the previous CLI so streaming StreamCli
                            // child processes stop immediately and do not keep running.
                            if let Some(old) = clients.remove(&old_key) {
                                old.shutdown().await;
                            }
                            if let Some(ls) =
                                app.live_sessions.iter_mut().find(|s| s.key == old_key)
                            {
                                ls.key = new_key.clone();
                                ls.backend = kind;
                                ls.is_streaming = false;
                            }
                            clients.insert(new_key.clone(), handle);
                            if kind == BackendKind::Pi {
                                if let Some(ref m) = model {
                                    if !m.trim().is_empty() {
                                        pi_startup_model.insert(
                                            new_key.clone(),
                                            (
                                                app.cwd.clone(),
                                                resume_sid.clone(),
                                                thinking.clone(),
                                                m.clone(),
                                            ),
                                        );
                                    }
                                }
                            }
                            app.recent_stderr.remove(&old_key);
                            app.recent_stderr.remove(&new_key);
                            app.active_session_key = new_key;
                            app.backend = kind;
                            app.is_streaming = false;
                            app.agy_thought_levels = None;
                            app.pi_commands.clear();
                            app.active_session_path = None;
                            app.provisional_session_retired = false;
                            app.pi_bin_label = bin.display().to_string();
                            let has_resume_sid = resume_sid.is_some();
                            app.active_backend_session_id = resume_sid;
                            app.permission_policy = policy;
                            app.agent_mode = mode;
                            // Set new model BEFORE sync_active_backend_capabilities so thinking
                            // levels evaluate against the new backend's model, not the old one!
                            app.pi_state.model = first_model;
                            app.pi_state.session_id.clear();
                            app.pi_state.session_file = None;
                            app.sync_active_backend_capabilities();
                            let delta_count = app.items[from_idx.min(app.items.len())..]
                                .iter()
                                .filter(|it| !matches!(it, app::ChatItem::System { .. }))
                                .count();
                            if delta_count > 0 && (old_backend != kind || !has_resume_sid) {
                                app.pending_handoff = Some(app::HandoffContext {
                                    from_backend: old_backend,
                                    from_item_idx: from_idx,
                                });
                                if old_backend != kind {
                                    app.items.push(app::ChatItem::System {
                                        text: format!(
                                            "── Switched {} → {} (carrying over {} item(s) on next message) ──",
                                            old_backend.badge(),
                                            kind.badge(),
                                            delta_count
                                        ),
                                        is_error: false,
                                    });
                                }
                            }
                            app.toast(format!("Agent: {}", kind.label()));
                        }
                        Err(e) => app.toast(format!("Could not switch to {}: {e}", kind.label())),
                    }
                }
                PendingAction::ShutdownSession(key) => {
                    pi_startup_model.remove(&key);
                    app.recent_stderr.remove(&key);
                    if let Some(old) = clients.remove(&key) {
                        old.shutdown().await;
                    }
                }
                PendingAction::Compact => {
                    if let Some(client) = clients.get(&app.active_session_key) {
                        let _ = client.compact().await;
                    }
                }
                PendingAction::RenameSession(name) => {
                    if let Some(client) = clients.get(&app.active_session_key) {
                        let _ = client.set_session_name(&name).await;
                    }
                }
                PendingAction::RefreshState => {
                    if let Some(client) = clients.get(&app.active_session_key) {
                        let _ = client.get_state().await;
                    }
                }
                PendingAction::RunExternal(tool) => {
                    // Drop crossterm EventStream BEFORE suspending the TUI so its background
                    // stdin reader thread cannot steal keystrokes from fzf/yazi/delta/$EDITOR!
                    drop(events.take());
                    restore_terminal();
                    match tool {
                        ExternalTool::FzfMention => {
                            match external::pick_file_fzf(&app.cwd, &app.tools) {
                                Ok(Some(path)) => {
                                    app.focus = FocusPane::Composer;
                                    for ch in format!("@{path} ").chars() {
                                        app.insert_char(ch);
                                    }
                                    app.toast(format!("Attached @{path}"));
                                }
                                Ok(None) => {}
                                Err(e) => app.toast(format!("{e}")),
                            }
                        }
                        ExternalTool::Yazi => {
                            let yazi_dir = if app.workspaces.is_empty() {
                                dirs::home_dir().unwrap_or_else(|| app.cwd.clone())
                            } else {
                                app.cwd.clone()
                            };
                            match external::open_yazi(&yazi_dir, &app.tools) {
                                Ok(Some(path)) => {
                                    app.focus = FocusPane::Composer;
                                    for ch in format!("@{path} ").chars() {
                                        app.insert_char(ch);
                                    }
                                    app.toast(format!("Selected @{path}"));
                                }
                                Ok(None) => app.refresh_git_and_files(),
                                Err(e) => app.toast(format!("{e}")),
                            }
                        }
                        ExternalTool::DeltaDiff(file) => {
                            if let Err(e) =
                                external::open_delta_diff(&app.cwd, file.as_deref(), &app.tools)
                            {
                                app.toast(format!("{e}"));
                            }
                        }
                        ExternalTool::Editor(file) => {
                            if let Err(e) = external::open_in_editor(&app.cwd, &file, &app.tools) {
                                app.toast(format!("{e}"));
                            }
                            app.refresh_git_and_files();
                        }
                        ExternalTool::BatPreview(file) => {
                            if let Err(e) = external::open_bat_preview(&app.cwd, &file, &app.tools)
                            {
                                app.toast(format!("{e}"));
                            }
                        }
                        ExternalTool::Lume(file) => {
                            if let Err(e) = external::open_lume_viewer(&app.cwd, &file, &app.tools)
                            {
                                app.toast(format!("{e}"));
                            }
                        }
                        ExternalTool::BrowseFolderFzf(start) => {
                            match external::pick_folder_fzf(&start, &app.tools) {
                                Ok(Some(chosen)) => {
                                    let chosen_path = std::path::Path::new(&chosen);
                                    if !external::is_dir_writable(chosen_path) {
                                        app.toast(format!(
                                            "⚠ Read-only folder cannot be selected: {chosen}"
                                        ));
                                    } else {
                                        let branches = external::list_git_branches(chosen_path);
                                        if let ActiveModal::NewAgent(ref mut form) = app.modal {
                                            form.folder = chosen;
                                            form.branches = branches;
                                            form.branch_idx = 0;
                                            form.use_worktree = !form.branches.is_empty();
                                        }
                                    }
                                }
                                Ok(None) => {}
                                Err(e) => app.toast(format!("{e}")),
                            }
                        }
                        ExternalTool::BrowseFolderYazi(start) => {
                            match external::pick_folder_yazi(&start, &app.tools) {
                                Ok(Some(chosen)) => {
                                    let chosen_path = std::path::Path::new(&chosen);
                                    if !external::is_dir_writable(chosen_path) {
                                        app.toast(format!(
                                            "⚠ Read-only folder cannot be selected: {chosen}"
                                        ));
                                    } else {
                                        let branches = external::list_git_branches(chosen_path);
                                        if let ActiveModal::NewAgent(ref mut form) = app.modal {
                                            form.folder = chosen;
                                            form.branches = branches;
                                            form.branch_idx = 0;
                                            form.use_worktree = !form.branches.is_empty();
                                        }
                                    }
                                }
                                Ok(None) => {}
                                Err(e) => app.toast(format!("{e}")),
                            }
                        }
                    }
                    let _ = enable_raw_mode();
                    let _ = execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste);
                    if app.mouse_capture {
                        let _ = execute!(io::stdout(), EnableMouseCapture);
                    }
                    let _ = terminal.clear();
                    events = Some(EventStream::new());
                }
            }
        }

        if app.should_quit {
            break Ok(());
        }

        let ev_stream = events.get_or_insert_with(EventStream::new);
        tokio::select! {
            _ = ticker.tick() => {
                app.tick = app.tick.wrapping_add(1);
                app.poll_scheduler();
            }
            Some((sk, ev)) = rpc_rx.recv() => {
                match &ev {
                    RpcEvent::State(_) | RpcEvent::Models(_) => {
                        pi_startup_model.remove(&sk);
                    }
                    RpcEvent::ProcessExited(Some(code)) if *code != 0 => {
                        if let Some((retry_cwd, retry_sess, retry_think, failed_model)) =
                            pi_startup_model.remove(&sk)
                        {
                            app.recent_stderr.remove(&sk);
                            let pi_extra = app.pi_extra_args();
                            let clamped_policy =
                                BackendKind::Pi.capabilities().clamp_permission(app.permission_policy);
                            let clamped_mode =
                                BackendKind::Pi.capabilities().clamp_mode(app.agent_mode);
                            match AgentHandle::spawn(
                                BackendKind::Pi,
                                None,
                                &retry_cwd,
                                retry_sess.as_deref(),
                                None,
                                retry_think.as_deref(),
                                clamped_mode,
                                clamped_policy,
                                sk.clone(),
                                event_tx.clone(),
                                &pi_extra,
                            )
                            .await
                            {
                                Ok((new_handle, _)) => {
                                    clients.insert(sk, new_handle);
                                    if app
                                        .config
                                        .default_model
                                        .eq_ignore_ascii_case(&failed_model)
                                    {
                                        app.config.default_model.clear();
                                        app.config.save();
                                    }
                                    app.toast(format!(
                                        "pi rejected model '{failed_model}' — fell back to pi default"
                                    ));
                                    continue;
                                }
                                Err(e) => {
                                    app.toast(format!("pi fallback failed: {e}"));
                                }
                            }
                        }
                    }
                    _ => {}
                }
                app.handle_rpc_event_for(&sk, ev);
            }
            Some((kind, models)) = models_rx.recv() => {
                app.set_backend_models(kind, models);
            }
            maybe_ev = ev_stream.next() => {
                let Some(ev_res) = maybe_ev else {
                    // Stdin EOF / PTY hangup -> exit cleanly instead of spinning forever
                    break Ok(());
                };
                let Ok(term_ev) = ev_res else {
                    break Ok(());
                };
                match term_ev {
                    Event::Key(key) => handle_key(&mut app, key),
                    Event::Mouse(mouse) => {
                        let size = terminal.size().unwrap_or_default();
                        handle_mouse(&mut app, mouse, size.width, size.height);
                    }
                    Event::Paste(text) => {
                        if app.modal == ActiveModal::None {
                            if app.focus == FocusPane::Inspector
                                && app.inspector_tab == InspectorTab::Terminal
                            {
                                if let Some(ref mut term) = app.terminal {
                                    term.write_paste(&text);
                                }
                            } else {
                                app.focus = FocusPane::Composer;
                                app.insert_str(&text);
                            }
                        } else {
                            let sanitized = crate::markdown::sanitize_terminal_text(&text);
                            let clean: String = sanitized
                                .chars()
                                .filter(|&c| c != '\r' && c != '\n')
                                .collect();
                            if !clean.is_empty() {
                                match &mut app.modal {
                                    ActiveModal::EditConfigText { ref mut input, .. }
                                    | ActiveModal::RenameConversation { ref mut input, .. }
                                    | ActiveModal::DiffComment { ref mut input, .. } => {
                                        input.push_str(&clean);
                                    }
                                    ActiveModal::GitCommit {
                                        ref mut message, ..
                                    } => {
                                        message.push_str(&clean);
                                    }
                                    ActiveModal::CommandPalette {
                                        ref mut query,
                                        ref mut selected,
                                    } => {
                                        query.push_str(&clean);
                                        *selected = 0;
                                    }
                                    ActiveModal::Automations {
                                        ref mut input,
                                        adding,
                                        ..
                                    } if *adding => {
                                        input.push_str(&clean);
                                    }
                                    ActiveModal::NewAgent(ref mut form) if form.field == 1 => {
                                        form.folder.push_str(&clean);
                                        let p = external::expand_tilde(&form.folder);
                                        if p.is_dir() {
                                            form.branches = external::list_git_branches(&p);
                                            form.branch_idx = 0;
                                            form.use_worktree = !form.branches.is_empty();
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    Event::Resize(_, _) => {}
                    _ => {}
                }
            }
        }
    };

    app.persist_active_session();
    for client in clients.values() {
        client.shutdown().await;
    }
    restore_terminal();
    run_res
}

fn handle_key(app: &mut App, key: KeyEvent) {
    if key.kind == KeyEventKind::Release {
        return;
    }
    // Global quit (always available even inside embedded terminal)
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('q') {
        app.should_quit = true;
        return;
    }

    // Active modal intercepts all keys
    if app.modal != ActiveModal::None {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            app.should_quit = true;
            return;
        }
        handle_modal_key(app, key);
        return;
    }

    // Interactive embedded login terminal captures all normal keys (including Ctrl+C/R/K/E/P/B/F)
    // when focused, reserving only Ctrl+Q (above), Esc, and Alt+1/2/3 as escape hatches!
    if app.focus == FocusPane::Inspector && app.inspector_tab == InspectorTab::Terminal {
        if key.code == KeyCode::Esc {
            app.focus = FocusPane::Composer;
            return;
        }
        if key.modifiers.contains(KeyModifiers::ALT) {
            match key.code {
                KeyCode::Char('1') => {
                    app.show_sidebar = true;
                    app.focus = FocusPane::Sidebar;
                    return;
                }
                KeyCode::Char('2') => {
                    app.focus = FocusPane::Chat;
                    return;
                }
                KeyCode::Char('3') => {
                    app.focus = FocusPane::Composer;
                    return;
                }
                _ => {}
            }
        }
        if let Some(ref mut term) = app.terminal {
            term.send_key(key);
        }
        return;
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        if app.is_streaming {
            app.pending_actions.push(PendingAction::Abort);
            app.toast("Stopping agent…");
            return;
        }
        app.should_quit = true;
        return;
    }

    if key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V'))
    {
        app.paste_clipboard();
        return;
    }

    // Global shortcuts
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('k') | KeyCode::Char('p') => {
                app.modal = ActiveModal::CommandPalette {
                    query: String::new(),
                    selected: 0,
                };
                return;
            }
            KeyCode::Char('m') => {
                app.open_model_picker();
                return;
            }
            KeyCode::Char('t') => {
                app.cycle_thinking();
                return;
            }
            KeyCode::Char('b') => {
                app.show_sidebar = !app.show_sidebar;
                return;
            }
            KeyCode::Char('r') => {
                app.show_inspector = !app.show_inspector;
                if app.show_inspector {
                    app.refresh_git_and_files();
                }
                return;
            }
            KeyCode::Char('n') => {
                app.open_new_agent_modal();
                return;
            }
            KeyCode::Char('f') => {
                app.pending_actions
                    .push(PendingAction::RunExternal(ExternalTool::FzfMention));
                return;
            }
            KeyCode::Char('e') => {
                app.pending_actions
                    .push(PendingAction::RunExternal(ExternalTool::Yazi));
                return;
            }
            KeyCode::Char(',') => {
                app.open_customizations();
                return;
            }
            _ => {}
        }
    }

    if key.modifiers.contains(KeyModifiers::ALT) {
        match key.code {
            KeyCode::Char('1') => {
                app.show_sidebar = true;
                app.focus = FocusPane::Sidebar;
                return;
            }
            KeyCode::Char('2') => {
                app.focus = FocusPane::Chat;
                return;
            }
            KeyCode::Char('3') => {
                app.show_inspector = true;
                app.focus = FocusPane::Inspector;
                return;
            }
            KeyCode::Char('m') => {
                app.open_model_picker();
                return;
            }
            KeyCode::Char('b') => {
                app.show_sidebar = !app.show_sidebar;
                return;
            }
            KeyCode::Char(',') => {
                app.open_customizations();
                return;
            }
            KeyCode::Char('a') => {
                app.jump_to_next_attention();
                return;
            }
            _ => {}
        }
    }

    match key.code {
        KeyCode::F(1) => {
            app.modal = ActiveModal::Help;
            return;
        }
        KeyCode::F(2) => {
            app.toggle_all_thinking();
            return;
        }
        KeyCode::F(3) => {
            app.toggle_all_tools();
            return;
        }
        KeyCode::F(4) => {
            app.open_model_picker();
            return;
        }
        KeyCode::F(5) => {
            app.refresh_git_and_files();
            app.refresh_sessions();
            app.toast("Refreshed workspace");
            return;
        }
        KeyCode::F(6) => {
            app.open_customizations();
            return;
        }
        KeyCode::F(9) => {
            app.pending_actions.push(PendingAction::ToggleMouseCapture);
            return;
        }
        KeyCode::BackTab => {
            app.cycle_mode();
            return;
        }
        KeyCode::Esc => {
            if (app.chat_select.is_some() || app.composer_select.is_some())
                && app.completion_items.is_empty()
                && !app.sidebar_filtering
            {
                app.chat_select = None;
                app.composer_select = None;
                return;
            }
            if !app.completion_items.is_empty() {
                app.completion_items.clear();
                app.completion_trigger = None;
            } else if app.sidebar_filtering {
                app.sidebar_filtering = false;
                app.sidebar_filter.clear();
            } else if app.is_streaming {
                app.pending_actions.push(PendingAction::Abort);
                app.toast("Stopping agent…");
            } else {
                app.focus = FocusPane::Composer;
            }
            return;
        }
        _ => {}
    }

    // Interactive embedded login terminal captures all normal keys when focused
    if app.focus == FocusPane::Inspector && app.inspector_tab == InspectorTab::Terminal {
        if key.code == KeyCode::Esc {
            app.focus = FocusPane::Composer;
            return;
        }
        if let Some(ref mut term) = app.terminal {
            term.send_key(key);
        }
        return;
    }

    // Pane-specific keys
    match app.focus {
        FocusPane::Composer => handle_composer_key(app, key),
        FocusPane::Sidebar => handle_sidebar_key(app, key),
        FocusPane::Chat => handle_chat_key(app, key),
        FocusPane::Inspector => handle_inspector_key(app, key),
    }
}

fn handle_composer_key(app: &mut App, key: KeyEvent) {
    // Handle completion popup navigation first
    if !app.completion_items.is_empty() {
        match key.code {
            KeyCode::Down => {
                app.completion_selected =
                    (app.completion_selected + 1) % app.completion_items.len();
                return;
            }
            KeyCode::Up => {
                app.completion_selected = if app.completion_selected == 0 {
                    app.completion_items.len() - 1
                } else {
                    app.completion_selected - 1
                };
                return;
            }
            KeyCode::Tab => {
                app.accept_completion();
                return;
            }
            KeyCode::Enter
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT)
                    && !key.modifiers.contains(KeyModifiers::SHIFT) =>
            {
                app.accept_completion();
                return;
            }
            _ => {}
        }
    }

    match key.code {
        KeyCode::Enter => {
            if key.modifiers.contains(KeyModifiers::CONTROL)
                || key.modifiers.contains(KeyModifiers::ALT)
                || key.modifiers.contains(KeyModifiers::SHIFT)
            {
                app.insert_char('\n');
            } else {
                app.submit_composer();
            }
        }
        // In legacy SSH/tmux terminals, Ctrl+Enter often arrives as Ctrl+J (\n)
        KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.insert_char('\n');
        }
        KeyCode::Backspace => app.backspace(),
        KeyCode::Delete => app.delete_char(),
        KeyCode::Left => app.move_cursor_left(),
        KeyCode::Right => app.move_cursor_right(),
        KeyCode::Up if !app.input.contains('\n') => app.history_up(),
        KeyCode::Down if !app.input.contains('\n') => app.history_down(),
        KeyCode::Home => {
            app.cursor = 0;
            app.update_completions();
        }
        KeyCode::End => {
            app.cursor = app.input.len();
            app.update_completions();
        }
        KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.delete_prev_word();
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.clear_input();
        }
        KeyCode::PageUp => {
            app.chat_auto_scroll = false;
            app.chat_scroll = app.chat_scroll.saturating_sub(10);
        }
        KeyCode::PageDown => {
            app.chat_scroll = app.chat_scroll.saturating_add(10);
        }
        KeyCode::Char(c)
            if !key.modifiers.intersects(
                KeyModifiers::CONTROL
                    | KeyModifiers::ALT
                    | KeyModifiers::SUPER
                    | KeyModifiers::HYPER
                    | KeyModifiers::META,
            ) && !c.is_control() =>
        {
            app.insert_char(c);
        }
        _ => {}
    }
}

fn handle_sidebar_key(app: &mut App, key: KeyEvent) {
    if app.sidebar_filtering {
        match key.code {
            KeyCode::Enter => app.sidebar_filtering = false,
            KeyCode::Backspace => {
                app.sidebar_filter.pop();
                app.sidebar_selected = 0;
            }
            KeyCode::Char(c) => {
                app.sidebar_filter.push(c);
                app.sidebar_selected = 0;
            }
            _ => {}
        }
        return;
    }

    let rows = app.visible_sidebar_rows();
    match key.code {
        KeyCode::Char('/') => {
            app.sidebar_filtering = true;
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if !rows.is_empty() {
                let mut next = (app.sidebar_selected + 1).min(rows.len() - 1);
                while next + 1 < rows.len() && !rows[next].is_selectable() {
                    next += 1;
                }
                if rows[next].is_selectable() {
                    app.sidebar_selected = next;
                }
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if !rows.is_empty() {
                let mut prev = app
                    .sidebar_selected
                    .saturating_sub(1)
                    .min(rows.len().saturating_sub(1));
                while prev > 0 && !rows[prev].is_selectable() {
                    prev = prev.saturating_sub(1);
                }
                if rows.get(prev).map(|r| r.is_selectable()).unwrap_or(false) {
                    app.sidebar_selected = prev;
                }
            }
        }
        KeyCode::Enter | KeyCode::Char(' ') => {
            if let Some(row) = rows.get(app.sidebar_selected).cloned() {
                app.activate_sidebar_row(row);
            }
        }
        KeyCode::Char('+') | KeyCode::Char('n') => {
            if let Some(app::SidebarRow::Workspace { group_idx }) = rows.get(app.sidebar_selected) {
                if let Some(g) = app.workspaces.get(*group_idx) {
                    let cwd = g.cwd.clone();
                    app.open_new_agent_modal_in(Some(cwd));
                }
            }
        }
        KeyCode::Char('a') => match rows.get(app.sidebar_selected) {
            Some(app::SidebarRow::LiveSession { live_idx }) => {
                app.archive_conversation(app::ConversationTarget::Live {
                    live_idx: *live_idx,
                });
            }
            Some(app::SidebarRow::Session {
                group_idx,
                session_idx,
            }) => {
                app.archive_conversation(app::ConversationTarget::Saved {
                    group_idx: *group_idx,
                    session_idx: *session_idx,
                });
            }
            _ => {}
        },
        KeyCode::Char('r') => match rows.get(app.sidebar_selected) {
            Some(app::SidebarRow::LiveSession { live_idx }) => {
                app.open_rename_conversation(app::ConversationTarget::Live {
                    live_idx: *live_idx,
                });
            }
            Some(app::SidebarRow::Session {
                group_idx,
                session_idx,
            }) => {
                app.open_rename_conversation(app::ConversationTarget::Saved {
                    group_idx: *group_idx,
                    session_idx: *session_idx,
                });
            }
            _ => {}
        },
        KeyCode::Char('m') => match rows.get(app.sidebar_selected) {
            Some(app::SidebarRow::LiveSession { live_idx }) => {
                app.open_conversation_menu(app::ConversationTarget::Live {
                    live_idx: *live_idx,
                });
            }
            Some(app::SidebarRow::Session {
                group_idx,
                session_idx,
            }) => {
                app.open_conversation_menu(app::ConversationTarget::Saved {
                    group_idx: *group_idx,
                    session_idx: *session_idx,
                });
            }
            _ => {}
        },
        KeyCode::Char('x') | KeyCode::Delete => match rows.get(app.sidebar_selected) {
            Some(app::SidebarRow::Workspace { group_idx }) => {
                app.remove_workspace(*group_idx);
            }
            Some(app::SidebarRow::LiveSession { live_idx }) => {
                app.archive_conversation(app::ConversationTarget::Live {
                    live_idx: *live_idx,
                });
            }
            Some(app::SidebarRow::Session {
                group_idx,
                session_idx,
            }) => {
                app.archive_conversation(app::ConversationTarget::Saved {
                    group_idx: *group_idx,
                    session_idx: *session_idx,
                });
            }
            _ => {}
        },
        KeyCode::Right | KeyCode::Char('l') => {
            app.focus = FocusPane::Composer;
        }
        _ => {}
    }
}

fn handle_chat_key(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Down | KeyCode::Char('j') => {
            app.chat_auto_scroll = false;
            app.chat_scroll = app.chat_scroll.saturating_add(3);
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.chat_auto_scroll = false;
            app.chat_scroll = app.chat_scroll.saturating_sub(3);
        }
        KeyCode::PageDown => {
            app.chat_auto_scroll = false;
            app.chat_scroll = app.chat_scroll.saturating_add(15);
        }
        KeyCode::PageUp => {
            app.chat_auto_scroll = false;
            app.chat_scroll = app.chat_scroll.saturating_sub(15);
        }
        KeyCode::Char('G') | KeyCode::End => {
            app.chat_auto_scroll = true;
        }
        KeyCode::Char('g') | KeyCode::Home => {
            app.chat_auto_scroll = false;
            app.chat_scroll = 0;
        }
        KeyCode::Char('t') => app.toggle_all_thinking(),
        KeyCode::Char('o') => app.toggle_all_tools(),
        KeyCode::Char('i') | KeyCode::Enter => {
            app.focus = FocusPane::Composer;
        }
        _ => {}
    }
}

fn handle_inspector_key(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Char('1') => {
            app.inspector_tab = InspectorTab::Diffs;
            app.inspector_scroll = 0;
        }
        KeyCode::Char('2') => {
            app.inspector_tab = InspectorTab::Files;
            app.inspector_scroll = 0;
        }
        KeyCode::Char('3') => {
            app.inspector_tab = InspectorTab::Tools;
            app.inspector_scroll = 0;
        }
        KeyCode::Char('4') => {
            app.inspector_tab = InspectorTab::Terminal;
            app.ensure_terminal();
        }
        KeyCode::Down | KeyCode::Char('j') => match app.inspector_tab {
            InspectorTab::Files => {
                if !app.workspace_files.is_empty() {
                    app.selected_file = (app.selected_file + 1).min(app.workspace_files.len() - 1);
                    app.inspector_scroll = 0;
                    app.load_selected_file_preview();
                }
            }
            InspectorTab::Tools => {
                app.selected_tool = app.selected_tool.saturating_add(1);
                app.inspector_scroll = 0;
            }
            InspectorTab::Diffs => {
                app.inspector_scroll = app.inspector_scroll.saturating_add(3);
            }
            InspectorTab::Terminal => {}
        },
        KeyCode::Up | KeyCode::Char('k') => match app.inspector_tab {
            InspectorTab::Files => {
                app.selected_file = app.selected_file.saturating_sub(1);
                app.inspector_scroll = 0;
                app.load_selected_file_preview();
            }
            InspectorTab::Tools => {
                app.selected_tool = app.selected_tool.saturating_sub(1);
                app.inspector_scroll = 0;
            }
            InspectorTab::Diffs => {
                app.inspector_scroll = app.inspector_scroll.saturating_sub(3);
            }
            InspectorTab::Terminal => {}
        },
        KeyCode::Enter if app.inspector_tab == InspectorTab::Files => {
            if let Some(f) = app.workspace_files.get(app.selected_file).cloned() {
                app.focus = FocusPane::Composer;
                for ch in format!("@{f} ").chars() {
                    app.insert_char(ch);
                }
                app.toast(format!("Attached @{f}"));
            }
        }
        KeyCode::Char('b') if app.inspector_tab == InspectorTab::Files => {
            if let Some(f) = app.workspace_files.get(app.selected_file).cloned() {
                app.pending_actions
                    .push(PendingAction::RunExternal(ExternalTool::BatPreview(f)));
            }
        }
        KeyCode::Char('l') if app.inspector_tab == InspectorTab::Files => {
            if let Some(f) = app.workspace_files.get(app.selected_file).cloned() {
                app.pending_actions
                    .push(PendingAction::RunExternal(ExternalTool::Lume(f)));
            }
        }
        KeyCode::Char('e') if app.inspector_tab == InspectorTab::Files => {
            if let Some(f) = app.workspace_files.get(app.selected_file).cloned() {
                app.pending_actions
                    .push(PendingAction::RunExternal(ExternalTool::Editor(f)));
            }
        }
        KeyCode::Char('n') if app.inspector_tab == InspectorTab::Diffs => {
            if !app.git.files.is_empty() {
                app.selected_diff_file = (app.selected_diff_file + 1) % app.git.files.len();
                app.selected_diff_hunk = 0;
                app.inspector_scroll = 0;
            }
        }
        KeyCode::Char('p') if app.inspector_tab == InspectorTab::Diffs => {
            if !app.git.files.is_empty() {
                app.selected_diff_file = if app.selected_diff_file == 0 {
                    app.git.files.len() - 1
                } else {
                    app.selected_diff_file - 1
                };
                app.selected_diff_hunk = 0;
                app.inspector_scroll = 0;
            }
        }
        KeyCode::Char('[') if app.inspector_tab == InspectorTab::Diffs => {
            app.selected_diff_hunk = app.selected_diff_hunk.saturating_sub(1);
        }
        KeyCode::Char(']') if app.inspector_tab == InspectorTab::Diffs => {
            let max_h = app
                .git
                .files
                .get(app.selected_diff_file)
                .map(|f| f.diff_lines.iter().filter(|l| l.starts_with("@@")).count())
                .unwrap_or(0)
                .saturating_sub(1);
            if app.selected_diff_hunk < max_h {
                app.selected_diff_hunk += 1;
            }
        }
        KeyCode::Char('a') if app.inspector_tab == InspectorTab::Diffs => {
            app.stage_selected_hunk();
        }
        KeyCode::Char('x') if app.inspector_tab == InspectorTab::Diffs => {
            app.discard_selected_hunk();
        }
        KeyCode::Char('d') | KeyCode::Enter if app.inspector_tab == InspectorTab::Diffs => {
            let f = app
                .git
                .files
                .get(app.selected_diff_file)
                .map(|d| d.path.clone());
            app.pending_actions
                .push(PendingAction::RunExternal(ExternalTool::DeltaDiff(f)));
        }
        KeyCode::Char('e') if app.inspector_tab == InspectorTab::Diffs => {
            if let Some(f) = app.git.files.get(app.selected_diff_file) {
                app.pending_actions
                    .push(PendingAction::RunExternal(ExternalTool::Editor(
                        f.path.clone(),
                    )));
            }
        }
        KeyCode::Char('s') if app.inspector_tab == InspectorTab::Diffs => {
            app.toggle_stage_selected_diff();
        }
        KeyCode::Char('S') if app.inspector_tab == InspectorTab::Diffs => {
            app.stage_all_diffs();
        }
        KeyCode::Char('c') if app.inspector_tab == InspectorTab::Diffs => {
            app.open_diff_comment_modal();
        }
        KeyCode::Char('C') if app.inspector_tab == InspectorTab::Diffs => {
            app.open_git_commit_modal();
        }
        KeyCode::Char('r') if app.inspector_tab == InspectorTab::Diffs => {
            app.open_discard_diff_modal();
        }
        KeyCode::Left | KeyCode::Char('h') => {
            app.focus = FocusPane::Composer;
        }
        _ => {}
    }
}

fn snap_model_id(
    ids: &[(BackendKind, Vec<String>)],
    backend: BackendKind,
    model_idx: usize,
) -> String {
    ids.iter()
        .find(|(k, _)| *k == backend)
        .and_then(|(_, list)| list.get(model_idx))
        .cloned()
        .unwrap_or_default()
}

fn model_id_snapshot(app: &App) -> Vec<(BackendKind, Vec<String>)> {
    BackendKind::ALL
        .into_iter()
        .map(|k| {
            (
                k,
                app.models_for_backend(k)
                    .iter()
                    .map(|m| m.id.clone())
                    .collect(),
            )
        })
        .collect()
}

fn submit_new_agent_form(app: &mut App, form: app::NewAgentForm) {
    let caps = form.backend.capabilities();
    let backend_models = app.models_for_backend(form.backend);
    let model = backend_models.get(form.model_idx).cloned();
    let branch = form.branches.get(form.branch_idx).cloned();
    let model_id = model.as_ref().map(|m| m.id.as_str()).unwrap_or("");
    let think_levels = form.backend.thinking_levels_for(model_id);
    let thinking = think_levels
        .get(form.thinking_idx)
        .copied()
        .unwrap_or("")
        .to_string();
    let target_dir = external::expand_tilde(&form.folder);
    if target_dir.exists() && !external::is_dir_writable(&target_dir) {
        app.toast(format!(
            "⚠ Cannot start agent in read-only folder: {}",
            target_dir.display()
        ));
        return;
    }
    let fallback_model = if form.backend == BackendKind::Pi && !app.config.default_model.is_empty()
    {
        Some(app.config.default_model.clone())
    } else {
        None
    };
    app.modal = ActiveModal::None;
    app.pending_actions.push(PendingAction::StartNewAgent {
        backend: form.backend,
        cwd: target_dir,
        branch,
        use_worktree: !form.branches.is_empty(),
        model_id: model.map(|m| m.id).or(fallback_model),
        permission_policy: caps.clamp_permission(form.permission_policy),
        mode: caps.clamp_mode(form.mode),
        thinking,
    });
}

fn confirm_folder_browser(app: &mut App) {
    let mut chosen: Option<(String, app::NewAgentForm)> = None;
    if let ActiveModal::FolderBrowser(ref mut browser) = app.modal {
        if browser.current_writable {
            chosen = Some((
                browser.current_dir.display().to_string(),
                browser.return_form.clone(),
            ));
        } else {
            browser.warning =
                Some("⚠ Read-only folder — navigate into a writable subfolder".to_string());
        }
    }
    if let Some((folder, mut form)) = chosen {
        form.branches = external::list_git_branches(std::path::Path::new(&folder));
        form.branch_idx = 0;
        form.use_worktree = !form.branches.is_empty();
        form.folder = folder;
        app.modal = ActiveModal::NewAgent(form);
    }
}

fn activate_customization_selection(app: &mut App, cur_tab: CustomTab, idx: usize) {
    match cur_tab {
        CustomTab::Settings => {
            match idx {
                0 => {
                    app.config.theme = app.config.theme.next();
                    set_theme_preset(app.config.theme);
                    app.toast(format!("Theme: {}", app.config.theme.label()));
                }
                1 => {
                    app.config.show_sidebar = !app.config.show_sidebar;
                    app.show_sidebar = app.config.show_sidebar;
                }
                2 => {
                    app.config.show_inspector = !app.config.show_inspector;
                    app.show_inspector = app.config.show_inspector;
                }
                3 => {
                    app.config.auto_expand_thinking = !app.config.auto_expand_thinking;
                }
                4 => {
                    app.config.auto_expand_tools = !app.config.auto_expand_tools;
                }
                5 => {
                    app.config.permission_policy = app.config.permission_policy.next();
                    app.set_permission_policy(app.config.permission_policy);
                }
                6 => {
                    app.config.notify_on_complete = !app.config.notify_on_complete;
                }
                7 => {
                    app.modal = ActiveModal::EditConfigText {
                        field: "pi_extra_args".to_string(),
                        input: app.config.pi_extra_args.clone(),
                    };
                }
                _ => {}
            }
            app.config.save();
        }
        _ => {
            let path = match cur_tab {
                CustomTab::Rules => app.customizations.rules.get(idx),
                CustomTab::Mcp => app.customizations.mcp_servers.get(idx),
                CustomTab::Extensions => app.customizations.extensions.get(idx),
                CustomTab::Settings => None,
            }
            .and_then(|it| it.path.clone());
            if let Some(p) = path {
                app.modal = ActiveModal::None;
                app.pending_actions
                    .push(PendingAction::RunExternal(ExternalTool::Editor(
                        p.display().to_string(),
                    )));
            }
        }
    }
}

fn handle_modal_key(app: &mut App, key: KeyEvent) {
    if key.code == KeyCode::Esc {
        if let ActiveModal::Automations { ref mut adding, .. } = app.modal {
            if *adding {
                *adding = false;
                return;
            }
        }
        if let ActiveModal::FolderBrowser(browser) = &app.modal {
            let form = browser.return_form.clone();
            app.modal = ActiveModal::NewAgent(form);
            return;
        }
        if let ActiveModal::PermissionPrompt { request_id, .. } = &app.modal {
            app.pending_actions.push(PendingAction::RespondPermission {
                request_id: request_id.clone(),
                option_id: None,
            });
            app.modal = ActiveModal::None;
            app.toast("Denied tool permission");
            app.open_next_pending_permission_for_active();
            return;
        }
        app.modal = ActiveModal::None;
        return;
    }

    let active_backend = app.backend;
    let active_has_thinking = !app.active_thinking_levels().is_empty();
    let model_ids = if matches!(app.modal, ActiveModal::NewAgent(_)) {
        model_id_snapshot(app)
    } else {
        Vec::new()
    };
    match &mut app.modal {
        ActiveModal::NewAgent(form) => match key.code {
            KeyCode::Down => form.field = (form.field + 1) % app::NewAgentForm::FIELD_COUNT,
            KeyCode::Up => {
                form.field = if form.field == 0 {
                    app::NewAgentForm::FIELD_COUNT - 1
                } else {
                    form.field - 1
                };
            }
            KeyCode::F(3) => {
                let start = external::expand_tilde(&form.folder);
                let form_clone = form.clone();
                app.modal = ActiveModal::FolderBrowser(FolderBrowserState::open(start, form_clone));
            }
            KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let start = external::expand_tilde(&form.folder);
                let form_clone = form.clone();
                app.modal = ActiveModal::FolderBrowser(FolderBrowserState::open(start, form_clone));
            }
            KeyCode::Tab => {
                let start = external::expand_tilde(&form.folder);
                app.pending_actions.push(PendingAction::RunExternal(
                    ExternalTool::BrowseFolderFzf(start),
                ));
            }
            KeyCode::F(2) => {
                let start = external::expand_tilde(&form.folder);
                app.pending_actions.push(PendingAction::RunExternal(
                    ExternalTool::BrowseFolderYazi(start),
                ));
            }
            KeyCode::Left => match form.field {
                0 => {
                    form.backend =
                        cycle_available_backend(form.backend, &app.available_backends, false);
                    let models = app
                        .models_by_backend
                        .get(&form.backend)
                        .filter(|v| !v.is_empty())
                        .map(|v| v.as_slice())
                        .unwrap_or(if form.backend == app.backend {
                            app.models.as_slice()
                        } else {
                            &[]
                        });
                    form.sync_to_backend(models);
                }
                2 if !form.branches.is_empty() => {
                    form.branch_idx = if form.branch_idx == 0 {
                        form.branches.len() - 1
                    } else {
                        form.branch_idx - 1
                    };
                }
                // Field 3 (Worktree) is locked ON in git repos
                4 => {
                    let models = app
                        .models_by_backend
                        .get(&form.backend)
                        .filter(|v| !v.is_empty())
                        .map(|v| v.as_slice())
                        .unwrap_or(if form.backend == app.backend {
                            app.models.as_slice()
                        } else {
                            &[]
                        });
                    if !models.is_empty() {
                        form.model_idx = if form.model_idx == 0 {
                            models.len() - 1
                        } else {
                            form.model_idx - 1
                        };
                        form.clamp_thinking(models);
                    }
                }
                5 => {
                    if let Some(prev) = form
                        .backend
                        .capabilities()
                        .next_permission(form.permission_policy, false)
                    {
                        form.permission_policy = prev;
                    }
                }
                6 => {
                    form.mode = form.backend.capabilities().next_mode(form.mode, false);
                }
                7 => {
                    let backend = form.backend;
                    let idx = form.model_idx;
                    let id = snap_model_id(&model_ids, backend, idx);
                    let levels = backend.thinking_levels_for(&id);
                    if !levels.is_empty() {
                        form.thinking_idx = if form.thinking_idx == 0 {
                            levels.len() - 1
                        } else {
                            form.thinking_idx - 1
                        };
                    }
                }
                _ => {}
            },
            KeyCode::Right => match form.field {
                0 => {
                    form.backend =
                        cycle_available_backend(form.backend, &app.available_backends, true);
                    let models = app
                        .models_by_backend
                        .get(&form.backend)
                        .filter(|v| !v.is_empty())
                        .map(|v| v.as_slice())
                        .unwrap_or(if form.backend == app.backend {
                            app.models.as_slice()
                        } else {
                            &[]
                        });
                    form.sync_to_backend(models);
                }
                2 if !form.branches.is_empty() => {
                    form.branch_idx = (form.branch_idx + 1) % form.branches.len();
                }
                // Field 3 (Worktree) is locked ON in git repos
                4 => {
                    let models = app
                        .models_by_backend
                        .get(&form.backend)
                        .filter(|v| !v.is_empty())
                        .map(|v| v.as_slice())
                        .unwrap_or(if form.backend == app.backend {
                            app.models.as_slice()
                        } else {
                            &[]
                        });
                    if !models.is_empty() {
                        form.model_idx = (form.model_idx + 1) % models.len();
                        form.clamp_thinking(models);
                    }
                }
                5 => {
                    if let Some(next) = form
                        .backend
                        .capabilities()
                        .next_permission(form.permission_policy, true)
                    {
                        form.permission_policy = next;
                    }
                }
                6 => {
                    form.mode = form.backend.capabilities().next_mode(form.mode, true);
                }
                7 => {
                    let backend = form.backend;
                    let idx = form.model_idx;
                    let id = snap_model_id(&model_ids, backend, idx);
                    let levels = backend.thinking_levels_for(&id);
                    if !levels.is_empty() {
                        form.thinking_idx = (form.thinking_idx + 1) % levels.len();
                    }
                }
                _ => {}
            },
            KeyCode::Backspace if form.field == 1 => {
                form.folder.pop();
                let p = external::expand_tilde(&form.folder);
                if p.is_dir() {
                    form.branches = external::list_git_branches(&p);
                    form.branch_idx = 0;
                    form.use_worktree = !form.branches.is_empty();
                }
            }
            KeyCode::Char('u')
                if form.field == 1 && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                form.folder.clear();
            }
            KeyCode::Char(c)
                if form.field == 1
                    && !key.modifiers.intersects(
                        KeyModifiers::CONTROL
                            | KeyModifiers::ALT
                            | KeyModifiers::SUPER
                            | KeyModifiers::HYPER
                            | KeyModifiers::META,
                    )
                    && !c.is_control() =>
            {
                form.folder.push(c);
                let p = external::expand_tilde(&form.folder);
                if p.is_dir() {
                    form.branches = external::list_git_branches(&p);
                    form.branch_idx = 0;
                    form.use_worktree = !form.branches.is_empty();
                }
            }
            KeyCode::Enter => {
                let form_cloned = form.clone();
                submit_new_agent_form(app, form_cloned);
            }
            _ => {}
        },
        ActiveModal::FolderBrowser(browser) => match key.code {
            KeyCode::Down => {
                let len = browser.filtered_entries().len();
                if len > 0 {
                    browser.selected = (browser.selected + 1).min(len - 1);
                }
            }
            KeyCode::Up => {
                browser.selected = browser.selected.saturating_sub(1);
            }
            KeyCode::Right | KeyCode::Enter => {
                browser.enter_selected();
            }
            KeyCode::Left => {
                browser.go_up();
            }
            KeyCode::Backspace => {
                if !browser.filter.is_empty() {
                    browser.filter.pop();
                    browser.clamp_selection();
                } else {
                    browser.go_up();
                }
            }
            KeyCode::Char(' ') => {
                confirm_folder_browser(app);
            }
            KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                confirm_folder_browser(app);
            }
            KeyCode::Char('~') if browser.filter.is_empty() => {
                if let Some(home) = dirs::home_dir() {
                    browser.jump_to(home);
                }
            }
            KeyCode::Char('/') if browser.filter.is_empty() => {
                browser.jump_to(std::path::PathBuf::from("/"));
            }
            KeyCode::Char('.') if browser.filter.is_empty() => {
                browser.show_hidden = !browser.show_hidden;
                browser.reload(None);
            }
            KeyCode::Char(c)
                if !key.modifiers.intersects(
                    KeyModifiers::CONTROL
                        | KeyModifiers::ALT
                        | KeyModifiers::SUPER
                        | KeyModifiers::HYPER
                        | KeyModifiers::META,
                ) && !c.is_control() =>
            {
                browser.filter.push(c);
                browser.selected = 0;
                browser.scroll = 0;
            }
            _ => {}
        },
        ActiveModal::ModelPicker { selected } => {
            let models = app
                .models_by_backend
                .get(&app.backend)
                .filter(|v| !v.is_empty())
                .cloned()
                .unwrap_or_else(|| app.models.clone());
            let len = models.len();
            if len == 0 {
                return;
            }
            match key.code {
                KeyCode::Down | KeyCode::Char('j') => *selected = (*selected + 1) % len,
                KeyCode::Up | KeyCode::Char('k') => {
                    *selected = if *selected == 0 {
                        len - 1
                    } else {
                        *selected - 1
                    };
                }
                KeyCode::Enter => {
                    if let Some(m) = models.get(*selected).cloned() {
                        app.apply_model_choice(m);
                    }
                    app.modal = ActiveModal::None;
                }
                _ => {}
            }
        }
        ActiveModal::CommandPalette { query, selected } => {
            let q = query.to_lowercase();
            let entries: Vec<_> =
                App::palette_entries_with_thinking(active_backend, active_has_thinking)
                    .into_iter()
                    .filter(|(_, label, _)| q.is_empty() || label.to_lowercase().contains(&q))
                    .collect();
            let len = entries.len();
            if len > 0 && *selected >= len {
                *selected = len - 1;
            }
            match key.code {
                KeyCode::Down => {
                    if len > 0 {
                        *selected = (*selected + 1) % len;
                    }
                }
                KeyCode::Up => {
                    if len > 0 {
                        *selected = if *selected == 0 {
                            len - 1
                        } else {
                            *selected - 1
                        };
                    }
                }
                KeyCode::Backspace => {
                    query.pop();
                    *selected = 0;
                }
                KeyCode::Char(c)
                    if !key.modifiers.intersects(
                        KeyModifiers::CONTROL
                            | KeyModifiers::ALT
                            | KeyModifiers::SUPER
                            | KeyModifiers::HYPER
                            | KeyModifiers::META,
                    ) && !c.is_control() =>
                {
                    query.push(c);
                    *selected = 0;
                }
                KeyCode::Enter => {
                    if let Some((id, _, _)) = entries.get(*selected) {
                        let id = *id;
                        app.execute_palette_action(id);
                    }
                }
                _ => {}
            }
        }
        ActiveModal::Customizations { tab, selected } => match key.code {
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                *tab = tab.next();
                *selected = 0;
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                *tab = tab.prev();
                *selected = 0;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let len = match tab {
                    CustomTab::Rules => app.customizations.rules.len(),
                    CustomTab::Mcp => app.customizations.mcp_servers.len(),
                    CustomTab::Extensions => app.customizations.extensions.len(),
                    CustomTab::Settings => ui::modals::SETTINGS_ROW_COUNT,
                };
                if len > 0 {
                    *selected = (*selected + 1) % len;
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                let len = match tab {
                    CustomTab::Rules => app.customizations.rules.len(),
                    CustomTab::Mcp => app.customizations.mcp_servers.len(),
                    CustomTab::Extensions => app.customizations.extensions.len(),
                    CustomTab::Settings => ui::modals::SETTINGS_ROW_COUNT,
                };
                if len > 0 {
                    *selected = if *selected == 0 {
                        len - 1
                    } else {
                        *selected - 1
                    };
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Char('e') => {
                let cur_tab = *tab;
                let idx = *selected;
                activate_customization_selection(app, cur_tab, idx);
            }
            _ => {}
        },
        ActiveModal::DiffComment {
            file,
            diff_line,
            input,
        } => match key.code {
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                input.clear();
            }
            KeyCode::Char(c)
                if !key.modifiers.intersects(
                    KeyModifiers::CONTROL
                        | KeyModifiers::ALT
                        | KeyModifiers::SUPER
                        | KeyModifiers::HYPER
                        | KeyModifiers::META,
                ) && !c.is_control() =>
            {
                input.push(c);
            }
            KeyCode::Enter => {
                let f = file.clone();
                let dl = diff_line.clone();
                let text = input.clone();
                app.submit_diff_comment(&f, dl.as_deref(), &text);
            }
            _ => {}
        },
        ActiveModal::GitCommit { message, .. } => match key.code {
            KeyCode::Backspace => {
                message.pop();
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                message.clear();
            }
            KeyCode::Char(c)
                if !key.modifiers.intersects(
                    KeyModifiers::CONTROL
                        | KeyModifiers::ALT
                        | KeyModifiers::SUPER
                        | KeyModifiers::HYPER
                        | KeyModifiers::META,
                ) && !c.is_control() =>
            {
                message.push(c);
            }
            KeyCode::Enter => {
                let msg = message.clone();
                app.submit_git_commit(&msg);
            }
            _ => {}
        },
        ActiveModal::ConfirmDiscard { file, is_untracked } => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                let f = file.clone();
                let u = *is_untracked;
                app.confirm_discard_diff(&f, u);
            }
            KeyCode::Char('n') | KeyCode::Char('N') => {
                app.modal = ActiveModal::None;
            }
            _ => {}
        },
        ActiveModal::PermissionPrompt {
            request_id,
            allow_option_id,
            ..
        } => match key.code {
            KeyCode::Char('a') | KeyCode::Enter => {
                let req = request_id.clone();
                let opt = allow_option_id.clone();
                app.modal = ActiveModal::None;
                app.pending_actions.push(PendingAction::RespondPermission {
                    request_id: req,
                    option_id: Some(opt),
                });
                app.toast("Allowed tool call");
                app.open_next_pending_permission_for_active();
            }
            KeyCode::Char('A') => {
                let req = request_id.clone();
                let opt = allow_option_id.clone();
                app.modal = ActiveModal::None;
                app.set_permission_policy(config::PermissionPolicy::FullAuto);
                app.pending_actions.push(PendingAction::RespondPermission {
                    request_id: req,
                    option_id: Some(opt),
                });
                app.open_next_pending_permission_for_active();
            }
            KeyCode::Char('d') | KeyCode::Char('n') => {
                let req = request_id.clone();
                app.modal = ActiveModal::None;
                app.pending_actions.push(PendingAction::RespondPermission {
                    request_id: req,
                    option_id: None,
                });
                app.toast("Denied tool permission");
                app.open_next_pending_permission_for_active();
            }
            _ => {}
        },
        ActiveModal::Automations {
            selected,
            input,
            adding,
        } => {
            if *adding {
                match key.code {
                    KeyCode::Backspace => {
                        input.pop();
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        input.clear();
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.intersects(
                            KeyModifiers::CONTROL
                                | KeyModifiers::ALT
                                | KeyModifiers::SUPER
                                | KeyModifiers::HYPER
                                | KeyModifiers::META,
                        ) && !c.is_control() =>
                    {
                        input.push(c);
                    }
                    KeyCode::Enter => {
                        let spec = input.clone();
                        input.clear();
                        *adding = false;
                        if !spec.trim().is_empty() {
                            app.handle_schedule_command(&spec);
                        }
                    }
                    _ => {}
                }
            } else {
                let len = app.scheduler.len();
                match key.code {
                    KeyCode::Char('a') | KeyCode::Char('n') | KeyCode::Char('+') => {
                        *adding = true;
                        input.clear();
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if len > 0 {
                            *selected = (*selected + 1) % len;
                        }
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        if len > 0 {
                            *selected = if *selected == 0 {
                                len - 1
                            } else {
                                *selected - 1
                            };
                        }
                    }
                    KeyCode::Char('d') | KeyCode::Char('x') | KeyCode::Delete => {
                        if let Some(id) = app.scheduler.tasks().get(*selected).map(|t| t.id) {
                            app.scheduler.cancel(id);
                            if *selected > 0 && *selected >= app.scheduler.len() {
                                *selected = app.scheduler.len().saturating_sub(1);
                            }
                            app.toast(format!("Cancelled automation #{id}"));
                        }
                    }
                    _ => {}
                }
            }
        }
        ActiveModal::ConversationMenu {
            target, selected, ..
        } => match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                *selected = (*selected + 1) % 2;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                *selected = if *selected == 0 { 1 } else { 0 };
            }
            KeyCode::Char('r') => {
                let t = target.clone();
                app.open_rename_conversation(t);
            }
            KeyCode::Char('a') => {
                let t = target.clone();
                app.modal = ActiveModal::None;
                app.archive_conversation(t);
            }
            KeyCode::Enter => {
                let t = target.clone();
                if *selected == 0 {
                    app.open_rename_conversation(t);
                } else {
                    app.modal = ActiveModal::None;
                    app.archive_conversation(t);
                }
            }
            _ => {}
        },
        ActiveModal::RenameConversation { target, input } => match key.code {
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                input.clear();
            }
            KeyCode::Char(c)
                if !key.modifiers.intersects(
                    KeyModifiers::CONTROL
                        | KeyModifiers::ALT
                        | KeyModifiers::SUPER
                        | KeyModifiers::HYPER
                        | KeyModifiers::META,
                ) && !c.is_control() =>
            {
                input.push(c);
            }
            KeyCode::Enter => {
                let t = target.clone();
                let new_title = input.clone();
                app.modal = ActiveModal::None;
                app.rename_conversation(t, &new_title);
            }
            _ => {}
        },
        ActiveModal::EditConfigText { field, input } => match key.code {
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                input.clear();
            }
            KeyCode::Char(c)
                if !key.modifiers.intersects(
                    KeyModifiers::CONTROL
                        | KeyModifiers::ALT
                        | KeyModifiers::SUPER
                        | KeyModifiers::HYPER
                        | KeyModifiers::META,
                ) && !c.is_control() =>
            {
                input.push(c);
            }
            KeyCode::Enter => {
                let (field, value) = (field.clone(), input.clone());
                app.set_config_text(&field, value.clone());
                app.config.save();
                app.modal = ActiveModal::None;
                app.toast(format!("Saved: {field} = {value}"));
            }
            _ => {}
        },
        ActiveModal::Checkpoints { selected } => {
            let len = app.checkpoints.len();
            match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    if len > 0 {
                        *selected = (*selected + 1) % len;
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if len > 0 {
                        *selected = if *selected == 0 {
                            len - 1
                        } else {
                            *selected - 1
                        };
                    }
                }
                KeyCode::Enter => {
                    if len > 0 {
                        let idx = (*selected).min(len - 1);
                        app.pending_actions
                            .push(PendingAction::RewindCheckpoint(idx));
                    }
                }
                _ => {}
            }
        }
        ActiveModal::Help => {
            if matches!(key.code, KeyCode::Enter | KeyCode::Char('q')) {
                app.modal = ActiveModal::None;
            }
        }
        ActiveModal::None => {}
    }
}

fn contains(r: Rect, x: u16, y: u16) -> bool {
    r.width > 0 && r.height > 0 && x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

fn handle_mouse(app: &mut App, mouse: MouseEvent, term_w: u16, term_h: u16) {
    let (x, y) = (mouse.column, mouse.row);
    let model_ids = if matches!(app.modal, ActiveModal::NewAgent(_)) {
        model_id_snapshot(app)
    } else {
        Vec::new()
    };

    match mouse.kind {
        MouseEventKind::Moved => {
            app.hover_pos = Some((x, y));
            // Some terminals report a held-button drag as motion instead of Drag.
            if app.dragging == DragTarget::ChatText {
                if let Some((ax, ay, _, _)) = app.chat_select {
                    app.chat_select = Some((ax, ay, x, y));
                }
            }
            if app.dragging == DragTarget::ComposerText {
                if let Some((ax, ay, _, _)) = app.composer_select {
                    app.composer_select = Some((ax, ay, x, y));
                }
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if app.modal != ActiveModal::None {
                if matches!(app.modal, ActiveModal::PermissionPrompt { .. }) {
                    // Never silently dismiss a pending ACP permission prompt on click (would deadlock ACP!)
                    return;
                }
                if let ActiveModal::CommandPalette { ref query, .. } = app.modal {
                    if contains(app.hits.modal_rect, x, y) {
                        if let Some(&(_, idx)) =
                            app.hits.palette_rows.iter().find(|(ry, _)| *ry == y)
                        {
                            let q = query.to_lowercase();
                            let entries: Vec<_> = app
                                .palette_entries()
                                .into_iter()
                                .filter(|(_, label, _)| {
                                    q.is_empty() || label.to_lowercase().contains(&q)
                                })
                                .collect();
                            if let Some((id, _, _)) = entries.get(idx) {
                                let id = *id;
                                app.execute_palette_action(id);
                            }
                        }
                        return;
                    }
                }
                if matches!(app.modal, ActiveModal::ModelPicker { .. })
                    && contains(app.hits.modal_rect, x, y)
                {
                    if let Some(&(_, idx)) = app.hits.model_rows.iter().find(|(ry, _)| *ry == y) {
                        let models = app.models_for_backend(app.backend).to_vec();
                        if let Some(m) = models.get(idx).cloned() {
                            app.apply_model_choice(m);
                        }
                        app.modal = ActiveModal::None;
                    }
                    return;
                }
                if matches!(app.modal, ActiveModal::Checkpoints { .. })
                    && contains(app.hits.modal_rect, x, y)
                {
                    if let Some(&(_, idx)) =
                        app.hits.checkpoint_rows.iter().find(|(ry, _)| *ry == y)
                    {
                        app.pending_actions
                            .push(PendingAction::RewindCheckpoint(idx));
                    }
                    return;
                }
                if let ActiveModal::FolderBrowser(ref mut browser) = app.modal {
                    if contains(app.hits.folder_browser_cancel_btn, x, y) {
                        let form = browser.return_form.clone();
                        app.modal = ActiveModal::NewAgent(form);
                        return;
                    }
                    if contains(app.hits.folder_browser_select_btn, x, y) {
                        confirm_folder_browser(app);
                        return;
                    }
                    if contains(app.hits.folder_browser_up_btn, x, y) {
                        browser.go_up();
                        return;
                    }
                    if contains(app.hits.folder_browser_hidden_btn, x, y) {
                        browser.show_hidden = !browser.show_hidden;
                        browser.reload(None);
                        return;
                    }
                    if let Some((_, target)) = app
                        .hits
                        .folder_browser_jumps
                        .iter()
                        .find(|(rect, _)| contains(*rect, x, y))
                        .cloned()
                    {
                        browser.jump_to(target);
                        return;
                    }
                    if let Some(&(_, idx)) =
                        app.hits.folder_browser_rows.iter().find(|(ry, _)| *ry == y)
                    {
                        if browser.selected == idx {
                            browser.enter_selected();
                        } else {
                            browser.selected = idx;
                        }
                        return;
                    }
                    return;
                }
                // Interactive mouse clicks inside the New Agent modal!
                if let ActiveModal::NewAgent(ref mut form) = app.modal {
                    if contains(app.hits.new_agent_browse_builtin, x, y) {
                        let start = external::expand_tilde(&form.folder);
                        let form_clone = form.clone();
                        app.modal =
                            ActiveModal::FolderBrowser(FolderBrowserState::open(start, form_clone));
                        return;
                    }
                    if contains(app.hits.new_agent_browse_fzf, x, y) {
                        let start = external::expand_tilde(&form.folder);
                        app.pending_actions.push(PendingAction::RunExternal(
                            ExternalTool::BrowseFolderFzf(start),
                        ));
                        return;
                    }
                    if contains(app.hits.new_agent_browse_yazi, x, y) {
                        let start = external::expand_tilde(&form.folder);
                        app.pending_actions.push(PendingAction::RunExternal(
                            ExternalTool::BrowseFolderYazi(start),
                        ));
                        return;
                    }
                    if contains(app.hits.new_agent_start_btn, x, y) {
                        let form_cloned = form.clone();
                        submit_new_agent_form(app, form_cloned);
                        return;
                    }
                    if let Some(&(_, field_idx)) = app
                        .hits
                        .new_agent_field_rows
                        .iter()
                        .find(|(ry, _)| *ry == y)
                    {
                        form.field = field_idx;
                        match field_idx {
                            0 => {
                                form.backend = cycle_available_backend(
                                    form.backend,
                                    &app.available_backends,
                                    true,
                                );
                                let models = app
                                    .models_by_backend
                                    .get(&form.backend)
                                    .filter(|v| !v.is_empty())
                                    .map(|v| v.as_slice())
                                    .unwrap_or(if form.backend == app.backend {
                                        app.models.as_slice()
                                    } else {
                                        &[]
                                    });
                                form.sync_to_backend(models);
                            }
                            2 if !form.branches.is_empty() => {
                                form.branch_idx = (form.branch_idx + 1) % form.branches.len();
                            }
                            // Field 3 (Worktree) is locked ON in git repos
                            4 => {
                                let models = app
                                    .models_by_backend
                                    .get(&form.backend)
                                    .filter(|v| !v.is_empty())
                                    .map(|v| v.as_slice())
                                    .unwrap_or(if form.backend == app.backend {
                                        app.models.as_slice()
                                    } else {
                                        &[]
                                    });
                                if !models.is_empty() {
                                    form.model_idx = (form.model_idx + 1) % models.len();
                                    form.clamp_thinking(models);
                                }
                            }
                            5 => {
                                if let Some(next) = form
                                    .backend
                                    .capabilities()
                                    .next_permission(form.permission_policy, true)
                                {
                                    form.permission_policy = next;
                                }
                            }
                            6 => {
                                form.mode = form.backend.capabilities().next_mode(form.mode, true);
                            }
                            7 => {
                                let backend = form.backend;
                                let idx = form.model_idx;
                                let id = snap_model_id(&model_ids, backend, idx);
                                let levels = backend.thinking_levels_for(&id);
                                if !levels.is_empty() {
                                    form.thinking_idx = (form.thinking_idx + 1) % levels.len();
                                }
                            }
                            _ => {}
                        }
                        return;
                    }
                    if contains(app.hits.modal_rect, x, y) {
                        return;
                    }
                }
                if let ActiveModal::Automations {
                    ref mut selected,
                    ref mut input,
                    ref mut adding,
                } = app.modal
                {
                    if contains(app.hits.automations_add_btn, x, y) {
                        *adding = true;
                        input.clear();
                        return;
                    }
                    if let Some(&(_, task_id)) = app
                        .hits
                        .automations_del_btns
                        .iter()
                        .find(|(r, _)| contains(*r, x, y))
                    {
                        app.scheduler.cancel(task_id);
                        if *selected > 0 && *selected >= app.scheduler.len() {
                            *selected = app.scheduler.len().saturating_sub(1);
                        }
                        app.toast(format!("Cancelled automation #{task_id}"));
                        return;
                    }
                    if let Some(&(_, row_idx)) =
                        app.hits.automations_rows.iter().find(|(ry, _)| *ry == y)
                    {
                        *selected = row_idx;
                        *adding = false;
                        return;
                    }
                    if contains(app.hits.modal_rect, x, y) {
                        return;
                    }
                }
                if let ActiveModal::ConversationMenu { ref target, .. } = app.modal {
                    if let Some(&(_, opt_idx)) =
                        app.hits.conv_menu_rows.iter().find(|(ry, _)| *ry == y)
                    {
                        let t = target.clone();
                        if opt_idx == 0 {
                            app.open_rename_conversation(t);
                        } else {
                            app.modal = ActiveModal::None;
                            app.archive_conversation(t);
                        }
                        return;
                    }
                    if contains(app.hits.modal_rect, x, y) {
                        return;
                    }
                }
                if let ActiveModal::Customizations {
                    ref mut tab,
                    ref mut selected,
                } = app.modal
                {
                    if let Some(&(_, clicked_tab)) = app
                        .hits
                        .custom_tabs
                        .iter()
                        .find(|(r, _)| contains(*r, x, y))
                    {
                        *tab = clicked_tab;
                        *selected = 0;
                        return;
                    }
                    if let Some(&(_, row_idx)) =
                        app.hits.custom_rows.iter().find(|(ry, _)| *ry == y)
                    {
                        let cur_tab = *tab;
                        *selected = row_idx;
                        activate_customization_selection(app, cur_tab, row_idx);
                        return;
                    }
                    if contains(app.hits.modal_rect, x, y) {
                        return;
                    }
                }
                if matches!(
                    app.modal,
                    ActiveModal::RenameConversation { .. }
                        | ActiveModal::EditConfigText { .. }
                        | ActiveModal::DiffComment { .. }
                        | ActiveModal::GitCommit { .. }
                        | ActiveModal::ConfirmDiscard { .. }
                ) && contains(app.hits.modal_rect, x, y)
                {
                    return;
                }
                app.modal = ActiveModal::None;
                return;
            }

            // Completion popup click (slash commands / @file mentions)
            if !app.completion_items.is_empty() && contains(app.hits.completion_rect, x, y) {
                if let Some(&(_, idx)) = app.hits.completion_rows.iter().find(|(ry, _)| *ry == y) {
                    app.completion_selected = idx;
                    app.accept_completion();
                }
                return;
            }

            // Top bar action buttons
            if contains(app.hits.attention_pill, x, y) {
                app.jump_to_next_attention();
                return;
            }
            if contains(app.hits.perm_badge_btn, x, y) {
                app.cycle_permission_policy();
                return;
            }
            if contains(app.hits.mouse_toggle_btn, x, y) {
                app.pending_actions.push(PendingAction::ToggleMouseCapture);
                return;
            }
            if contains(app.hits.customize_btn, x, y) {
                app.open_customizations();
                return;
            }
            if contains(app.hits.help_btn, x, y) {
                app.modal = ActiveModal::Help;
                return;
            }

            // Check drag-resize on vertical & horizontal pane borders
            if let Some(lx) = app.hits.left_divider_x {
                if x.abs_diff(lx) <= 1 && y >= app.hits.sidebar_rect.y {
                    app.dragging = DragTarget::LeftDivider;
                    return;
                }
            }
            if let Some(rx) = app.hits.right_divider_x {
                if x.abs_diff(rx) <= 1 && y >= app.hits.inspector_rect.y {
                    app.dragging = DragTarget::RightDivider;
                    return;
                }
            }
            if let Some(cy) = app.hits.center_divider_y {
                if y == cy
                    && x >= app.hits.chat_rect.x
                    && x < app.hits.chat_rect.x + app.hits.chat_rect.width
                {
                    app.dragging = DragTarget::CenterDivider;
                    return;
                }
            }
            if let Some(iy) = app.hits.inspector_divider_y {
                if y == iy
                    && x >= app.hits.inspector_rect.x
                    && x < app.hits.inspector_rect.x + app.hits.inspector_rect.width
                {
                    app.dragging = DragTarget::InspectorDivider;
                    return;
                }
            }

            // Composer toolbar pills (and the top-bar agent badge, same hit rect)
            if contains(app.hits.backend_pill, x, y) || contains(app.hits.backend_badge, x, y) {
                app.cycle_backend();
                return;
            }
            if contains(app.hits.mode_pill, x, y) {
                app.cycle_mode();
                return;
            }
            if contains(app.hits.model_pill, x, y) {
                app.open_model_picker();
                return;
            }
            if contains(app.hits.thinking_pill, x, y) {
                app.cycle_thinking();
                return;
            }
            if contains(app.hits.send_pill, x, y) {
                if app.is_streaming {
                    app.pending_actions.push(PendingAction::Abort);
                    app.toast("Stopping agent…");
                } else {
                    app.submit_composer();
                }
                return;
            }

            // Inspector tabs & yazi button
            if contains(app.hits.tab_diffs, x, y) {
                app.focus = FocusPane::Inspector;
                app.inspector_tab = InspectorTab::Diffs;
                app.inspector_scroll = 0;
                return;
            }
            if contains(app.hits.tab_files, x, y) {
                app.focus = FocusPane::Inspector;
                app.inspector_tab = InspectorTab::Files;
                app.inspector_scroll = 0;
                return;
            }
            if contains(app.hits.tab_tools, x, y) {
                app.focus = FocusPane::Inspector;
                app.inspector_tab = InspectorTab::Tools;
                app.inspector_scroll = 0;
                return;
            }
            if contains(app.hits.tab_terminal, x, y) {
                app.focus = FocusPane::Inspector;
                app.inspector_tab = InspectorTab::Terminal;
                app.ensure_terminal();
                return;
            }
            if contains(app.hits.yazi_btn, x, y) {
                app.pending_actions
                    .push(PendingAction::RunExternal(ExternalTool::Yazi));
                return;
            }

            // Sidebar project [+], conversation [⊟]/[⋮], remove [×], or row click
            if contains(app.hits.sidebar_rect, x, y) {
                app.focus = FocusPane::Sidebar;
                if let Some(&(_, gidx)) = app
                    .hits
                    .sidebar_project_add_btns
                    .iter()
                    .find(|(r, _)| contains(*r, x, y))
                {
                    if let Some(g) = app.workspaces.get(gidx) {
                        let cwd = g.cwd.clone();
                        app.open_new_agent_modal_in(Some(cwd));
                    }
                    return;
                }
                if let Some((_, target)) = app
                    .hits
                    .sidebar_archive_btns
                    .iter()
                    .find(|(r, _)| contains(*r, x, y))
                    .cloned()
                {
                    app.archive_conversation(target);
                    return;
                }
                if let Some((_, target)) = app
                    .hits
                    .sidebar_menu_btns
                    .iter()
                    .find(|(r, _)| contains(*r, x, y))
                    .cloned()
                {
                    app.open_conversation_menu(target);
                    return;
                }
                if let Some(&(_, gidx)) = app
                    .hits
                    .sidebar_remove_btns
                    .iter()
                    .find(|(r, _)| contains(*r, x, y))
                {
                    app.remove_workspace(gidx);
                    return;
                }
                if let Some((_, row)) = app
                    .hits
                    .sidebar_rows
                    .iter()
                    .find(|(ry, _)| *ry == y)
                    .cloned()
                {
                    app.activate_sidebar_row(row);
                }
                return;
            }

            // Chat timeline clicks ([Copy] button, toggle cards, or drag-to-select text)
            if contains(app.hits.chat_rect, x, y) {
                app.focus = FocusPane::Chat;
                if let Some(&(_, item_idx)) = app
                    .hits
                    .chat_copy_btns
                    .iter()
                    .find(|(r, _)| contains(*r, x, y))
                {
                    if let Some(ChatItem::Assistant { text, .. }) = app.items.get(item_idx) {
                        app.pending_actions
                            .push(PendingAction::CopyText(text.clone()));
                    }
                    return;
                }
                app.dragging = DragTarget::ChatText;
                app.chat_select = Some((x, y, x, y));
                if let Some(&(_, item_idx, is_thinking)) =
                    app.hits.chat_toggles.iter().find(|(ry, _, _)| *ry == y)
                {
                    if let Some(item) = app.items.get_mut(item_idx) {
                        match item {
                            ChatItem::Assistant {
                                thinking_expanded, ..
                            } if is_thinking => {
                                *thinking_expanded = !*thinking_expanded;
                            }
                            ChatItem::ToolCall { expanded, .. } if !is_thinking => {
                                *expanded = !*expanded;
                            }
                            _ => {}
                        }
                    }
                }
                return;
            }

            if contains(app.hits.composer_editor, x, y) {
                app.focus = FocusPane::Composer;
                app.dragging = DragTarget::ComposerText;
                app.composer_select = Some((x, y, x, y));
                return;
            }
            if contains(app.hits.composer_rect, x, y) {
                app.focus = FocusPane::Composer;
                return;
            }

            if contains(app.hits.inspector_rect, x, y) {
                app.focus = FocusPane::Inspector;
                if let Some(&(_, fidx)) = app.hits.diff_file_rows.iter().find(|(ry, _)| *ry == y) {
                    app.selected_diff_file = fidx;
                    app.selected_diff_hunk = 0;
                    app.inspector_scroll = 0;
                } else if let Some(&(_, fidx)) = app.hits.file_rows.iter().find(|(ry, _)| *ry == y)
                {
                    app.selected_file = fidx;
                    app.inspector_scroll = 0;
                    app.load_selected_file_preview();
                } else if let Some(&(_, tidx)) = app.hits.tool_rows.iter().find(|(ry, _)| *ry == y)
                {
                    app.selected_tool = tidx;
                    app.inspector_scroll = 0;
                }
            }
        }
        MouseEventKind::Drag(MouseButton::Left) => match app.dragging {
            DragTarget::LeftDivider => {
                let max_left = ((u32::from(term_w) * 55) / 100) as u16;
                app.sidebar_width = x.clamp(18, max_left.max(18));
            }
            DragTarget::RightDivider => {
                let max_right = ((u32::from(term_w) * 75) / 100) as u16;
                app.inspector_width = term_w.saturating_sub(x).clamp(24, max_right.max(24));
            }
            DragTarget::CenterDivider => {
                // Distance from bottom bar (term_h - 1) up to mouse y
                let desired = term_h.saturating_sub(1).saturating_sub(y);
                app.composer_height = desired.clamp(5, term_h.saturating_sub(10).max(6));
            }
            DragTarget::InspectorDivider => {
                let top = app.hits.inspector_rect.y + 3;
                let desired = y.saturating_sub(top);
                app.inspector_list_height = desired.clamp(3, term_h.saturating_sub(10).max(4));
            }
            DragTarget::ChatText => {
                if let Some((ax, ay, _, _)) = app.chat_select {
                    app.chat_select = Some((ax, ay, x, y));
                }
            }
            DragTarget::ComposerText => {
                if let Some((ax, ay, _, _)) = app.composer_select {
                    app.composer_select = Some((ax, ay, x, y));
                }
            }
            DragTarget::None => {}
        },
        MouseEventKind::Up(MouseButton::Left) => {
            if app.dragging == DragTarget::ChatText {
                // Release is the end of the selection even when no Drag events arrived.
                if let Some((ax, ay, _, _)) = app.chat_select {
                    app.chat_select = Some((ax, ay, x, y));
                }
                app.copy_chat_selection();
            }
            if app.dragging == DragTarget::ComposerText {
                if let Some((ax, ay, _, _)) = app.composer_select {
                    app.composer_select = Some((ax, ay, x, y));
                }
                app.copy_composer_selection();
            }
            app.dragging = DragTarget::None;
        }
        MouseEventKind::Down(MouseButton::Right) | MouseEventKind::Down(MouseButton::Middle) => {
            if contains(app.hits.composer_rect, x, y) && app.modal == ActiveModal::None {
                app.paste_clipboard();
            }
        }
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            if mouse
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            if app.modal != ActiveModal::None {
                return;
            }
            let grow = matches!(mouse.kind, MouseEventKind::ScrollUp);
            let step: i16 = if grow { 4 } else { -4 };
            let vstep: i16 = if grow { 2 } else { -2 };
            if contains(app.hits.inspector_rect, x, y) {
                let max_w = ((term_w * 75) / 100).max(24) as i16;
                app.inspector_width = (app.inspector_width as i16 + step).clamp(24, max_w) as u16;
            } else if contains(app.hits.sidebar_rect, x, y) {
                let max_w = ((term_w * 55) / 100).max(18) as i16;
                app.sidebar_width = (app.sidebar_width as i16 + step).clamp(18, max_w) as u16;
            } else if contains(app.hits.composer_rect, x, y) {
                let max_h = term_h.saturating_sub(10).max(6) as i16;
                app.composer_height = (app.composer_height as i16 + vstep).clamp(5, max_h) as u16;
            } else if contains(app.hits.chat_rect, x, y) {
                let side_delta: i16 = if grow { -3 } else { 3 };
                if app.show_inspector {
                    let max_w = ((term_w * 75) / 100).max(24) as i16;
                    app.inspector_width =
                        (app.inspector_width as i16 + side_delta).clamp(24, max_w) as u16;
                }
                if app.show_sidebar {
                    let max_w = ((term_w * 55) / 100).max(18) as i16;
                    app.sidebar_width =
                        (app.sidebar_width as i16 + side_delta).clamp(18, max_w) as u16;
                }
            }
        }
        MouseEventKind::ScrollUp => {
            if let ActiveModal::CommandPalette { selected, .. } = &mut app.modal {
                *selected = selected.saturating_sub(1);
                return;
            }
            if matches!(app.modal, ActiveModal::ModelPicker { .. }) {
                let len = app.models_for_backend(app.backend).len();
                if let ActiveModal::ModelPicker { selected } = &mut app.modal {
                    if len > 0 {
                        *selected = selected.saturating_sub(1);
                    }
                }
                return;
            }
            if let ActiveModal::FolderBrowser(ref mut browser) = app.modal {
                browser.selected = browser.selected.saturating_sub(2);
                return;
            }
            if app.modal != ActiveModal::None {
                return;
            }
            if contains(app.hits.sidebar_rect, x, y) {
                app.sidebar_scroll = app.sidebar_scroll.saturating_sub(2);
            } else if contains(app.hits.inspector_rect, x, y) {
                app.inspector_scroll = app.inspector_scroll.saturating_sub(3);
            } else if contains(app.hits.chat_rect, x, y) {
                app.chat_auto_scroll = false;
                app.chat_scroll = app.chat_scroll.saturating_sub(4);
            }
        }
        MouseEventKind::ScrollDown => {
            if matches!(app.modal, ActiveModal::CommandPalette { .. }) {
                let q = match &app.modal {
                    ActiveModal::CommandPalette { query, .. } => query.to_lowercase(),
                    _ => String::new(),
                };
                let len = app
                    .palette_entries()
                    .into_iter()
                    .filter(|(_, label, _)| q.is_empty() || label.to_lowercase().contains(&q))
                    .count();
                if let ActiveModal::CommandPalette { selected, .. } = &mut app.modal {
                    if len > 0 {
                        *selected = (*selected + 1).min(len - 1);
                    }
                }
                return;
            }
            if matches!(app.modal, ActiveModal::ModelPicker { .. }) {
                let len = app.models_for_backend(app.backend).len();
                if let ActiveModal::ModelPicker { selected } = &mut app.modal {
                    if len > 0 {
                        *selected = (*selected + 1).min(len - 1);
                    }
                }
                return;
            }
            if let ActiveModal::FolderBrowser(ref mut browser) = app.modal {
                let len = browser.filtered_entries().len();
                if len > 0 {
                    browser.selected = (browser.selected + 2).min(len - 1);
                }
                return;
            }
            if app.modal != ActiveModal::None {
                return;
            }
            if contains(app.hits.sidebar_rect, x, y) {
                app.sidebar_scroll = app.sidebar_scroll.saturating_add(2);
            } else if contains(app.hits.inspector_rect, x, y) {
                app.inspector_scroll = app.inspector_scroll.saturating_add(3);
            } else if contains(app.hits.chat_rect, x, y) {
                app.chat_scroll = app.chat_scroll.saturating_add(4);
                let view_h = app.hits.chat_rect.height.saturating_sub(2) as usize;
                if app.chat_scroll + view_h >= app.chat_total_lines {
                    app.chat_auto_scroll = true;
                }
            }
        }
        _ => {}
    }
}
