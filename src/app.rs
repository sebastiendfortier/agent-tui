use crate::backend::{default_models_for_backend, detect_available_backends, BackendKind};
use crate::config::{scan_customizations, AppConfig, CustomizationsSnapshot, PermissionPolicy};
use crate::external::{detect_tools, list_git_branches, AvailableTools};
use crate::git::{
    collect_git_snapshot, discard_file_changes, format_diff_review_comment, git_commit,
    list_worktrees, remove_session_worktree, scan_workspace_files, stage_all, stage_file,
    unstage_file, GitSnapshot,
};
use crate::pi::rpc::{ModelInfo, PiCommandInfo, PiState, RpcEvent, TokenUsage};
use crate::pi::sessions::{load_session_items, scan_workspace_groups, LoadedItem, WorkspaceGroup};
use crate::preview::generate_rich_preview;
use crate::scheduler::{format_duration_short, parse_schedule_spec, Scheduler};
use crate::session_store::{self, SavedChatItem, SavedSession};
use crate::terminal::EmbeddedTerminal;
use crate::theme::set_theme_preset;
use chrono::Utc;
use ratatui::layout::Rect;
use ratatui::text::Line;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    Sidebar,
    Chat,
    Composer,
    Inspector,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentMode {
    Agent,
    Plan,
    Ask,
}

impl AgentMode {
    #[allow(dead_code)]
    pub fn next(self) -> Self {
        match self {
            Self::Agent => Self::Plan,
            Self::Plan => Self::Ask,
            Self::Ask => Self::Agent,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Agent => "Agent",
            Self::Plan => "Plan",
            Self::Ask => "Ask",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Agent => "∞",
            Self::Plan => "◈",
            Self::Ask => "?",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectorTab {
    Diffs,
    Files,
    Tools,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomTab {
    Rules,
    Mcp,
    Extensions,
    Settings,
}

impl CustomTab {
    pub fn next(self) -> Self {
        match self {
            Self::Rules => Self::Mcp,
            Self::Mcp => Self::Extensions,
            Self::Extensions => Self::Settings,
            Self::Settings => Self::Rules,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Rules => Self::Settings,
            Self::Mcp => Self::Rules,
            Self::Extensions => Self::Mcp,
            Self::Settings => Self::Extensions,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAgentForm {
    pub backend: BackendKind,
    pub folder: String,
    pub branches: Vec<String>,
    pub branch_idx: usize,
    pub use_worktree: bool,
    pub model_idx: usize,
    pub permission_policy: PermissionPolicy,
    pub mode: AgentMode,
    pub thinking_idx: usize,
    /// 0=Backend, 1=Folder, 2=Branch, 3=Worktree (locked ON in git repo),
    /// 4=Model, 5=Permissions, 6=Mode, 7=Thinking
    pub field: usize,
}

impl NewAgentForm {
    pub const FIELD_COUNT: usize = 8;

    pub fn clamp_thinking(&mut self, models: &[ModelInfo]) {
        let levels = self.thinking_levels(models);
        if levels.is_empty() || self.thinking_idx >= levels.len() {
            self.thinking_idx = levels
                .iter()
                .position(|l| *l == "medium" || *l == "low")
                .unwrap_or(0);
        }
    }

    /// Re-sync model, permission, mode, thinking, and worktree selections to `self.backend`'s
    /// real capabilities whenever the selected CLI or folder changes.
    pub fn sync_to_backend(&mut self, models: &[ModelInfo]) {
        let caps = self.backend.capabilities();
        self.use_worktree = !self.branches.is_empty();
        if models.is_empty() || self.model_idx >= models.len() {
            self.model_idx = 0;
        }
        self.permission_policy = caps.clamp_permission(self.permission_policy);
        self.mode = caps.clamp_mode(self.mode);
        self.clamp_thinking(models);
    }

    pub fn thinking_levels(&self, models: &[ModelInfo]) -> &'static [&'static str] {
        let id = models
            .get(self.model_idx)
            .map(|m| m.id.as_str())
            .unwrap_or("");
        self.backend.thinking_levels_for(id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_symlink: bool,
    pub symlink_target: Option<String>,
    pub writable: bool,
    pub is_git_repo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderBrowserState {
    pub current_dir: PathBuf,
    pub current_writable: bool,
    pub entries: Vec<FolderEntry>,
    pub selected: usize,
    pub scroll: usize,
    pub filter: String,
    pub show_hidden: bool,
    pub warning: Option<String>,
    pub return_form: NewAgentForm,
}

impl FolderBrowserState {
    pub fn open(start_dir: PathBuf, return_form: NewAgentForm) -> Self {
        let mut dir = start_dir;
        while !crate::external::is_dir_accessible(&dir) {
            if let Some(p) = dir.parent() {
                dir = p.to_path_buf();
            } else {
                dir = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
                break;
            }
        }
        let mut st = Self {
            current_dir: dir,
            current_writable: false,
            entries: Vec::new(),
            selected: 0,
            scroll: 0,
            filter: String::new(),
            show_hidden: false,
            warning: None,
            return_form,
        };
        st.reload(None);
        st
    }

    pub fn reload(&mut self, select_name: Option<&str>) {
        self.current_writable = crate::external::is_dir_writable(&self.current_dir);
        self.warning = None;
        self.entries.clear();

        if let Ok(rd) = std::fs::read_dir(&self.current_dir) {
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().to_string();
                if !self.show_hidden && name.starts_with('.') {
                    continue;
                }
                let path = ent.path();
                let is_symlink = std::fs::symlink_metadata(&path)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false);
                // Follow symlinks: only show accessible directories (hides unreadable dirs & broken links)
                if !crate::external::is_dir_accessible(&path) {
                    continue;
                }
                let symlink_target = if is_symlink {
                    std::fs::read_link(&path)
                        .ok()
                        .map(|t| t.display().to_string())
                } else {
                    None
                };
                let writable = crate::external::is_dir_writable(&path);
                let is_git_repo = path.join(".git").exists();
                self.entries.push(FolderEntry {
                    name,
                    path,
                    is_symlink,
                    symlink_target,
                    writable,
                    is_git_repo,
                });
            }
        }

        self.entries.sort_by_key(|a| a.name.to_lowercase());

        self.selected = select_name
            .and_then(|target| self.entries.iter().position(|e| e.name == target))
            .unwrap_or(0);
        self.scroll = 0;
    }

    pub fn filtered_entries(&self) -> Vec<&FolderEntry> {
        if self.filter.is_empty() {
            return self.entries.iter().collect();
        }
        let q = self.filter.to_lowercase();
        self.entries
            .iter()
            .filter(|e| {
                e.name.to_lowercase().contains(&q)
                    || e.symlink_target
                        .as_deref()
                        .map(|t| t.to_lowercase().contains(&q))
                        .unwrap_or(false)
            })
            .collect()
    }

    pub fn clamp_selection(&mut self) {
        let len = self.filtered_entries().len();
        if len == 0 {
            self.selected = 0;
            self.scroll = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    pub fn jump_to(&mut self, dir: PathBuf) {
        if crate::external::is_dir_accessible(&dir) {
            self.current_dir = dir;
            self.filter.clear();
            self.reload(None);
        } else {
            self.warning = Some(format!("Cannot access {}", dir.display()));
        }
    }

    pub fn go_up(&mut self) {
        let prev_name = self
            .current_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string());
        if let Some(parent) = self.current_dir.parent().map(|p| p.to_path_buf()) {
            if crate::external::is_dir_accessible(&parent) {
                self.current_dir = parent;
                self.filter.clear();
                self.reload(prev_name.as_deref());
            } else {
                self.warning = Some(format!("Parent {} is not accessible", parent.display()));
            }
        }
    }

    pub fn enter_selected(&mut self) {
        let target = self
            .filtered_entries()
            .get(self.selected)
            .map(|e| e.path.clone());
        if let Some(path) = target {
            if crate::external::is_dir_accessible(&path) {
                self.current_dir = path;
                self.filter.clear();
                self.reload(None);
            } else {
                self.warning = Some("Directory is not accessible".to_string());
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveModal {
    None,
    NewAgent(NewAgentForm),
    FolderBrowser(FolderBrowserState),
    ModelPicker {
        selected: usize,
    },
    CommandPalette {
        query: String,
        selected: usize,
    },
    Customizations {
        tab: CustomTab,
        selected: usize,
    },
    DiffComment {
        file: String,
        diff_line: Option<String>,
        input: String,
    },
    GitCommit {
        message: String,
        staged_count: usize,
    },
    ConfirmDiscard {
        file: String,
        is_untracked: bool,
    },
    PermissionPrompt {
        request_id: Value,
        tool_name: String,
        detail: String,
        allow_option_id: String,
    },
    Automations {
        selected: usize,
        input: String,
        adding: bool,
    },
    ConversationMenu {
        target: ConversationTarget,
        current_title: String,
        selected: usize,
    },
    RenameConversation {
        target: ConversationTarget,
        input: String,
    },
    EditConfigText {
        field: String,
        input: String,
    },
    Checkpoints {
        selected: usize,
    },
    Help,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationTarget {
    Live {
        live_idx: usize,
    },
    Saved {
        group_idx: usize,
        session_idx: usize,
    },
}

#[derive(Debug, Clone)]
pub enum ChatItem {
    User {
        text: String,
    },
    Assistant {
        thinking: String,
        thinking_expanded: bool,
        text: String,
        streaming: bool,
    },
    ToolCall {
        id: String,
        name: String,
        args: Value,
        output: String,
        is_error: bool,
        running: bool,
        duration_ms: Option<u64>,
        expanded: bool,
    },
    System {
        text: String,
        is_error: bool,
    },
}

#[derive(Debug, Clone)]
pub struct HandoffContext {
    pub from_backend: BackendKind,
    pub from_item_idx: usize,
}

#[derive(Debug, Clone)]
pub struct TurnCheckpoint {
    pub id: usize,
    pub item_idx: usize,
    pub prompt_preview: String,
    pub tree_oid: Option<String>,
    pub timestamp: String,
}

#[derive(Debug, Clone)]
pub struct QueuedPermission {
    pub session_key: String,
    pub session_title: String,
    pub backend: BackendKind,
    pub request_id: Value,
    pub tool_name: String,
    pub detail: String,
    pub allow_option_id: String,
}

#[derive(Debug, Clone)]
pub struct LiveSession {
    pub key: String,
    pub title: String,
    pub custom_title: bool,
    /// Workspace root shown in sidebar (original repo root if running in a worktree).
    pub cwd: PathBuf,
    /// Actual execution directory if isolated in a git worktree.
    pub worktree_path: Option<PathBuf>,
    pub backend: BackendKind,
    pub backend_session_id: Option<String>,
    pub backend_sessions: HashMap<BackendKind, String>,
    pub last_backend_item_idx: HashMap<BackendKind, usize>,
    pub pending_handoff: Option<HandoffContext>,
    pub checkpoints: Vec<TurnCheckpoint>,
    pub unified_id: String,
    pub items: Vec<ChatItem>,
    pub is_streaming: bool,
    pub unread_done: bool,
    pub waiting_permission: bool,
    pub pi_state: PiState,
    pub total_tokens: TokenUsage,
}

#[derive(Debug, Clone)]
pub enum SidebarRow {
    NewConversation,
    Automations,
    Customizations,
    ProjectsHeader,
    Workspace {
        group_idx: usize,
    },
    LiveSession {
        live_idx: usize,
    },
    Session {
        group_idx: usize,
        session_idx: usize,
    },
}

impl SidebarRow {
    pub fn is_selectable(&self) -> bool {
        !matches!(self, Self::ProjectsHeader)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragTarget {
    None,
    LeftDivider,
    RightDivider,
    CenterDivider,
    InspectorDivider,
    /// Drag across the conversation to copy the selected text.
    ChatText,
    /// Drag across the bottom composer to copy its text.
    ComposerText,
}

/// Interactive hit-boxes recorded during rendering so mouse clicks & hover tooltips map cleanly.
#[derive(Debug, Default, Clone)]
pub struct HitRegions {
    pub sidebar_rect: Rect,
    pub chat_rect: Rect,
    pub composer_rect: Rect,
    /// Text area inside the composer, above the pill toolbar.
    pub composer_editor: Rect,
    pub composer_line_text: Vec<(u16, u16, String)>,
    pub inspector_rect: Rect,
    pub left_divider_x: Option<u16>,
    pub right_divider_x: Option<u16>,
    pub center_divider_y: Option<u16>,
    pub inspector_divider_y: Option<u16>,
    pub sidebar_rows: Vec<(u16, SidebarRow)>,
    pub sidebar_remove_btns: Vec<(Rect, usize)>,
    pub sidebar_project_add_btns: Vec<(Rect, usize)>,
    pub sidebar_archive_btns: Vec<(Rect, ConversationTarget)>,
    pub sidebar_menu_btns: Vec<(Rect, ConversationTarget)>,
    pub automations_rows: Vec<(u16, usize)>,
    pub automations_add_btn: Rect,
    pub automations_del_btns: Vec<(Rect, usize)>,
    pub conv_menu_rows: Vec<(u16, usize)>,
    pub chat_toggles: Vec<(u16, usize, bool)>,
    pub chat_copy_btns: Vec<(Rect, usize)>,
    /// Visible conversation lines as `(screen_x, screen_y, plain text)`.
    pub chat_line_text: Vec<(u16, u16, String)>,
    pub backend_pill: Rect,
    pub backend_badge: Rect,
    pub mode_pill: Rect,
    pub model_pill: Rect,
    pub thinking_pill: Rect,
    pub send_pill: Rect,
    pub tab_diffs: Rect,
    pub tab_files: Rect,
    pub tab_tools: Rect,
    pub tab_terminal: Rect,
    pub yazi_btn: Rect,
    pub mouse_toggle_btn: Rect,
    pub perm_badge_btn: Rect,
    pub attention_pill: Rect,
    pub customize_btn: Rect,
    pub help_btn: Rect,
    pub diff_file_rows: Vec<(u16, usize)>,
    pub file_rows: Vec<(u16, usize)>,
    pub tool_rows: Vec<(u16, usize)>,
    pub modal_rect: Rect,
    pub new_agent_browse_builtin: Rect,
    pub new_agent_browse_fzf: Rect,
    pub new_agent_browse_yazi: Rect,
    pub new_agent_start_btn: Rect,
    pub new_agent_field_rows: Vec<(u16, usize)>,
    pub model_rows: Vec<(u16, usize)>,
    pub palette_rows: Vec<(u16, usize)>,
    pub completion_rect: Rect,
    pub completion_rows: Vec<(u16, usize)>,
    pub folder_browser_rows: Vec<(u16, usize)>,
    pub folder_browser_jumps: Vec<(Rect, PathBuf)>,
    pub folder_browser_up_btn: Rect,
    pub folder_browser_hidden_btn: Rect,
    pub folder_browser_select_btn: Rect,
    pub folder_browser_cancel_btn: Rect,
    pub checkpoint_rows: Vec<(u16, usize)>,
    pub custom_tabs: Vec<(Rect, CustomTab)>,
    pub custom_rows: Vec<(u16, usize)>,
}

#[derive(Debug, Clone)]
pub enum ExternalTool {
    FzfMention,
    Yazi,
    DeltaDiff(Option<String>),
    Editor(String),
    BatPreview(String),
    Lume(String),
    BrowseFolderFzf(PathBuf),
    BrowseFolderYazi(PathBuf),
}

#[derive(Debug, Clone)]
pub enum PendingAction {
    SendPrompt(String),
    Steer(String),
    Abort,
    SetModel {
        provider: String,
        model_id: String,
    },
    SetThinking(String),
    SetMode(AgentMode),
    NewSession,
    StartNewAgent {
        backend: BackendKind,
        cwd: PathBuf,
        branch: Option<String>,
        #[allow(dead_code)]
        use_worktree: bool,
        model_id: Option<String>,
        permission_policy: PermissionPolicy,
        mode: AgentMode,
        thinking: String,
    },
    SwitchSession {
        path: PathBuf,
        cwd: PathBuf,
        backend: BackendKind,
        is_unified: bool,
        backend_session_id: Option<String>,
        worktree_path: Option<PathBuf>,
        model_id: Option<String>,
    },
    /// Replace the CLI backing the conversation that is already on screen.
    SwitchActiveBackend(BackendKind),
    /// Shut down and remove a closed/archived background session handle.
    ShutdownSession(String),
    Compact,
    RenameSession(String),
    RefreshState,
    RunExternal(ExternalTool),
    CopyText(String),
    ToggleMouseCapture,
    SetPermissionPolicy(PermissionPolicy),
    RespondPermission {
        request_id: Value,
        option_id: Option<String>,
    },
    RewindCheckpoint(usize),
    Notify(String),
}

pub struct App {
    pub cwd: PathBuf,
    pub pi_bin_label: String,
    pub should_quit: bool,

    // Layout
    pub focus: FocusPane,
    pub show_sidebar: bool,
    pub show_inspector: bool,
    pub sidebar_width: u16,
    pub inspector_width: u16,
    pub composer_height: u16,
    pub inspector_list_height: u16,
    pub dragging: DragTarget,
    /// Screen cells `(anchor_x, anchor_y, current_x, current_y)` while selecting chat text.
    pub chat_select: Option<(u16, u16, u16, u16)>,
    pub composer_select: Option<(u16, u16, u16, u16)>,
    /// Text copied inside the app. Ctrl+V and right-click paste it into the composer.
    pub clipboard: String,
    pub mouse_capture: bool,
    pub hover_pos: Option<(u16, u16)>,
    pub hits: HitRegions,

    // Agent / Multi-Backend / Parallel Sessions state
    pub backend: BackendKind,
    pub available_backends: Vec<BackendKind>,
    pub active_session_key: String,
    pub active_unified_id: String,
    pub active_backend_session_id: Option<String>,
    pub backend_sessions: HashMap<BackendKind, String>,
    pub last_backend_item_idx: HashMap<BackendKind, usize>,
    pub pending_handoff: Option<HandoffContext>,
    pub checkpoints: Vec<TurnCheckpoint>,
    pub pending_permissions: Vec<QueuedPermission>,
    /// Original repo root if the active session is running inside an isolated git worktree.
    pub active_worktree_repo: Option<PathBuf>,
    pub live_sessions: Vec<LiveSession>,
    pub next_session_seq: usize,
    pub pi_state: PiState,
    pub models: Vec<ModelInfo>,
    pub models_by_backend: BTreeMap<BackendKind, Vec<ModelInfo>>,
    pub pi_commands: Vec<PiCommandInfo>,
    pub agent_mode: AgentMode,
    pub permission_policy: PermissionPolicy,
    pub scheduler: Scheduler,
    pub is_streaming: bool,
    /// This turn ran a tool that can change files. A read-only question must not refresh diffs.
    pub turn_may_edit: bool,
    pub provisional_session_retired: bool,
    /// Thinking levels the live Antigravity session currently offers. `None` until it reports.
    pub agy_thought_levels: Option<Vec<String>>,
    pub is_compacting: bool,
    pub total_tokens: TokenUsage,
    pub status_toast: Option<(String, Instant)>,
    pub tick: usize,
    pub recent_stderr: HashMap<String, Vec<String>>,

    // Sidebar state
    pub workspaces: Vec<WorkspaceGroup>,
    pub sidebar_selected: usize,
    pub sidebar_scroll: usize,
    pub sidebar_filter: String,
    pub sidebar_filtering: bool,
    pub active_session_path: Option<PathBuf>,

    // Chat timeline
    pub items: Vec<ChatItem>,
    pub chat_scroll: usize,
    pub chat_auto_scroll: bool,
    pub chat_total_lines: usize,

    // Composer
    pub input: String,
    pub cursor: usize, // byte offset in `input`
    pub prompt_history: Vec<String>,
    pub history_idx: Option<usize>,
    pub completion_items: Vec<(String, String)>,
    pub completion_selected: usize,
    pub completion_trigger: Option<(usize, char)>, // (start_byte, '@' or '/')

    // Inspector (right pane)
    pub inspector_tab: InspectorTab,
    pub git: GitSnapshot,
    pub workspace_files: Vec<String>,
    pub selected_diff_file: usize,
    pub selected_diff_hunk: usize,
    pub selected_file: usize,
    pub file_preview_path: String,
    pub file_preview_engine: String,
    pub file_preview_lines: Vec<Line<'static>>,
    pub file_preview_size: (u16, u16),
    pub selected_tool: usize,
    pub inspector_scroll: usize,
    pub tools: AvailableTools,
    pub terminal: Option<EmbeddedTerminal>,

    // Config & Customizations
    pub config: AppConfig,
    pub customizations: CustomizationsSnapshot,

    // Modal & outbound actions
    pub modal: ActiveModal,
    pub pending_actions: Vec<PendingAction>,
}

#[allow(dead_code)]
pub const THINKING_LEVELS: &[&str] = &["off", "minimal", "low", "medium", "high"];

impl App {
    pub fn new(cwd: PathBuf, pi_bin_label: String) -> Self {
        let config = AppConfig::load();
        set_theme_preset(config.theme);
        // Antigravity-style: start clean with only pinned workspaces (empty until user opens one)
        let workspaces = scan_workspace_groups(
            &config.pinned_workspaces,
            &config.archived_sessions,
            &config.custom_titles,
        );
        let git = collect_git_snapshot(&cwd);
        let workspace_files = scan_workspace_files(&cwd, 500);
        let customizations = scan_customizations(&cwd);

        let mut models_by_backend = BTreeMap::new();
        for kind in BackendKind::ALL {
            models_by_backend.insert(kind, default_models_for_backend(kind));
        }
        let initial_models = models_by_backend
            .get(&config.default_backend)
            .cloned()
            .unwrap_or_default();
        let initial_policy = config
            .default_backend
            .capabilities()
            .clamp_permission(config.permission_policy);

        let mut app = Self {
            cwd,
            pi_bin_label,
            should_quit: false,
            focus: FocusPane::Composer,
            show_sidebar: config.show_sidebar,
            show_inspector: config.show_inspector,
            sidebar_width: 28,
            inspector_width: 56,
            composer_height: 6,
            inspector_list_height: 8,
            dragging: DragTarget::None,
            chat_select: None,
            composer_select: None,
            clipboard: String::new(),
            mouse_capture: true,
            hover_pos: None,
            hits: HitRegions::default(),
            backend: config.default_backend,
            available_backends: detect_available_backends(),
            active_session_key: "s1".to_string(),
            active_unified_id: format!("ut-{}-{}-s1", Utc::now().timestamp(), std::process::id()),
            active_backend_session_id: None,
            backend_sessions: HashMap::new(),
            last_backend_item_idx: HashMap::new(),
            pending_handoff: None,
            checkpoints: Vec::new(),
            pending_permissions: Vec::new(),
            active_worktree_repo: None,
            live_sessions: Vec::new(),
            next_session_seq: 2,
            pi_state: PiState::default(),
            models: initial_models,
            models_by_backend,
            pi_commands: Vec::new(),
            agent_mode: AgentMode::Agent,
            permission_policy: initial_policy,
            scheduler: Scheduler::default(),
            is_streaming: false,
            turn_may_edit: false,
            provisional_session_retired: false,
            agy_thought_levels: None,
            is_compacting: false,
            total_tokens: TokenUsage::default(),
            status_toast: None,
            tick: 0,
            recent_stderr: HashMap::new(),
            workspaces,
            sidebar_selected: 0,
            sidebar_scroll: 0,
            sidebar_filter: String::new(),
            sidebar_filtering: false,
            active_session_path: None,
            items: Vec::new(),
            chat_scroll: 0,
            chat_auto_scroll: true,
            chat_total_lines: 0,
            input: String::new(),
            cursor: 0,
            prompt_history: Vec::new(),
            history_idx: None,
            completion_items: Vec::new(),
            completion_selected: 0,
            completion_trigger: None,
            inspector_tab: InspectorTab::Diffs,
            git,
            workspace_files,
            selected_diff_file: 0,
            selected_diff_hunk: 0,
            selected_file: 0,
            file_preview_path: String::new(),
            file_preview_engine: String::new(),
            file_preview_lines: Vec::new(),
            file_preview_size: (0, 0),
            selected_tool: 0,
            inspector_scroll: 0,
            tools: detect_tools(),
            terminal: None,
            config,
            customizations,
            modal: ActiveModal::None,
            pending_actions: Vec::new(),
        };
        app.load_selected_file_preview();
        app
    }

    pub fn expected_preview_size(&self) -> (u16, u16) {
        let pane_w = if self.hits.inspector_rect.width > 0 {
            self.hits.inspector_rect.width
        } else {
            self.inspector_width
        };
        let w = pane_w.saturating_sub(2).max(24);
        let h = if self.hits.inspector_rect.height > 0 {
            self.hits
                .inspector_rect
                .height
                .saturating_sub(self.inspector_list_height + 6)
                .max(12)
        } else {
            24
        };
        (w, h)
    }

    pub fn file_preview_needs_refresh(&self) -> bool {
        let Some(rel) = self.workspace_files.get(self.selected_file) else {
            return false;
        };
        self.file_preview_path != *rel || self.file_preview_size != self.expected_preview_size()
    }

    pub fn load_selected_file_preview(&mut self) {
        let Some(rel) = self.workspace_files.get(self.selected_file).cloned() else {
            self.file_preview_path.clear();
            self.file_preview_engine.clear();
            self.file_preview_lines.clear();
            self.file_preview_size = (0, 0);
            return;
        };
        let (w, h) = self.expected_preview_size();
        if self.file_preview_path == rel
            && !self.file_preview_lines.is_empty()
            && self.file_preview_size == (w, h)
        {
            return;
        }
        self.file_preview_path = rel.clone();
        self.file_preview_size = (w, h);
        let (engine, lines) = generate_rich_preview(&self.cwd, &rel, w, h, &self.tools);
        self.file_preview_engine = engine;
        self.file_preview_lines = lines;
    }

    pub fn pin_workspace(&mut self, dir: PathBuf) {
        let canon = std::fs::canonicalize(&dir).unwrap_or(dir);
        if !self.config.pinned_workspaces.contains(&canon) {
            self.config.pinned_workspaces.insert(0, canon);
            self.config.save();
        }
        self.refresh_sessions();
    }

    /// Plain text covered by a drag selection over rendered conversation lines.
    /// `lines` entries are `(screen_x, screen_y, text)`. Points are screen cells.
    pub fn chat_selection_text(
        lines: &[(u16, u16, String)],
        anchor: (u16, u16),
        end: (u16, u16),
    ) -> String {
        use unicode_width::UnicodeWidthChar;
        let (ax, ay) = anchor;
        let (bx, by) = end;
        if ax == bx && ay == by {
            return String::new();
        }
        let (y0, y1) = if ay <= by { (ay, by) } else { (by, ay) };
        let top_is_anchor = ay < by || (ay == by && ax <= bx);
        let (x_start, x_end) = if top_is_anchor { (ax, bx) } else { (bx, ax) };
        let mut out = Vec::new();
        for &(line_x, y, ref text) in lines {
            if y < y0 || y > y1 {
                continue;
            }
            let start_col = if y == y0 {
                x_start.saturating_sub(line_x)
            } else {
                0
            };
            let end_col = if y == y1 {
                if x_end < line_x {
                    0
                } else {
                    x_end.saturating_sub(line_x).saturating_add(1)
                }
            } else {
                u16::MAX
            };
            let mut col: u16 = 0;
            let mut picked = String::new();
            for ch in text.chars() {
                let w = UnicodeWidthChar::width(ch).unwrap_or(0).max(1) as u16;
                if col >= start_col && col < end_col {
                    picked.push(ch);
                }
                col = col.saturating_add(w);
            }
            out.push(picked);
        }
        out.join("\n")
    }

    pub fn copy_chat_selection(&mut self) {
        let Some((ax, ay, bx, by)) = self.chat_select else {
            return;
        };
        let text = Self::chat_selection_text(&self.hits.chat_line_text, (ax, ay), (bx, by));
        if text.trim().is_empty() {
            return;
        }
        self.clipboard = text.clone();
        self.pending_actions.push(PendingAction::CopyText(text));
    }

    pub fn copy_composer_selection(&mut self) {
        let Some((ax, ay, bx, by)) = self.composer_select else {
            return;
        };
        let text = Self::chat_selection_text(&self.hits.composer_line_text, (ax, ay), (bx, by));
        if text.trim().is_empty() {
            return;
        }
        self.clipboard = text.clone();
        self.pending_actions.push(PendingAction::CopyText(text));
    }

    pub fn paste_clipboard(&mut self) {
        if self.clipboard.is_empty() {
            self.toast("Nothing copied. Drag text in the conversation or composer first.");
            return;
        }
        self.focus = FocusPane::Composer;
        let text = self.clipboard.clone();
        self.insert_str(&text);
        self.toast("Pasted into composer");
    }

    pub fn remove_workspace(&mut self, group_idx: usize) {
        if let Some(g) = self.workspaces.get(group_idx).cloned() {
            self.config.pinned_workspaces.retain(|p| {
                let cp = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
                cp != g.cwd
            });
            self.config.save();
            self.refresh_sessions();
            self.toast(format!("Removed {} from sidebar", g.label));
        }
    }

    pub fn models_for_backend(&self, kind: BackendKind) -> &[ModelInfo] {
        if let Some(list) = self.models_by_backend.get(&kind) {
            if !list.is_empty() {
                return list.as_slice();
            }
        }
        if kind == self.backend {
            &self.models
        } else {
            &[]
        }
    }

    pub fn set_backend_models(&mut self, kind: BackendKind, models: Vec<ModelInfo>) {
        if models.is_empty() {
            return;
        }
        self.models_by_backend.insert(kind, models.clone());
        if self.backend == kind {
            self.models = models.clone();
        }
        if let ActiveModal::NewAgent(ref mut form) = self.modal {
            if form.backend == kind {
                form.sync_to_backend(&models);
            }
        }
    }

    /// Synchronize active session UI state (models, permission policy, mode, thinking, commands)
    /// to `self.backend`'s real capabilities.
    pub fn sync_active_backend_capabilities(&mut self) {
        let caps = self.backend.capabilities();
        self.permission_policy = caps.clamp_permission(self.permission_policy);
        self.agent_mode = caps.clamp_mode(self.agent_mode);
        let levels = self.active_thinking_levels();
        if let Some(lvl) = levels
            .iter()
            .find(|l| l.eq_ignore_ascii_case(&self.pi_state.thinking_level))
            .cloned()
            .or_else(|| {
                levels
                    .iter()
                    .find(|l| l.as_str() == "medium" || l.as_str() == "low")
                    .cloned()
            })
            .or_else(|| levels.first().cloned())
        {
            self.pi_state.thinking_level = lvl.to_string();
        } else {
            self.pi_state.thinking_level.clear();
        }
        self.models = self
            .models_by_backend
            .get(&self.backend)
            .cloned()
            .unwrap_or_default();
        if !caps.supports_backend_commands {
            self.pi_commands.clear();
        }
    }

    /// Cycle the agent CLI for the open conversation (composer ◈ pill / top badge).
    pub fn cycle_backend(&mut self) {
        if self.available_backends.len() < 2 {
            self.toast("No other agent CLI found");
            return;
        }
        let next =
            crate::backend::cycle_available_backend(self.backend, &self.available_backends, true);
        if next == self.backend {
            self.toast("No other agent CLI found");
            return;
        }
        self.pending_actions
            .push(PendingAction::SwitchActiveBackend(next));
        self.toast(format!("Switching agent to {}", next.label()));
    }

    pub fn cycle_mode(&mut self) {
        let caps = self.backend.capabilities();
        if !caps.modes.contains(&self.agent_mode) {
            let next = caps.modes.first().copied().unwrap_or(AgentMode::Agent);
            self.agent_mode = next;
            self.pending_actions.push(PendingAction::SetMode(next));
            self.toast(format!("Mode: {}", next.label()));
            return;
        }
        let next = caps.next_mode(self.agent_mode, true);
        self.agent_mode = next;
        self.pending_actions.push(PendingAction::SetMode(next));
        self.toast(format!("Mode: {}", next.label()));
    }

    pub fn open_new_agent_modal(&mut self) {
        self.open_new_agent_modal_in(None);
    }

    pub fn open_new_agent_modal_in(&mut self, dir: Option<PathBuf>) {
        let base_dir = dir.unwrap_or_else(|| {
            if self.workspaces.is_empty() {
                dirs::home_dir().unwrap_or_else(|| self.cwd.clone())
            } else {
                self.cwd.clone()
            }
        });
        let folder = base_dir.display().to_string();
        let branches = list_git_branches(&base_dir);
        let cur_branch = if base_dir == self.cwd {
            self.git.branch.as_deref().unwrap_or("")
        } else {
            ""
        };
        let branch_idx = branches.iter().position(|b| b == cur_branch).unwrap_or(0);

        let initial_backend = if self.available_backends.contains(&self.backend) {
            self.backend
        } else {
            self.available_backends
                .first()
                .copied()
                .unwrap_or(BackendKind::Pi)
        };
        let caps = initial_backend.capabilities();
        let backend_models = self.models_for_backend(initial_backend);
        let cur_model = self
            .pi_state
            .model
            .as_ref()
            .map(|m| m.id.as_str())
            .unwrap_or(&self.config.default_model);
        let model_idx = backend_models
            .iter()
            .position(|m| m.id == cur_model)
            .unwrap_or(0);
        let cur_think = self.current_thinking_label();
        let think_levels = initial_backend.thinking_levels_for(cur_model);
        let thinking_idx = think_levels
            .iter()
            .position(|l| l.eq_ignore_ascii_case(cur_think))
            .or_else(|| {
                think_levels
                    .iter()
                    .position(|l| *l == "medium" || *l == "low")
            })
            .unwrap_or(0);

        // Worktree is always ON in git repos regardless of backend
        let use_worktree = !branches.is_empty();
        let mut form = NewAgentForm {
            backend: initial_backend,
            folder,
            branches,
            branch_idx,
            use_worktree,
            model_idx,
            permission_policy: caps.clamp_permission(self.permission_policy),
            mode: caps.clamp_mode(self.agent_mode),
            thinking_idx,
            field: 1, // focus Folder by default so user can type/browse immediately
        };
        form.sync_to_backend(backend_models);
        self.modal = ActiveModal::NewAgent(form);
    }

    pub fn open_automations(&mut self) {
        self.modal = ActiveModal::Automations {
            selected: 0,
            input: String::new(),
            adding: false,
        };
    }

    pub fn conversation_title(&self, target: &ConversationTarget) -> String {
        match target {
            ConversationTarget::Live { live_idx } => self
                .live_sessions
                .get(*live_idx)
                .map(|s| s.title.clone())
                .unwrap_or_default(),
            ConversationTarget::Saved {
                group_idx,
                session_idx,
            } => self
                .workspaces
                .get(*group_idx)
                .and_then(|g| g.sessions.get(*session_idx))
                .map(|s| s.title.clone())
                .unwrap_or_default(),
        }
    }

    pub fn open_conversation_menu(&mut self, target: ConversationTarget) {
        let current_title = self.conversation_title(&target);
        self.modal = ActiveModal::ConversationMenu {
            target,
            current_title,
            selected: 0,
        };
    }

    pub fn open_rename_conversation(&mut self, target: ConversationTarget) {
        let input = self.conversation_title(&target);
        self.modal = ActiveModal::RenameConversation { target, input };
    }

    /// Extra pi CLI args to spawn with (config, else AGENT_TUI_PI_EXTRA_ARGS), parsed & tilde-expanded.
    pub fn pi_extra_args(&self) -> Vec<String> {
        crate::config::resolve_pi_extra_args(&self.config.pi_extra_args)
    }

    /// Commit an editable settings row (keyed by field name) to config.
    pub fn set_config_text(&mut self, field: &str, value: String) {
        if field == "pi_extra_args" {
            self.config.pi_extra_args = value;
        }
    }

    pub fn archive_conversation(&mut self, target: ConversationTarget) {
        match target {
            ConversationTarget::Live { live_idx } => {
                if live_idx >= self.live_sessions.len() {
                    return;
                }
                let removed = self.live_sessions.remove(live_idx);
                let uid = removed.unified_id.clone();
                if !self.config.archived_sessions.contains(&uid) {
                    self.config.archived_sessions.push(uid.clone());
                }
                if let Some(ref bsid) = removed.backend_session_id {
                    if !self.config.archived_sessions.contains(bsid) {
                        self.config.archived_sessions.push(bsid.clone());
                    }
                }
                // Also mark unified file archived on disk if it exists
                let fpath = session_store::unified_sessions_dir().join(format!(
                    "{}.json",
                    session_store::safe_session_filename(&uid)
                ));
                if fpath.is_file() {
                    let _ = session_store::archive_session_file(&fpath);
                }
                // Shut down the background/live child process for this session.
                self.pending_actions
                    .push(PendingAction::ShutdownSession(removed.key.clone()));
                // If archiving the active session, spawn a fresh clean session so next prompt
                // never enters the archived conversation's backend context.
                if removed.key == self.active_session_key {
                    self.items.clear();
                    self.is_streaming = false;
                    self.turn_may_edit = false;
                    self.provisional_session_retired = false;
                    self.agy_thought_levels = None;
                    self.pi_commands.clear();
                    self.pi_state = PiState::default();
                    self.total_tokens = TokenUsage::default();
                    self.active_session_path = None;
                    self.active_backend_session_id = None;
                    self.chat_select = None;
                    self.active_unified_id = self.alloc_unified_id(&self.active_session_key);
                    self.pending_actions.push(PendingAction::NewSession);
                }
                self.config.save();
                self.refresh_sessions();
                self.toast(format!("Archived: {}", removed.title));
            }
            ConversationTarget::Saved {
                group_idx,
                session_idx,
            } => {
                let Some(session) = self
                    .workspaces
                    .get(group_idx)
                    .and_then(|g| g.sessions.get(session_idx))
                    .cloned()
                else {
                    return;
                };
                if session.is_unified {
                    let _ = session_store::archive_session_file(&session.path);
                }
                let pstr = session.path.display().to_string();
                if !session.id.is_empty() && !self.config.archived_sessions.contains(&session.id) {
                    self.config.archived_sessions.push(session.id.clone());
                }
                if !self.config.archived_sessions.contains(&pstr) {
                    self.config.archived_sessions.push(pstr);
                }
                if let Some(live_idx) = self.live_index_for_session(&session) {
                    let rem = self.live_sessions.remove(live_idx);
                    self.pending_actions
                        .push(PendingAction::ShutdownSession(rem.key));
                }
                if self.active_session_path.as_ref() == Some(&session.path) {
                    self.items.clear();
                    self.is_streaming = false;
                    self.turn_may_edit = false;
                    self.provisional_session_retired = false;
                    self.pi_state = PiState::default();
                    self.total_tokens = TokenUsage::default();
                    self.active_session_path = None;
                    self.active_backend_session_id = None;
                    self.chat_select = None;
                    self.pending_actions.push(PendingAction::NewSession);
                }
                self.config.save();
                self.refresh_sessions();
                self.toast(format!("Archived: {}", session.title));
            }
        }
    }

    pub fn rename_conversation(&mut self, target: ConversationTarget, new_title: &str) {
        let trimmed = new_title.trim();
        if trimmed.is_empty() {
            self.toast("Conversation title cannot be empty");
            return;
        }
        let title = trimmed.to_string();
        match target {
            ConversationTarget::Live { live_idx } => {
                if let Some(ls) = self.live_sessions.get_mut(live_idx) {
                    ls.title = title.clone();
                    ls.custom_title = true;
                    let uid = ls.unified_id.clone();
                    let is_active = ls.key == self.active_session_key;
                    let is_pi = ls.backend == BackendKind::Pi;
                    let bsid = ls.backend_session_id.clone();
                    self.config.custom_titles.insert(uid.clone(), title.clone());
                    if let Some(ref b) = bsid {
                        self.config.custom_titles.insert(b.clone(), title.clone());
                    }
                    let fpath = session_store::unified_sessions_dir().join(format!(
                        "{}.json",
                        session_store::safe_session_filename(&uid)
                    ));
                    if fpath.is_file() {
                        let _ = session_store::rename_session_file(&fpath, &title);
                    }
                    if is_active {
                        self.pi_state.session_name = Some(title.clone());
                        if is_pi {
                            self.pending_actions
                                .push(PendingAction::RenameSession(title.clone()));
                        }
                    }
                    self.config.save();
                    self.refresh_sessions();
                    self.toast(format!("Renamed: {title}"));
                }
            }
            ConversationTarget::Saved {
                group_idx,
                session_idx,
            } => {
                let Some(session) = self
                    .workspaces
                    .get(group_idx)
                    .and_then(|g| g.sessions.get(session_idx))
                    .cloned()
                else {
                    return;
                };
                if session.is_unified {
                    let _ = session_store::rename_session_file(&session.path, &title);
                }
                if !session.id.is_empty() {
                    self.config
                        .custom_titles
                        .insert(session.id.clone(), title.clone());
                }
                self.config
                    .custom_titles
                    .insert(session.path.display().to_string(), title.clone());
                if let Some(live_idx) = self.live_index_for_session(&session) {
                    if let Some(ls) = self.live_sessions.get_mut(live_idx) {
                        ls.title = title.clone();
                        ls.custom_title = true;
                    }
                }
                if self.active_session_path.as_ref() == Some(&session.path) {
                    self.pi_state.session_name = Some(title.clone());
                    if self.backend == BackendKind::Pi {
                        self.pending_actions
                            .push(PendingAction::RenameSession(title.clone()));
                    }
                }
                self.config.save();
                self.refresh_sessions();
                self.toast(format!("Renamed: {title}"));
            }
        }
    }

    pub fn alloc_unified_id(&self, key: &str) -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static UID_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = UID_SEQ.fetch_add(1, Ordering::Relaxed);
        format!(
            "ut-{}-{}-{}-{seq}",
            Utc::now().timestamp_millis(),
            std::process::id(),
            key
        )
    }

    #[allow(dead_code)]
    pub fn has_live_session_in(&self, dir: &PathBuf) -> bool {
        let canon = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        self.live_sessions.iter().any(|s| s.cwd == canon)
            || (std::fs::canonicalize(&self.cwd).unwrap_or_else(|_| self.cwd.clone()) == canon
                && (!self.items.is_empty() || self.is_streaming))
    }

    pub fn alloc_session_key(&mut self) -> String {
        let key = format!("s{}", self.next_session_seq);
        self.next_session_seq += 1;
        key
    }

    pub fn running_agent_count(&self) -> usize {
        let bg = self
            .live_sessions
            .iter()
            .filter(|s| s.key != self.active_session_key && s.is_streaming)
            .count();
        bg + usize::from(self.is_streaming)
    }

    fn live_index_for_session(
        &self,
        session: &crate::pi::sessions::SessionSummary,
    ) -> Option<usize> {
        let path = session.path.display().to_string();
        self.live_sessions.iter().position(|ls| {
            (!session.id.is_empty()
                && (ls.unified_id == session.id || ls.pi_state.session_id == session.id))
                || ls.unified_id == path
                || ls.backend_session_id.as_deref() == Some(path.as_str())
                || ls.pi_state.session_file.as_deref() == Some(path.as_str())
                || (session.backend_session_id.is_some()
                    && ls.backend_session_id == session.backend_session_id)
        })
    }

    pub fn has_conversation_items(items: &[ChatItem]) -> bool {
        items
            .iter()
            .any(|it| !matches!(it, ChatItem::System { .. }))
    }

    /// Snapshot current active conversation into `live_sessions` so it keeps running in background.
    pub fn save_active_session(&mut self) {
        if !Self::has_conversation_items(&self.items) && !self.is_streaming {
            return;
        }
        let title = self
            .items
            .iter()
            .find_map(|it| match it {
                ChatItem::User { text } => {
                    let first = text.lines().next().unwrap_or("").trim();
                    if first.is_empty() {
                        None
                    } else {
                        Some(crate::pi::sessions::truncate_chars(first, 32))
                    }
                }
                _ => None,
            })
            .unwrap_or_else(|| format!("Live ({})", self.backend.badge()));
        let (group_cwd, worktree_path) = self.active_workspace_paths();

        let session_link = self.native_session_link();
        if let Some(existing) = self.live_sessions.iter_mut().find(|s| {
            s.key == self.active_session_key
                || (!self.active_unified_id.is_empty() && s.unified_id == self.active_unified_id)
        }) {
            existing.key = self.active_session_key.clone();
            if !existing.custom_title {
                existing.title = title;
            }
            existing.cwd = group_cwd;
            existing.worktree_path = worktree_path;
            existing.backend = self.backend;
            existing.backend_session_id = session_link.clone();
            existing.backend_sessions = self.backend_sessions.clone();
            existing.last_backend_item_idx = self.last_backend_item_idx.clone();
            existing.pending_handoff = self.pending_handoff.clone();
            existing.checkpoints = self.checkpoints.clone();
            existing.unified_id = self.active_unified_id.clone();
            existing.items = self.items.clone();
            existing.is_streaming = self.is_streaming;
            existing.pi_state = self.pi_state.clone();
            existing.total_tokens = self.total_tokens.clone();
        } else {
            let (resolved_title, is_custom) = self
                .config
                .custom_titles
                .get(&self.active_unified_id)
                .map(|t| (t.clone(), true))
                .unwrap_or((title, false));
            self.live_sessions.insert(
                0,
                LiveSession {
                    key: self.active_session_key.clone(),
                    title: resolved_title,
                    custom_title: is_custom,
                    cwd: group_cwd,
                    worktree_path,
                    backend: self.backend,
                    backend_session_id: session_link,
                    backend_sessions: self.backend_sessions.clone(),
                    last_backend_item_idx: self.last_backend_item_idx.clone(),
                    pending_handoff: self.pending_handoff.clone(),
                    checkpoints: self.checkpoints.clone(),
                    unified_id: self.active_unified_id.clone(),
                    items: self.items.clone(),
                    is_streaming: self.is_streaming,
                    unread_done: false,
                    waiting_permission: false,
                    pi_state: self.pi_state.clone(),
                    total_tokens: self.total_tokens.clone(),
                },
            );
        }
    }

    /// Path or id that ties this open chat to the session file on disk.
    fn native_session_link(&self) -> Option<String> {
        self.active_backend_session_id
            .clone()
            .or_else(|| self.pi_state.session_file.clone())
            .or_else(|| {
                self.active_session_path
                    .as_ref()
                    .map(|p| p.display().to_string())
            })
            .or_else(|| {
                if self.pi_state.session_id.is_empty() {
                    None
                } else {
                    Some(self.pi_state.session_id.clone())
                }
            })
    }

    /// Remember the on-disk session and drop a provisional copy of the same chat.
    fn link_open_session_to_disk(&mut self) {
        let link = self.native_session_link();
        if let Some(ls) = self
            .live_sessions
            .iter_mut()
            .find(|s| s.key == self.active_session_key)
        {
            if link.is_some() {
                ls.backend_session_id = link.clone();
            }
            if !self.pi_state.session_id.is_empty() {
                ls.pi_state.session_id = self.pi_state.session_id.clone();
            }
            ls.pi_state.session_file = self.pi_state.session_file.clone();
        }
        // Pi writes its own jsonl. A unified file saved before that path existed
        // is a second copy of this same conversation.
        if !self.provisional_session_retired
            && self.backend == BackendKind::Pi
            && self.active_session_path.is_some()
            && self.active_unified_id.starts_with("ut-")
        {
            let path = session_store::unified_sessions_dir().join(format!(
                "{}.json",
                session_store::safe_session_filename(&self.active_unified_id)
            ));
            if path.is_file() {
                let _ = session_store::archive_session_file(&path);
                self.provisional_session_retired = true;
                self.refresh_sessions();
            }
        }
    }

    /// The saved sidebar row is the same chat already open, so it must not be listed again.
    fn saved_session_already_open(
        &self,
        group_cwd: &std::path::Path,
        session_id: &str,
        session_path: &std::path::Path,
    ) -> bool {
        let path = session_path.to_string_lossy();
        self.live_sessions.iter().any(|ls| {
            if ls.cwd != group_cwd {
                return false;
            }
            if !session_id.is_empty()
                && (ls.unified_id == session_id || ls.pi_state.session_id == session_id)
            {
                return true;
            }
            ls.backend_session_id.as_deref() == Some(path.as_ref())
                || ls.pi_state.session_file.as_deref() == Some(path.as_ref())
        })
    }

    fn active_workspace_paths(&self) -> (PathBuf, Option<PathBuf>) {
        let canon_cwd = std::fs::canonicalize(&self.cwd).unwrap_or_else(|_| self.cwd.clone());
        match &self.active_worktree_repo {
            Some(repo) => (
                std::fs::canonicalize(repo).unwrap_or_else(|_| repo.clone()),
                Some(canon_cwd),
            ),
            None => (canon_cwd, None),
        }
    }

    /// Persist the active session to the unified session store (`~/.config/agent-tui/sessions/`).
    /// Non-Pi backends always persist here; Pi sessions only persist here if no native JSONL exists yet.
    pub fn persist_active_session(&self) {
        if !Self::has_conversation_items(&self.items) {
            return;
        }
        if self.backend == BackendKind::Pi && self.active_session_path.is_some() {
            return;
        }
        let saved_items = Self::to_saved_items(&self.items);
        let derived = session_store::derive_session_title(&saved_items, self.backend);
        let title = self
            .config
            .custom_titles
            .get(&self.active_unified_id)
            .cloned()
            .unwrap_or(derived);
        let (group_cwd, worktree_path) = self.active_workspace_paths();
        let sess = SavedSession {
            id: self.active_unified_id.clone(),
            backend: self.backend,
            cwd: group_cwd,
            worktree_path,
            branch: self.git.branch.clone(),
            model_id: self.pi_state.model.as_ref().map(|m| m.id.clone()),
            title,
            backend_session_id: self
                .active_backend_session_id
                .clone()
                .or_else(|| self.pi_state.session_file.clone()),
            updated_at: Utc::now(),
            archived: false,
            items: saved_items,
        };
        let _ = session_store::save_session(&sess);
    }

    pub fn persist_live_session(ls: &LiveSession) {
        if !Self::has_conversation_items(&ls.items) {
            return;
        }
        if ls.backend == BackendKind::Pi && ls.pi_state.session_file.is_some() {
            return;
        }
        let saved_items = Self::to_saved_items(&ls.items);
        let title = if ls.title.trim().is_empty() {
            session_store::derive_session_title(&saved_items, ls.backend)
        } else {
            ls.title.clone()
        };
        let sess = SavedSession {
            id: ls.unified_id.clone(),
            backend: ls.backend,
            cwd: ls.cwd.clone(),
            worktree_path: ls.worktree_path.clone(),
            branch: None,
            model_id: ls.pi_state.model.as_ref().map(|m| m.id.clone()),
            title,
            backend_session_id: ls
                .backend_session_id
                .clone()
                .or_else(|| ls.pi_state.session_file.clone()),
            updated_at: Utc::now(),
            archived: false,
            items: saved_items,
        };
        let _ = session_store::save_session(&sess);
    }

    pub fn to_saved_items(items: &[ChatItem]) -> Vec<SavedChatItem> {
        items
            .iter()
            .map(|it| match it {
                ChatItem::User { text } => SavedChatItem::User { text: text.clone() },
                ChatItem::Assistant { thinking, text, .. } => SavedChatItem::Assistant {
                    thinking: thinking.clone(),
                    text: text.clone(),
                },
                ChatItem::ToolCall {
                    id,
                    name,
                    args,
                    output,
                    is_error,
                    duration_ms,
                    ..
                } => SavedChatItem::ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    args: args.clone(),
                    output: output.clone(),
                    is_error: *is_error,
                    duration_ms: *duration_ms,
                },
                ChatItem::System { text, is_error } => SavedChatItem::System {
                    text: text.clone(),
                    is_error: *is_error,
                },
            })
            .collect()
    }

    pub fn from_saved_items(items: Vec<SavedChatItem>) -> Vec<ChatItem> {
        items
            .into_iter()
            .map(|it| match it {
                SavedChatItem::User { text } => ChatItem::User { text },
                SavedChatItem::Assistant { thinking, text } => ChatItem::Assistant {
                    thinking,
                    thinking_expanded: false,
                    text,
                    streaming: false,
                },
                SavedChatItem::ToolCall {
                    id,
                    name,
                    args,
                    output,
                    is_error,
                    duration_ms,
                } => ChatItem::ToolCall {
                    id,
                    name,
                    args,
                    output,
                    is_error,
                    running: false,
                    duration_ms,
                    expanded: false,
                },
                SavedChatItem::System { text, is_error } => ChatItem::System { text, is_error },
            })
            .collect()
    }

    pub fn switch_to_live_session(&mut self, live_idx: usize) {
        let Some(target_key) = self.live_sessions.get(live_idx).map(|s| s.key.clone()) else {
            return;
        };
        if target_key == self.active_session_key {
            if let Some(t) = self.live_sessions.get_mut(live_idx) {
                t.unread_done = false;
                t.waiting_permission = false;
            }
            return;
        }
        self.save_active_session();
        let Some(target) = self.live_sessions.iter_mut().find(|s| s.key == target_key) else {
            return;
        };
        target.unread_done = false;
        target.waiting_permission = false;
        let cloned = target.clone();
        self.active_session_key = cloned.key;
        self.active_unified_id = cloned.unified_id;
        self.active_backend_session_id = cloned.backend_session_id;
        self.backend_sessions = cloned.backend_sessions;
        self.last_backend_item_idx = cloned.last_backend_item_idx;
        self.pending_handoff = cloned.pending_handoff;
        self.checkpoints = cloned.checkpoints;
        self.active_session_path = cloned.pi_state.session_file.as_ref().map(PathBuf::from);
        if let Some(wt) = cloned.worktree_path {
            self.active_worktree_repo = Some(cloned.cwd);
            self.cwd = wt;
        } else {
            self.active_worktree_repo = None;
            self.cwd = cloned.cwd;
        }
        self.backend = cloned.backend;
        self.items = cloned.items;
        self.is_streaming = cloned.is_streaming;
        self.pi_state = cloned.pi_state;
        self.total_tokens = cloned.total_tokens;
        self.agy_thought_levels = None;
        self.provisional_session_retired = false;
        self.chat_select = None;
        self.composer_select = None;
        self.chat_auto_scroll = true;
        self.terminal = None;
        self.sync_active_backend_capabilities();
        self.refresh_git_and_files();
        self.focus = FocusPane::Composer;
        if !self.open_next_pending_permission_for_active() {
            self.toast(format!(
                "Switched to {} [{}]",
                cloned.title,
                cloned.backend.badge()
            ));
        }
    }

    /// Pop and display the next queued permission request for the active session, if any.
    pub fn open_next_pending_permission_for_active(&mut self) -> bool {
        let Some(pos) = self
            .pending_permissions
            .iter()
            .position(|p| p.session_key == self.active_session_key)
        else {
            return false;
        };
        let perm = self.pending_permissions.remove(pos);
        let still_waiting = self
            .pending_permissions
            .iter()
            .any(|p| p.session_key == self.active_session_key);
        if let Some(ls) = self
            .live_sessions
            .iter_mut()
            .find(|s| s.key == self.active_session_key)
        {
            ls.waiting_permission = still_waiting;
        }
        let banner = format!(
            "Approval needed in {} [{}]",
            perm.session_title,
            perm.backend.badge()
        );
        self.modal = ActiveModal::PermissionPrompt {
            request_id: perm.request_id,
            tool_name: perm.tool_name,
            detail: perm.detail,
            allow_option_id: perm.allow_option_id,
        };
        self.toast(banner);
        true
    }

    /// Count background sessions waiting on tool permission or having unread completed output.
    pub fn attention_summary(&self) -> (usize, usize) {
        let perms = self.pending_permissions.len();
        let done = self
            .live_sessions
            .iter()
            .filter(|s| s.key != self.active_session_key && s.unread_done)
            .count();
        (perms, done)
    }

    /// Switch directly to the next background session needing approval or finished running.
    pub fn jump_to_next_attention(&mut self) {
        if let Some(perm) = self.pending_permissions.first() {
            let sk = perm.session_key.clone();
            if let Some(live_idx) = self.live_sessions.iter().position(|s| s.key == sk) {
                self.switch_to_live_session(live_idx);
                return;
            }
            self.pending_permissions.remove(0);
        }
        if let Some(live_idx) = self
            .live_sessions
            .iter()
            .position(|s| s.key != self.active_session_key && s.unread_done)
        {
            self.switch_to_live_session(live_idx);
            return;
        }
        self.toast("No background sessions need attention");
    }

    fn find_tool_call_mut<'a>(
        items: &'a mut [ChatItem],
        tool_call_id: &str,
        tool_name: &str,
    ) -> Option<&'a mut ChatItem> {
        let mut fallback_running_name: Option<usize> = None;
        let mut fallback_any_id: Option<usize> = None;
        for (idx, it) in items.iter().enumerate().rev() {
            if let ChatItem::ToolCall {
                id, name, running, ..
            } = it
            {
                if id == tool_call_id {
                    if *running {
                        return Some(&mut items[idx]);
                    }
                    if fallback_any_id.is_none() {
                        fallback_any_id = Some(idx);
                    }
                }
                if *running
                    && tool_call_id == "tool"
                    && tool_name != "tool"
                    && name == tool_name
                    && fallback_running_name.is_none()
                {
                    fallback_running_name = Some(idx);
                }
            }
        }
        let chosen = fallback_running_name.or(fallback_any_id)?;
        Some(&mut items[chosen])
    }

    fn record_stderr(&mut self, session_key: &str, msg: &str) {
        let trimmed = msg.trim();
        if trimmed.is_empty() {
            return;
        }
        let buf = self
            .recent_stderr
            .entry(session_key.to_string())
            .or_default();
        if buf.last().map(|s| s.as_str()) != Some(trimmed) {
            buf.push(trimmed.to_string());
            if buf.len() > 3 {
                buf.remove(0);
            }
        }
    }

    fn take_exit_detail(&mut self, session_key: &str) -> Option<String> {
        self.recent_stderr
            .remove(session_key)
            .filter(|v| !v.is_empty())
            .map(|v| v.join(" | "))
    }

    fn finalize_streaming_items(items: &mut [ChatItem]) {
        for it in items.iter_mut() {
            match it {
                ChatItem::Assistant { streaming, .. } => *streaming = false,
                ChatItem::ToolCall { running, .. } => *running = false,
                _ => {}
            }
        }
    }

    /// Route an RPC event from ANY parallel session (active or background!).
    pub fn handle_rpc_event_for(&mut self, session_key: &str, ev: RpcEvent) {
        if session_key == self.active_session_key {
            self.handle_rpc_event(ev);
            return;
        }
        // Background parallel session update!
        let mut notify_msg: Option<String> = None;
        let mut queued_perm: Option<QueuedPermission> = None;
        let mut prune_perms = false;
        let mut bg_stderr: Option<String> = None;
        let mut bg_exited: Option<(String, Option<i32>)> = None;
        if let Some(bg) = self.live_sessions.iter_mut().find(|s| s.key == session_key) {
            match ev {
                RpcEvent::State(st) => {
                    bg.pi_state = st;
                    self.recent_stderr.remove(session_key);
                }
                RpcEvent::BackendModel(model_id) => {
                    bg.pi_state.model = Some(ModelInfo {
                        id: model_id.clone(),
                        name: model_id,
                        provider: bg.backend.badge().to_string(),
                        reasoning: true,
                        context_window: 0,
                        max_tokens: 0,
                    });
                }
                RpcEvent::AgentStart => {
                    bg.is_streaming = true;
                    self.recent_stderr.remove(session_key);
                }
                RpcEvent::AgentEnd => {
                    bg.is_streaming = false;
                    bg.unread_done = true;
                    bg.waiting_permission = false;
                    prune_perms = true;
                    Self::finalize_streaming_items(&mut bg.items);
                    Self::persist_live_session(bg);
                    let title = bg.title.clone();
                    if self.config.notify_on_complete {
                        notify_msg = Some(format!("agent-tui: Finished {title}"));
                    }
                }
                RpcEvent::PermissionRequest {
                    request_id,
                    tool_name,
                    detail,
                    allow_option_id,
                } => {
                    bg.waiting_permission = true;
                    notify_msg = Some(format!(
                        "agent-tui: Approval needed in {} ({tool_name})",
                        bg.title
                    ));
                    queued_perm = Some(QueuedPermission {
                        session_key: bg.key.clone(),
                        session_title: bg.title.clone(),
                        backend: bg.backend,
                        request_id,
                        tool_name,
                        detail,
                        allow_option_id,
                    });
                }
                RpcEvent::BackendSessionId(sid) => {
                    bg.backend_sessions.insert(bg.backend, sid.clone());
                    bg.backend_session_id = Some(sid);
                    Self::persist_live_session(bg);
                }
                RpcEvent::AssistantMessageStart => {
                    bg.items.push(ChatItem::Assistant {
                        thinking: String::new(),
                        thinking_expanded: false,
                        text: String::new(),
                        streaming: true,
                    });
                }
                RpcEvent::ThinkingDelta(d) => {
                    if let Some(ChatItem::Assistant { thinking, .. }) = bg.items.last_mut() {
                        thinking.push_str(&d);
                    } else {
                        bg.items.push(ChatItem::Assistant {
                            thinking: d,
                            thinking_expanded: false,
                            text: String::new(),
                            streaming: true,
                        });
                    }
                }
                RpcEvent::TextDelta(d) => {
                    if let Some(ChatItem::Assistant { text, .. }) = bg.items.last_mut() {
                        text.push_str(&d);
                    } else {
                        bg.items.push(ChatItem::Assistant {
                            thinking: String::new(),
                            thinking_expanded: false,
                            text: d,
                            streaming: true,
                        });
                    }
                }
                RpcEvent::ToolStart {
                    tool_call_id,
                    tool_name,
                    args,
                } => {
                    if let Some(ChatItem::Assistant { streaming, .. }) = bg.items.last_mut() {
                        *streaming = false;
                    }
                    bg.items.push(ChatItem::ToolCall {
                        id: tool_call_id,
                        name: tool_name,
                        args,
                        output: String::new(),
                        is_error: false,
                        running: true,
                        duration_ms: None,
                        expanded: false,
                    });
                }
                RpcEvent::ToolUpdate {
                    tool_call_id,
                    tool_name,
                    output,
                } => {
                    if let Some(ChatItem::ToolCall {
                        output: out_ref, ..
                    }) = Self::find_tool_call_mut(&mut bg.items, &tool_call_id, &tool_name)
                    {
                        *out_ref = output;
                    }
                }
                RpcEvent::ToolEnd {
                    tool_call_id,
                    tool_name,
                    output,
                    is_error,
                    duration_ms,
                } => {
                    if let Some(ChatItem::ToolCall {
                        output: o,
                        is_error: e,
                        running,
                        duration_ms: d,
                        ..
                    }) = Self::find_tool_call_mut(&mut bg.items, &tool_call_id, &tool_name)
                    {
                        *o = output;
                        *e = is_error;
                        *running = false;
                        *d = duration_ms;
                    } else {
                        bg.items.push(ChatItem::ToolCall {
                            id: tool_call_id,
                            name: tool_name,
                            args: Value::Null,
                            output,
                            is_error,
                            running: false,
                            duration_ms,
                            expanded: false,
                        });
                    }
                }
                RpcEvent::AssistantMessageEnd {
                    usage,
                    error_message,
                } => {
                    if let Some(ChatItem::Assistant { streaming, .. }) = bg.items.last_mut() {
                        *streaming = false;
                    }
                    if let Some(mut u) = usage {
                        if u.total == 0 {
                            u.total = u.input.saturating_add(u.output);
                        }
                        if u.total > 0 {
                            bg.total_tokens = u;
                        }
                    }
                    if let Some(err) = error_message {
                        if !err.is_empty() {
                            bg.items.push(ChatItem::System {
                                text: err,
                                is_error: true,
                            });
                        }
                    }
                }
                RpcEvent::Stderr(msg) => {
                    bg_stderr = Some(msg.clone());
                    bg.items.push(ChatItem::System {
                        text: format!("{}: {msg}", bg.backend.badge()),
                        is_error: true,
                    });
                }
                RpcEvent::ProcessExited(code) => {
                    bg.is_streaming = false;
                    bg.waiting_permission = false;
                    prune_perms = true;
                    Self::finalize_streaming_items(&mut bg.items);
                    bg_exited = Some((bg.backend.label().to_string(), code));
                }
                _ => {}
            }
        }
        if let Some(msg) = bg_stderr {
            self.record_stderr(session_key, &msg);
        }
        if let Some((label, code)) = bg_exited {
            let detail = self.take_exit_detail(session_key);
            let text = match detail {
                Some(d) => format!("{label} exited ({code:?}): {d}"),
                None => format!("{label} exited ({code:?})"),
            };
            if let Some(bg) = self.live_sessions.iter_mut().find(|s| s.key == session_key) {
                bg.items.push(ChatItem::System {
                    text,
                    is_error: true,
                });
                Self::persist_live_session(bg);
            }
        }
        if prune_perms {
            self.pending_permissions
                .retain(|p| p.session_key != session_key);
        }
        if let Some(perm) = queued_perm {
            let dup = self
                .pending_permissions
                .iter()
                .any(|p| p.session_key == perm.session_key && p.request_id == perm.request_id);
            if !dup {
                self.pending_permissions.push(perm);
            }
        }
        if let Some(msg) = notify_msg {
            self.pending_actions.push(PendingAction::Notify(msg));
        }
    }

    pub fn ensure_terminal(&mut self) {
        let alive = self
            .terminal
            .as_ref()
            .map(|t| t.is_alive() && t.cwd == self.cwd)
            .unwrap_or(false);
        if !alive {
            let rows = self.hits.inspector_rect.height.saturating_sub(6).max(12);
            let cols = self.hits.inspector_rect.width.saturating_sub(3).max(32);
            match EmbeddedTerminal::spawn(&self.cwd, rows, cols) {
                Ok(term) => self.terminal = Some(term),
                Err(e) => self.toast(format!("Terminal spawn failed: {e}")),
            }
        }
    }

    pub fn hover_tooltip(&self) -> Option<&'static str> {
        let (x, y) = self.hover_pos?;
        let hit = |r: Rect| {
            r.width > 0
                && r.height > 0
                && x >= r.x
                && x < r.x + r.width
                && y >= r.y
                && y < r.y + r.height
        };
        if let Some(lx) = self.hits.left_divider_x {
            if x.abs_diff(lx) <= 1 && y >= self.hits.sidebar_rect.y {
                return Some("Drag left/right to resize Sessions Sidebar");
            }
        }
        if let Some(rx) = self.hits.right_divider_x {
            if x.abs_diff(rx) <= 1 && y >= self.hits.inspector_rect.y {
                return Some("Drag left/right to resize Review / Preview / Terminal pane");
            }
        }
        if let Some(cy) = self.hits.center_divider_y {
            if y == cy
                && x >= self.hits.chat_rect.x
                && x < self.hits.chat_rect.x + self.hits.chat_rect.width
            {
                return Some("Drag up/down to resize Chat vs Composer");
            }
        }
        if let Some(iy) = self.hits.inspector_divider_y {
            if y == iy
                && x >= self.hits.inspector_rect.x
                && x < self.hits.inspector_rect.x + self.hits.inspector_rect.width
            {
                return Some("Drag up/down to resize File List vs Preview");
            }
        }
        if hit(self.hits.backend_pill) || hit(self.hits.backend_badge) {
            return Some("Click to switch the agent CLI for this conversation");
        }
        if hit(self.hits.mode_pill) {
            return Some("Click or Shift+Tab to cycle Mode: Agent (full tools) / Plan / Ask");
        }
        if hit(self.hits.model_pill) {
            return Some("Click or Alt+M to switch LLM model");
        }
        if hit(self.hits.thinking_pill) {
            return Some("Click or Ctrl+T to cycle reasoning effort (off/minimal/low/medium/high)");
        }
        if hit(self.hits.send_pill) {
            return Some("Click or Enter to send prompt (or Stop while running)");
        }
        if hit(self.hits.tab_diffs) {
            return Some("Git Diffs — click a file to preview, d/Enter for full delta");
        }
        if hit(self.hits.tab_files) {
            return Some("Files — rich inline preview (bat/glow/duckdb/chafa/ouch)");
        }
        if hit(self.hits.tab_tools) {
            return Some("Tools — chronological tool calls & full outputs");
        }
        if hit(self.hits.tab_terminal) {
            return Some("Interactive login bash terminal in current workspace");
        }
        if hit(self.hits.yazi_btn) {
            return Some("Launch yazi file manager in workspace (Enter picks @file)");
        }
        if hit(self.hits.mouse_toggle_btn) {
            return Some("Toggle Mouse Capture (F9) — turn OFF for native click-drag copy & right-click paste");
        }
        if hit(self.hits.perm_badge_btn) {
            return Some(
                "Click or Ctrl+K to cycle Permission Policy: Turbo (Full Auto) / Ask / Read-Only",
            );
        }
        if hit(self.hits.customize_btn) {
            return Some("Open Customizations: Rules, MCP, Extensions & Themes (F6)");
        }
        if hit(self.hits.help_btn) {
            return Some("Keyboard & Mouse shortcuts (F1)");
        }
        if self.hits.chat_copy_btns.iter().any(|(r, _)| hit(*r)) {
            return Some("Copy message to local desktop clipboard (OSC 52)");
        }
        if hit(self.hits.chat_rect) {
            return Some("Drag to select conversation text and copy it");
        }
        if self
            .hits
            .sidebar_project_add_btns
            .iter()
            .any(|(r, _)| hit(*r))
        {
            return Some("Start a new conversation in this project");
        }
        if self.hits.sidebar_archive_btns.iter().any(|(r, _)| hit(*r)) {
            return Some("Archive conversation (removes from sidebar)");
        }
        if self.hits.sidebar_menu_btns.iter().any(|(r, _)| hit(*r)) {
            return Some("Conversation options (Rename / Archive)");
        }
        if self.hits.sidebar_remove_btns.iter().any(|(r, _)| hit(*r)) {
            return Some("Remove project from sidebar (does not delete files on disk)");
        }
        None
    }

    pub fn open_customizations(&mut self) {
        self.customizations = scan_customizations(&self.cwd);
        self.modal = ActiveModal::Customizations {
            tab: CustomTab::Rules,
            selected: 0,
        };
    }

    pub fn delete_prev_word(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let before = &self.input[..self.cursor];
        let trimmed_end = before.trim_end_matches(char::is_whitespace).len();
        let new_pos = before[..trimmed_end]
            .char_indices()
            .rfind(|&(_, c)| c.is_whitespace())
            .map(|(i, c)| i + c.len_utf8())
            .unwrap_or(0);
        self.input.drain(new_pos..self.cursor);
        self.cursor = new_pos;
        self.composer_select = None;
        self.update_completions();
    }

    pub fn clear_input(&mut self) {
        self.input.clear();
        self.cursor = 0;
        self.composer_select = None;
        self.completion_items.clear();
        self.completion_trigger = None;
    }

    pub fn history_up(&mut self) {
        if self.prompt_history.is_empty() {
            return;
        }
        let next = match self.history_idx {
            None => self.prompt_history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_idx = Some(next);
        self.input = self.prompt_history[next].clone();
        self.cursor = self.input.len();
        self.composer_select = None;
        self.update_completions();
    }

    pub fn history_down(&mut self) {
        let Some(i) = self.history_idx else {
            return;
        };
        if i + 1 >= self.prompt_history.len() {
            self.history_idx = None;
            self.input.clear();
            self.cursor = 0;
        } else {
            self.history_idx = Some(i + 1);
            self.input = self.prompt_history[i + 1].clone();
            self.cursor = self.input.len();
        }
        self.composer_select = None;
        self.update_completions();
    }

    pub fn toast(&mut self, msg: impl Into<String>) {
        self.status_toast = Some((msg.into(), Instant::now()));
    }

    pub fn current_toast(&self) -> Option<&str> {
        self.status_toast.as_ref().and_then(|(msg, ts)| {
            if ts.elapsed().as_secs() < 4 {
                Some(msg.as_str())
            } else {
                None
            }
        })
    }

    pub fn current_model_name(&self) -> String {
        self.pi_state
            .model
            .as_ref()
            .map(|m| m.display_name().to_string())
            .unwrap_or_else(|| "connecting…".to_string())
    }

    pub fn current_thinking_label(&self) -> &str {
        if self.pi_state.thinking_level.is_empty() {
            "off"
        } else {
            &self.pi_state.thinking_level
        }
    }

    pub fn context_window(&self) -> u64 {
        self.pi_state
            .model
            .as_ref()
            .map(|m| m.context_window)
            .unwrap_or(0)
    }

    pub fn refresh_git_and_files(&mut self) {
        self.git = collect_git_snapshot(&self.cwd);
        if self.selected_diff_file >= self.git.files.len() {
            self.selected_diff_file = 0;
            self.selected_diff_hunk = 0;
        } else if let Some(f) = self.git.files.get(self.selected_diff_file) {
            let hunk_cnt = f.diff_lines.iter().filter(|l| l.starts_with("@@")).count();
            if self.selected_diff_hunk >= hunk_cnt {
                self.selected_diff_hunk = hunk_cnt.saturating_sub(1);
            }
        }
        self.workspace_files = scan_workspace_files(&self.cwd, 500);
        if self.selected_file >= self.workspace_files.len() {
            self.selected_file = 0;
        }
        self.file_preview_path.clear();
        self.load_selected_file_preview();
    }

    pub fn refresh_sessions(&mut self) {
        let prev_collapsed: Vec<PathBuf> = self
            .workspaces
            .iter()
            .filter(|w| w.collapsed)
            .map(|w| w.cwd.clone())
            .collect();
        let mut groups = scan_workspace_groups(
            &self.config.pinned_workspaces,
            &self.config.archived_sessions,
            &self.config.custom_titles,
        );
        for g in &mut groups {
            if prev_collapsed.contains(&g.cwd) {
                g.collapsed = true;
            }
        }
        self.workspaces = groups;
    }

    pub fn visible_sidebar_rows(&self) -> Vec<SidebarRow> {
        let mut rows = vec![
            SidebarRow::NewConversation,
            SidebarRow::Automations,
            SidebarRow::Customizations,
            SidebarRow::ProjectsHeader,
        ];
        let filter = self.sidebar_filter.to_lowercase();
        for (gi, g) in self.workspaces.iter().enumerate() {
            let group_matches = filter.is_empty() || g.label.to_lowercase().contains(&filter);
            let mut seen_live_ids: Vec<String> = Vec::new();
            let live_for_group: Vec<usize> = self
                .live_sessions
                .iter()
                .enumerate()
                .filter(|(_, ls)| {
                    if !ls.unified_id.is_empty()
                        && seen_live_ids.iter().any(|id| id == &ls.unified_id)
                    {
                        return false;
                    }
                    let show = ls.cwd == g.cwd
                        && (filter.is_empty()
                            || group_matches
                            || ls.title.to_lowercase().contains(&filter));
                    if show && !ls.unified_id.is_empty() {
                        seen_live_ids.push(ls.unified_id.clone());
                    }
                    show
                })
                .map(|(li, _)| li)
                .collect();
            let matching_sessions: Vec<usize> = g
                .sessions
                .iter()
                .enumerate()
                .filter(|(_, s)| {
                    // Avoid showing a saved session twice if it is already the open chat
                    let already_live = self.saved_session_already_open(&g.cwd, &s.id, &s.path);
                    !already_live
                        && (filter.is_empty()
                            || group_matches
                            || s.title.to_lowercase().contains(&filter))
                })
                .map(|(si, _)| si)
                .collect();

            if !filter.is_empty()
                && !group_matches
                && live_for_group.is_empty()
                && matching_sessions.is_empty()
            {
                continue;
            }
            rows.push(SidebarRow::Workspace { group_idx: gi });
            if !g.collapsed || !filter.is_empty() {
                for li in live_for_group {
                    rows.push(SidebarRow::LiveSession { live_idx: li });
                }
                for si in matching_sessions {
                    rows.push(SidebarRow::Session {
                        group_idx: gi,
                        session_idx: si,
                    });
                }
            }
        }
        rows
    }

    pub fn handle_rpc_event(&mut self, ev: RpcEvent) {
        match ev {
            RpcEvent::State(state) => {
                // Only update streaming true->false from explicit AgentEnd/ProcessExited so a
                // stale get_state reply never flips a newly started turn back to idle.
                if state.is_streaming {
                    self.is_streaming = true;
                }
                self.is_compacting = state.is_compacting;
                if let Some(ref sf) = state.session_file {
                    self.active_session_path = Some(PathBuf::from(sf));
                }
                self.pi_state = state;
                self.recent_stderr.remove(&self.active_session_key);
                self.link_open_session_to_disk();
            }
            RpcEvent::Models(models) => {
                self.models_by_backend.insert(self.backend, models.clone());
                self.models = models;
            }
            RpcEvent::Commands(cmds) => {
                self.pi_commands = cmds;
            }
            RpcEvent::BackendModel(model_id) => {
                let matched = self
                    .models_for_backend(self.backend)
                    .iter()
                    .find(|m| m.id == model_id)
                    .cloned()
                    .unwrap_or_else(|| ModelInfo {
                        id: model_id.clone(),
                        name: model_id,
                        provider: self.backend.badge().to_string(),
                        reasoning: true,
                        context_window: 0,
                        max_tokens: 0,
                    });
                self.pi_state.model = Some(matched);
            }
            RpcEvent::CommandResponse {
                command,
                success,
                error,
                ..
            } => {
                if !success {
                    let msg = error.unwrap_or_else(|| format!("{command} failed"));
                    self.toast(format!("Error: {msg}"));
                    self.items.push(ChatItem::System {
                        text: format!("[{command}] {msg}"),
                        is_error: true,
                    });
                } else {
                    match command.as_str() {
                        "set_model" | "set_thinking_level" | "new_session" | "switch_session"
                        | "set_session_name" => {
                            self.pending_actions.push(PendingAction::RefreshState);
                        }
                        "compact" => {
                            self.toast("Session compacted");
                            self.pending_actions.push(PendingAction::RefreshState);
                        }
                        _ => {}
                    }
                }
            }
            RpcEvent::AgentStart => {
                self.is_streaming = true;
                self.turn_may_edit = false;
                self.chat_auto_scroll = true;
                self.recent_stderr.remove(&self.active_session_key);
            }
            RpcEvent::AgentEnd => {
                self.is_streaming = false;
                Self::finalize_streaming_items(&mut self.items);
                if let Some(ls) = self
                    .live_sessions
                    .iter_mut()
                    .find(|s| s.key == self.active_session_key)
                {
                    ls.is_streaming = false;
                }
                self.persist_active_session();
                if self.config.notify_on_complete && !self.items.is_empty() {
                    let label = self
                        .cwd
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "session".to_string());
                    self.pending_actions.push(PendingAction::Notify(format!(
                        "agent-tui: Turn finished in {label}"
                    )));
                }
                if self.turn_may_edit {
                    self.refresh_git_and_files();
                }
                self.turn_may_edit = false;
                self.refresh_sessions();
                self.pending_actions.push(PendingAction::RefreshState);
            }
            RpcEvent::BackendSessionId(sid) => {
                self.backend_sessions.insert(self.backend, sid.clone());
                if self.active_backend_session_id.as_deref() != Some(sid.as_str()) {
                    self.active_backend_session_id = Some(sid);
                    self.persist_active_session();
                }
            }
            RpcEvent::ThoughtLevels { levels, current } => {
                self.agy_thought_levels = Some(levels);
                if !current.is_empty() {
                    self.pi_state.thinking_level = current;
                } else if matches!(self.backend, BackendKind::Agy | BackendKind::OpenCode) {
                    self.pi_state.thinking_level.clear();
                }
            }
            RpcEvent::BackendMode(mode) => {
                self.agent_mode = match mode.as_str() {
                    "plan" => AgentMode::Plan,
                    _ => AgentMode::Agent,
                };
            }
            RpcEvent::PermissionRequest {
                request_id,
                tool_name,
                detail,
                allow_option_id,
            } => {
                if matches!(self.modal, ActiveModal::PermissionPrompt { .. }) {
                    let dup = self.pending_permissions.iter().any(|p| {
                        p.session_key == self.active_session_key && p.request_id == request_id
                    });
                    if !dup {
                        let session_title = self
                            .live_sessions
                            .iter()
                            .find(|s| s.key == self.active_session_key)
                            .map(|s| s.title.clone())
                            .unwrap_or_else(|| "Current Session".to_string());
                        if let Some(ls) = self
                            .live_sessions
                            .iter_mut()
                            .find(|s| s.key == self.active_session_key)
                        {
                            ls.waiting_permission = true;
                        }
                        self.pending_permissions.push(QueuedPermission {
                            session_key: self.active_session_key.clone(),
                            session_title,
                            backend: self.backend,
                            request_id,
                            tool_name,
                            detail,
                            allow_option_id,
                        });
                    }
                } else {
                    self.modal = ActiveModal::PermissionPrompt {
                        request_id,
                        tool_name,
                        detail,
                        allow_option_id,
                    };
                }
            }
            RpcEvent::TurnStart => {}
            RpcEvent::TurnEnd => {
                if let Some(ChatItem::Assistant { streaming, .. }) = self.items.last_mut() {
                    *streaming = false;
                }
            }
            RpcEvent::AssistantMessageStart => {
                self.items.push(ChatItem::Assistant {
                    thinking: String::new(),
                    thinking_expanded: self.config.auto_expand_thinking,
                    text: String::new(),
                    streaming: true,
                });
            }
            RpcEvent::ThinkingDelta(delta) => {
                if let Some(ChatItem::Assistant { thinking, .. }) = self.items.last_mut() {
                    thinking.push_str(&delta);
                } else {
                    self.items.push(ChatItem::Assistant {
                        thinking: delta,
                        thinking_expanded: self.config.auto_expand_thinking,
                        text: String::new(),
                        streaming: true,
                    });
                }
            }
            RpcEvent::TextDelta(delta) => {
                if let Some(ChatItem::Assistant { text, .. }) = self.items.last_mut() {
                    text.push_str(&delta);
                } else {
                    self.items.push(ChatItem::Assistant {
                        thinking: String::new(),
                        thinking_expanded: self.config.auto_expand_thinking,
                        text: delta,
                        streaming: true,
                    });
                }
            }
            RpcEvent::AssistantMessageEnd {
                usage,
                error_message,
            } => {
                if let Some(ChatItem::Assistant { streaming, .. }) = self.items.last_mut() {
                    *streaming = false;
                }
                if let Some(mut u) = usage {
                    if u.total == 0 {
                        u.total = u.input.saturating_add(u.output);
                    }
                    if u.total > 0 {
                        self.total_tokens = u;
                    }
                }
                if let Some(err) = error_message {
                    if !err.is_empty() {
                        self.items.push(ChatItem::System {
                            text: err,
                            is_error: true,
                        });
                    }
                }
            }
            RpcEvent::ToolStart {
                tool_call_id,
                tool_name,
                args,
            } => {
                if let Some(ChatItem::Assistant { streaming, .. }) = self.items.last_mut() {
                    *streaming = false;
                }
                if tool_may_edit_files(&tool_name, &args) {
                    self.turn_may_edit = true;
                }
                self.items.push(ChatItem::ToolCall {
                    id: tool_call_id,
                    name: tool_name,
                    args,
                    output: String::new(),
                    is_error: false,
                    running: true,
                    duration_ms: None,
                    expanded: self.config.auto_expand_tools,
                });
            }
            RpcEvent::ToolUpdate {
                tool_call_id,
                tool_name,
                output,
            } => {
                if let Some(ChatItem::ToolCall {
                    output: out_ref, ..
                }) = Self::find_tool_call_mut(&mut self.items, &tool_call_id, &tool_name)
                {
                    *out_ref = output;
                }
            }
            RpcEvent::ToolEnd {
                tool_call_id,
                tool_name,
                output,
                is_error,
                duration_ms,
            } => {
                let completed_may_edit = if let Some(ChatItem::ToolCall {
                    name,
                    args,
                    output: out_ref,
                    is_error: err_ref,
                    running,
                    duration_ms: dur,
                    ..
                }) =
                    Self::find_tool_call_mut(&mut self.items, &tool_call_id, &tool_name)
                {
                    let may_edit = tool_may_edit_files(name, args);
                    *out_ref = output;
                    *err_ref = is_error;
                    *running = false;
                    *dur = duration_ms;
                    may_edit
                } else {
                    let may_edit = tool_may_edit_files(&tool_name, &Value::Null);
                    if may_edit {
                        self.turn_may_edit = true;
                    }
                    self.items.push(ChatItem::ToolCall {
                        id: tool_call_id,
                        name: tool_name,
                        args: Value::Null,
                        output,
                        is_error,
                        running: false,
                        duration_ms,
                        expanded: false,
                    });
                    may_edit
                };
                if completed_may_edit {
                    self.refresh_git_and_files();
                }
            }
            RpcEvent::CompactionStart => {
                self.is_compacting = true;
                self.toast("Compacting context…");
            }
            RpcEvent::CompactionEnd => {
                self.is_compacting = false;
                self.toast("Context compacted");
            }
            RpcEvent::Stderr(msg) => {
                let key = self.active_session_key.clone();
                self.record_stderr(&key, &msg);
                self.toast(format!("{}: {msg}", self.backend.badge()));
            }
            RpcEvent::ProcessExited(code) => {
                self.is_streaming = false;
                Self::finalize_streaming_items(&mut self.items);
                self.pending_permissions
                    .retain(|p| p.session_key != self.active_session_key);
                if matches!(self.modal, ActiveModal::PermissionPrompt { .. }) {
                    self.modal = ActiveModal::None;
                }
                if let Some(ls) = self
                    .live_sessions
                    .iter_mut()
                    .find(|s| s.key == self.active_session_key)
                {
                    ls.is_streaming = false;
                    ls.waiting_permission = false;
                }
                let key = self.active_session_key.clone();
                let detail = self.take_exit_detail(&key);
                let text = match detail {
                    Some(d) => format!("{} exited ({code:?}): {d}", self.backend.label()),
                    None => format!("{} exited ({code:?})", self.backend.label()),
                };
                self.items.push(ChatItem::System {
                    text,
                    is_error: true,
                });
            }
        }
    }

    pub fn submit_composer(&mut self) {
        let raw = self.input.trim().to_string();
        if raw.is_empty() {
            return;
        }
        self.input.clear();
        self.cursor = 0;
        self.composer_select = None;
        self.history_idx = None;
        self.completion_items.clear();
        self.completion_trigger = None;

        // Forward all slash commands directly to the active agent.
        // Only Pi's native `/compact` uses a dedicated RPC method rather than `prompt`.
        if self.backend == BackendKind::Pi {
            if let Some(cmd_line) = raw.strip_prefix('/') {
                let cmd = cmd_line.split_whitespace().next().unwrap_or("").trim();
                if cmd == "compact" {
                    self.pending_actions.push(PendingAction::Compact);
                    self.toast("Compacting session…");
                    return;
                }
            }
        }

        self.send_prompt_text(raw, true);
    }

    /// Build a compact UTF-8-safe conversation handoff briefing when switching agent backends.
    pub fn build_handoff_prefix(&self, handoff: &HandoffContext) -> Option<String> {
        let start = handoff.from_item_idx.min(self.items.len());
        let slice = &self.items[start..];
        let mut entries: Vec<String> = Vec::new();
        for item in slice {
            match item {
                ChatItem::User { text } => {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        entries.push(format!(
                            "User: {}",
                            crate::pi::sessions::truncate_chars(trimmed, 800)
                        ));
                    }
                }
                ChatItem::Assistant { text, .. } => {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        entries.push(format!(
                            "Assistant: {}",
                            crate::pi::sessions::truncate_chars(trimmed, 1200)
                        ));
                    }
                }
                ChatItem::ToolCall { name, is_error, .. } => {
                    let status = if *is_error { "error" } else { "ok" };
                    entries.push(format!("Tool: {name} ({status})"));
                }
                ChatItem::System { .. } => {}
            }
        }
        if entries.is_empty() {
            return None;
        }

        const MAX_HANDOFF_BYTES: usize = 7800;
        let header = format!(
            "[CONVERSATION HANDOFF from {} — continue seamlessly without asking the user to repeat prior context]",
            handoff.from_backend.label()
        );
        let footer = "[END HANDOFF — User's new message follows]";

        let mut git_note = String::new();
        if !self.git.files.is_empty() {
            let paths: Vec<&str> = self
                .git
                .files
                .iter()
                .take(15)
                .map(|f| f.path.as_str())
                .collect();
            git_note = format!("Modified files: {}", paths.join(", "));
            if self.git.files.len() > 15 {
                git_note.push_str(&format!(" (+{} more)", self.git.files.len() - 15));
            }
        }

        let mut reserved = header.len() + footer.len() + 4;
        if !git_note.is_empty() {
            reserved += git_note.len() + 1;
        }
        let budget = MAX_HANDOFF_BYTES.saturating_sub(reserved);

        // Prefer the most recent turns if the conversation exceeds the handoff budget.
        let mut selected_rev = Vec::new();
        let mut used = 0usize;
        for line in entries.iter().rev() {
            let needed = line.len() + 1;
            if used + needed > budget && !selected_rev.is_empty() {
                break;
            }
            if needed <= budget {
                used += needed;
                selected_rev.push(line.as_str());
            } else {
                // Single oversized turn: keep trailing or leading slice cleanly on char boundary.
                let mut end = budget;
                while end > 0 && !line.is_char_boundary(end) {
                    end -= 1;
                }
                if end > 0 {
                    selected_rev.push(&line[..end]);
                }
                break;
            }
        }
        selected_rev.reverse();

        let mut out = String::new();
        out.push_str(&header);
        out.push('\n');
        for line in selected_rev {
            out.push_str(line);
            out.push('\n');
        }
        if !git_note.is_empty() {
            out.push_str(&git_note);
            out.push('\n');
        }
        out.push_str(footer);
        Some(out)
    }

    fn has_standalone_token(text: &str, token: &str) -> bool {
        let mut start = 0;
        while let Some(rel) = text[start..].find(token) {
            let idx = start + rel;
            let before_ok = idx == 0
                || text[..idx]
                    .chars()
                    .next_back()
                    .map(char::is_whitespace)
                    .unwrap_or(true);
            let after_idx = idx + token.len();
            let after_ok = after_idx >= text.len()
                || text[after_idx..]
                    .chars()
                    .next()
                    .map(|c| c.is_whitespace() || matches!(c, ',' | '.' | ':' | ')' | ']'))
                    .unwrap_or(true);
            if before_ok && after_ok {
                return true;
            }
            start = after_idx;
        }
        false
    }

    /// Expand virtual context mentions (`@diff`, `@terminal`) into structured context blocks
    /// on outbound prompts while leaving the UI chat bubble concise.
    pub fn expand_context_mentions(&self, text: &str) -> String {
        let mut out = text.to_string();
        if Self::has_standalone_token(text, "@diff") {
            let diff = crate::git::working_tree_diff(&self.cwd, 6000);
            if diff.is_empty() {
                out.push_str("\n\n<git_diff>\n(working tree clean)\n</git_diff>");
            } else {
                out.push_str(&format!("\n\n<git_diff>\n{diff}\n</git_diff>"));
            }
        }
        if Self::has_standalone_token(text, "@terminal") {
            let term_out = self
                .terminal
                .as_ref()
                .map(|t| t.screen_text_tail(60))
                .unwrap_or_default();
            if term_out.is_empty() {
                out.push_str(
                    "\n\n<terminal_output>\n(terminal empty or not opened)\n</terminal_output>",
                );
            } else {
                out.push_str(&format!(
                    "\n\n<terminal_output>\n{term_out}\n</terminal_output>"
                ));
            }
        }
        out
    }

    pub fn send_prompt_text(&mut self, raw: String, record_history: bool) {
        if raw.trim().is_empty() {
            return;
        }

        // Guard against steering on backends that do not support steering while streaming.
        if self.is_streaming && !self.backend.capabilities().supports_steer {
            self.toast(format!(
                "{} is still running — wait for turn to finish or press Esc to stop",
                self.backend.badge()
            ));
            // Restore input if this was an interactive user submission so text is not lost.
            if record_history && self.input.is_empty() {
                self.input = raw;
                self.cursor = self.input.len();
            }
            return;
        }

        // Carry over cross-agent context on the first non-slash message after switching backends.
        let handoff_prefix = if !raw.starts_with('/') {
            self.pending_handoff
                .take()
                .and_then(|h| self.build_handoff_prefix(&h))
        } else {
            None
        };

        let expanded = self.expand_context_mentions(&raw);
        // Pi has no session mode, so Plan/Ask is an instruction on that prompt only.
        // Never prepend the banner before a native `/command` so Pi executes the command.
        let mut outbound = if self.backend == BackendKind::Pi && !raw.starts_with('/') {
            match self.agent_mode {
                AgentMode::Agent => expanded.clone(),
                AgentMode::Plan => format!(
                    "[PLAN MODE — Do NOT modify files or run mutating commands. Inspect code and produce a clear step-by-step plan.]\n\n{expanded}"
                ),
                AgentMode::Ask => format!(
                    "[ASK MODE — Answer concisely without modifying files.]\n\n{expanded}"
                ),
            }
        } else {
            expanded
        };
        if let Some(prefix) = handoff_prefix {
            outbound = format!("{prefix}\n\n{outbound}");
        }

        if record_history {
            self.prompt_history.push(raw.clone());
        }
        if !self.is_streaming {
            let tree_oid = crate::git::create_checkpoint(&self.cwd).ok();
            self.checkpoints.push(TurnCheckpoint {
                id: self.checkpoints.len() + 1,
                item_idx: self.items.len(),
                prompt_preview: crate::pi::sessions::truncate_chars(&raw, 60),
                tree_oid,
                timestamp: chrono::Local::now().format("%H:%M:%S").to_string(),
            });
        }
        let pin_dir = self
            .active_worktree_repo
            .clone()
            .unwrap_or_else(|| self.cwd.clone());
        self.pin_workspace(pin_dir);
        self.items.push(ChatItem::User { text: raw });
        self.save_active_session();
        self.persist_active_session();
        self.chat_auto_scroll = true;

        if self.is_streaming {
            self.pending_actions.push(PendingAction::Steer(outbound));
            self.toast("Queued steering message");
        } else {
            self.is_streaming = true;
            self.pending_actions
                .push(PendingAction::SendPrompt(outbound));
        }
    }

    pub fn start_new_session(&mut self) {
        // Do NOT clear `self.items` eagerly here — `PendingAction::NewSession` snapshots
        // and persists the previous conversation first, then resets active state on spawn.
        self.pending_actions.push(PendingAction::NewSession);
        self.focus = FocusPane::Composer;
    }

    pub fn activate_sidebar_row(&mut self, row: SidebarRow) {
        match row {
            SidebarRow::NewConversation => self.open_new_agent_modal(),
            SidebarRow::Automations => self.open_automations(),
            SidebarRow::Customizations => self.open_customizations(),
            SidebarRow::ProjectsHeader => {}
            SidebarRow::Workspace { group_idx } => {
                if let Some(g) = self.workspaces.get_mut(group_idx) {
                    g.collapsed = !g.collapsed;
                }
            }
            SidebarRow::LiveSession { live_idx } => {
                self.switch_to_live_session(live_idx);
            }
            SidebarRow::Session {
                group_idx,
                session_idx,
            } => {
                if let Some(session) = self
                    .workspaces
                    .get(group_idx)
                    .and_then(|g| g.sessions.get(session_idx))
                    .cloned()
                {
                    // Snapshot the conversation we're leaving before this row's
                    // transcript replaces it. Otherwise every click inserts another
                    // copy of the conversation that was just selected.
                    self.save_active_session();
                    self.persist_active_session();
                    if let Some(idx) = self.live_index_for_session(&session) {
                        self.switch_to_live_session(idx);
                        return;
                    }
                    if session.is_unified {
                        match session_store::load_session_file(&session.path) {
                            Ok(saved) => {
                                self.items = Self::from_saved_items(saved.items);
                                self.active_unified_id = saved.id;
                                self.active_backend_session_id = saved.backend_session_id.clone();
                                self.active_session_path = Some(session.path.clone());
                                self.backend = saved.backend;
                                self.is_streaming = false;
                                self.turn_may_edit = false;
                                self.provisional_session_retired = false;
                                self.agy_thought_levels = None;
                                self.pi_commands.clear();
                                self.pi_state = PiState::default();
                                self.total_tokens = TokenUsage::default();
                                self.chat_select = None;
                                self.composer_select = None;
                                if let Some(ref wt) = saved.worktree_path {
                                    if wt.is_dir() {
                                        self.active_worktree_repo = Some(saved.cwd.clone());
                                        self.cwd = wt.clone();
                                    } else {
                                        self.active_worktree_repo = None;
                                        self.cwd = saved.cwd.clone();
                                    }
                                } else {
                                    self.active_worktree_repo = None;
                                    self.cwd = saved.cwd.clone();
                                }
                                self.chat_auto_scroll = true;
                                self.terminal = None;
                                self.sync_active_backend_capabilities();
                                self.refresh_git_and_files();
                                self.pending_actions.push(PendingAction::SwitchSession {
                                    path: session.path,
                                    cwd: self.cwd.clone(),
                                    backend: saved.backend,
                                    is_unified: true,
                                    backend_session_id: saved.backend_session_id,
                                    worktree_path: saved.worktree_path,
                                    model_id: saved.model_id,
                                });
                                self.toast(format!(
                                    "Resumed [{}]: {}",
                                    saved.backend.badge(),
                                    session.title
                                ));
                                self.focus = FocusPane::Composer;
                            }
                            Err(e) => self.toast(format!("Load failed: {e}")),
                        }
                    } else {
                        let loaded = load_session_items(&session.path);
                        self.items = loaded
                            .into_iter()
                            .map(|it| match it {
                                LoadedItem::User { text } => ChatItem::User { text },
                                LoadedItem::Assistant { thinking, text } => ChatItem::Assistant {
                                    thinking,
                                    thinking_expanded: false,
                                    text,
                                    streaming: false,
                                },
                                LoadedItem::ToolCall {
                                    id,
                                    name,
                                    args,
                                    output,
                                    is_error,
                                } => ChatItem::ToolCall {
                                    id,
                                    name,
                                    args,
                                    output,
                                    is_error,
                                    running: false,
                                    duration_ms: None,
                                    expanded: false,
                                },
                            })
                            .collect();
                        self.active_session_path = Some(session.path.clone());
                        self.backend = BackendKind::Pi;
                        self.is_streaming = false;
                        self.turn_may_edit = false;
                        self.provisional_session_retired = false;
                        self.agy_thought_levels = None;
                        self.pi_commands.clear();
                        self.pi_state = PiState::default();
                        self.total_tokens = TokenUsage::default();
                        self.chat_select = None;
                        self.composer_select = None;
                        self.terminal = None;
                        if let Some(ref wt) = session.worktree_path {
                            if wt.is_dir() {
                                self.active_worktree_repo = Some(session.cwd.clone());
                                self.cwd = wt.clone();
                            } else {
                                self.active_worktree_repo = None;
                                self.cwd = session.cwd.clone();
                            }
                        } else {
                            self.active_worktree_repo = None;
                            self.cwd = session.cwd.clone();
                        }
                        self.active_unified_id = if session.id.is_empty() {
                            session.path.display().to_string()
                        } else {
                            session.id.clone()
                        };
                        self.active_backend_session_id = Some(session.path.display().to_string());
                        self.chat_auto_scroll = true;
                        self.sync_active_backend_capabilities();
                        self.refresh_git_and_files();
                        self.pending_actions.push(PendingAction::SwitchSession {
                            path: session.path,
                            cwd: self.cwd.clone(),
                            backend: BackendKind::Pi,
                            is_unified: false,
                            backend_session_id: None,
                            worktree_path: session.worktree_path,
                            model_id: None,
                        });
                        self.toast(format!("Loaded: {}", session.title));
                        self.focus = FocusPane::Composer;
                    }
                }
            }
        }
    }

    pub fn open_checkpoints_modal(&mut self) {
        if self.checkpoints.is_empty() {
            self.toast("No turn checkpoints recorded yet in this conversation");
            return;
        }
        let selected = self.checkpoints.len().saturating_sub(1);
        self.modal = ActiveModal::Checkpoints { selected };
    }

    pub fn rewind_to_checkpoint(&mut self, idx: usize) {
        let Some(cp) = self.checkpoints.get(idx).cloned() else {
            return;
        };
        let mut files_note = "chat only";
        if let Some(ref oid) = cp.tree_oid {
            match crate::git::restore_checkpoint(&self.cwd, oid) {
                Ok(()) => files_note = "files + chat",
                Err(e) => {
                    self.toast(format!("Checkpoint file restore failed: {e}"));
                    return;
                }
            }
        }
        self.items.truncate(cp.item_idx.min(self.items.len()));
        self.checkpoints.truncate(idx);
        if self.is_streaming {
            self.pending_actions.push(PendingAction::Abort);
        }
        self.is_streaming = false;
        if let Some(ls) = self
            .live_sessions
            .iter_mut()
            .find(|s| s.key == self.active_session_key)
        {
            ls.is_streaming = false;
        }
        self.turn_may_edit = false;
        self.chat_select = None;
        self.chat_auto_scroll = true;
        self.pending_handoff = None;
        self.modal = ActiveModal::None;
        self.refresh_git_and_files();
        self.save_active_session();
        self.persist_active_session();
        self.toast(format!("Rewound to checkpoint #{} ({files_note})", cp.id));
    }

    pub fn open_model_picker(&mut self) {
        if let Some(list) = self.models_by_backend.get(&self.backend) {
            if !list.is_empty() && self.models.is_empty() {
                self.models = list.clone();
            }
        }
        let cur_id = self
            .pi_state
            .model
            .as_ref()
            .map(|m| m.id.as_str())
            .unwrap_or("");
        let idx = self
            .models_for_backend(self.backend)
            .iter()
            .position(|m| m.id == cur_id)
            .unwrap_or(0);
        self.modal = ActiveModal::ModelPicker { selected: idx };
    }

    // --- Diff review actions: stage, unstage, discard, commit, inline comment ---

    pub fn toggle_stage_selected_diff(&mut self) {
        let Some(f) = self.git.files.get(self.selected_diff_file).cloned() else {
            return;
        };
        let res = if f.staged && !f.unstaged {
            unstage_file(&self.cwd, &f.path).map(|_| format!("Unstaged {}", f.path))
        } else {
            stage_file(&self.cwd, &f.path).map(|_| format!("Staged {}", f.path))
        };
        match res {
            Ok(msg) => {
                self.refresh_git_and_files();
                self.toast(msg);
            }
            Err(e) => self.toast(format!("{e}")),
        }
    }

    pub fn stage_all_diffs(&mut self) {
        match stage_all(&self.cwd) {
            Ok(()) => {
                self.refresh_git_and_files();
                self.toast("Staged all changes");
            }
            Err(e) => self.toast(format!("{e}")),
        }
    }

    pub fn stage_selected_hunk(&mut self) {
        let Some(f) = self.git.files.get(self.selected_diff_file).cloned() else {
            self.toast("No diff file selected");
            return;
        };
        let hunks = crate::git::file_unstaged_hunks(&self.cwd, &f.path);
        if hunks.is_empty() {
            self.toast(format!("No unstaged hunks in {}", f.path));
            return;
        }
        let Some(idx) = crate::git::select_unstaged_hunk_index(
            &f.diff_lines,
            self.selected_diff_hunk,
            &hunks,
            f.staged,
        ) else {
            self.toast(format!("Selected hunk in {} is already staged", f.path));
            return;
        };
        match crate::git::apply_hunk_patch(&self.cwd, &hunks[idx].patch, true, false) {
            Ok(()) => {
                self.refresh_git_and_files();
                self.toast(format!(
                    "Staged hunk {}/{} of {}",
                    idx + 1,
                    hunks.len(),
                    f.path
                ));
            }
            Err(e) => self.toast(format!("{e}")),
        }
    }

    pub fn discard_selected_hunk(&mut self) {
        let Some(f) = self.git.files.get(self.selected_diff_file).cloned() else {
            self.toast("No diff file selected");
            return;
        };
        let hunks = crate::git::file_unstaged_hunks(&self.cwd, &f.path);
        if hunks.is_empty() {
            self.toast(format!("No unstaged hunks in {}", f.path));
            return;
        }
        let Some(idx) = crate::git::select_unstaged_hunk_index(
            &f.diff_lines,
            self.selected_diff_hunk,
            &hunks,
            f.staged,
        ) else {
            self.toast(format!("Selected hunk in {} is already staged", f.path));
            return;
        };
        match crate::git::apply_hunk_patch(&self.cwd, &hunks[idx].patch, false, true) {
            Ok(()) => {
                self.refresh_git_and_files();
                self.toast(format!(
                    "Discarded hunk {}/{} of {}",
                    idx + 1,
                    hunks.len(),
                    f.path
                ));
            }
            Err(e) => self.toast(format!("{e}")),
        }
    }

    pub fn open_diff_comment_modal(&mut self) {
        let Some(f) = self.git.files.get(self.selected_diff_file).cloned() else {
            self.toast("No diff file selected");
            return;
        };
        let diff_line = f
            .diff_lines
            .get(self.inspector_scroll)
            .or_else(|| f.diff_lines.first())
            .cloned();
        self.modal = ActiveModal::DiffComment {
            file: f.path,
            diff_line,
            input: String::new(),
        };
    }

    pub fn submit_diff_comment(&mut self, file: &str, diff_line: Option<&str>, comment: &str) {
        if comment.trim().is_empty() {
            self.modal = ActiveModal::None;
            return;
        }
        let formatted = format_diff_review_comment(file, diff_line, comment);
        self.modal = ActiveModal::None;
        self.focus = FocusPane::Composer;
        self.cursor = self.input.len();
        if !self.input.is_empty() && !self.input.ends_with('\n') {
            self.insert_str("\n");
        }
        self.insert_str(&formatted);
        self.toast(format!("Added review comment on {file} to composer"));
    }

    pub fn open_git_commit_modal(&mut self) {
        let staged_count = self.git.files.iter().filter(|f| f.staged).count();
        self.modal = ActiveModal::GitCommit {
            message: String::new(),
            staged_count,
        };
    }

    pub fn submit_git_commit(&mut self, message: &str) {
        match git_commit(&self.cwd, message) {
            Ok(summary) => {
                self.modal = ActiveModal::None;
                self.refresh_git_and_files();
                self.toast(format!("Committed: {summary}"));
            }
            Err(e) => {
                self.toast(format!("{e}"));
            }
        }
    }

    pub fn open_discard_diff_modal(&mut self) {
        let Some(f) = self.git.files.get(self.selected_diff_file).cloned() else {
            return;
        };
        self.modal = ActiveModal::ConfirmDiscard {
            file: f.path,
            is_untracked: f.status == "??",
        };
    }

    pub fn confirm_discard_diff(&mut self, file: &str, is_untracked: bool) {
        self.modal = ActiveModal::None;
        match discard_file_changes(&self.cwd, file, is_untracked) {
            Ok(()) => {
                self.refresh_git_and_files();
                self.toast(format!("Discarded changes in {file}"));
            }
            Err(e) => self.toast(format!("{e}")),
        }
    }

    pub fn set_permission_policy(&mut self, policy: PermissionPolicy) {
        let caps = self.backend.capabilities();
        if !caps.supports_permissions() {
            self.toast(format!(
                "{} does not support permission policies",
                self.backend.label()
            ));
            return;
        }
        if !caps.supports_permission(policy) {
            let allowed: Vec<&str> = caps.permissions.iter().map(|p| p.label()).collect();
            self.toast(format!(
                "{} supports: {}",
                self.backend.badge(),
                allowed.join(", ")
            ));
            return;
        }
        self.permission_policy = policy;
        self.pending_actions
            .push(PendingAction::SetPermissionPolicy(policy));
        self.toast(format!(
            "Permission policy: {} ({})",
            policy.label(),
            self.backend.permission_translation(policy)
        ));
    }

    pub fn cycle_permission_policy(&mut self) {
        let caps = self.backend.capabilities();
        if let Some(next) = caps.next_permission(self.permission_policy, true) {
            self.set_permission_policy(next);
        } else {
            self.toast(format!(
                "{} does not support permission policies",
                self.backend.label()
            ));
        }
    }

    pub fn handle_schedule_command(&mut self, arg: &str) {
        let trimmed = arg.trim();
        if trimmed.is_empty() || trimmed == "list" {
            let lines = self.scheduler.summary_lines(Instant::now());
            if lines.is_empty() {
                self.toast("No scheduled tasks. Use ◷ Automations (sidebar) to add one");
            } else {
                let mut msg = String::from("Scheduled tasks:\n");
                for l in &lines {
                    msg.push_str(l);
                    msg.push('\n');
                }
                self.items.push(ChatItem::System {
                    text: msg.trim_end().to_string(),
                    is_error: false,
                });
                self.toast(format!("{} scheduled task(s)", lines.len()));
            }
            return;
        }
        if trimmed == "clear" {
            let n = self.scheduler.clear();
            self.toast(format!("Cleared {n} scheduled task(s)"));
            return;
        }
        if let Some(id_str) = trimmed
            .strip_prefix("cancel ")
            .or_else(|| trimmed.strip_prefix("rm "))
        {
            if let Ok(id) = id_str.trim().trim_start_matches('#').parse::<usize>() {
                if self.scheduler.cancel(id) {
                    self.toast(format!("Cancelled scheduled task #{id}"));
                } else {
                    self.toast(format!("Scheduled task #{id} not found"));
                }
            } else {
                self.toast("Invalid task id");
            }
            return;
        }
        match parse_schedule_spec(trimmed) {
            Ok((dur, recurring, prompt)) => {
                let id = self.scheduler.add(dur, recurring, prompt.clone());
                let kind = if recurring {
                    format!("every {}", format_duration_short(dur))
                } else {
                    format!("in {}", format_duration_short(dur))
                };
                self.toast(format!("⏰ Scheduled #{id} ({kind})"));
                self.items.push(ChatItem::System {
                    text: format!("Scheduled task #{id} ({kind}): {prompt}"),
                    is_error: false,
                });
            }
            Err(e) => self.toast(format!("{e}")),
        }
    }

    /// Check if any scheduled task is due and auto-submit its prompt when the agent is idle.
    pub fn poll_scheduler(&mut self) {
        if self.is_streaming
            || self.scheduler.is_empty()
            || !matches!(self.modal, ActiveModal::None)
        {
            return;
        }
        if let Some((id, prompt, recurring)) = self.scheduler.take_due(Instant::now()) {
            let tag = if recurring { "recurring" } else { "one-shot" };
            self.items.push(ChatItem::System {
                text: format!("⏰ Running scheduled task #{id} ({tag})"),
                is_error: false,
            });
            self.send_prompt_text(prompt, false);
            self.toast(format!("⏰ Triggered scheduled task #{id}"));
        }
    }

    pub fn handle_worktree_command(&mut self, arg: &str) {
        let sub = arg.trim();
        if sub.is_empty() || sub == "list" {
            let wts = list_worktrees(&self.cwd);
            if wts.is_empty() {
                self.toast("Not in a git repository");
                return;
            }
            let mut msg = String::from("Git worktrees:\n");
            for wt in &wts {
                let marker = if wt.path == self.cwd { " (active)" } else { "" };
                msg.push_str(&format!(
                    "  • {} [{}]{}\n",
                    wt.path.display(),
                    wt.branch,
                    marker
                ));
            }
            self.items.push(ChatItem::System {
                text: msg.trim_end().to_string(),
                is_error: false,
            });
            self.toast(format!("{} worktree(s) found", wts.len()));
        } else if sub == "clean" || sub == "clean --force" || sub == "remove" {
            let force = sub.contains("--force");
            let Some(repo_root) = self.active_worktree_repo.clone() else {
                self.toast("Active session is not in a linked worktree");
                return;
            };
            let wt_path = self.cwd.clone();
            match remove_session_worktree(&repo_root, &wt_path, force) {
                Ok(()) => {
                    self.cwd = repo_root.clone();
                    self.active_worktree_repo = None;
                    if let Some(ls) = self
                        .live_sessions
                        .iter_mut()
                        .find(|s| s.key == self.active_session_key)
                    {
                        ls.worktree_path = None;
                        ls.cwd = repo_root;
                    }
                    self.terminal = None;
                    self.refresh_git_and_files();
                    self.pending_actions
                        .push(PendingAction::SwitchActiveBackend(self.backend));
                    self.toast("Removed session worktree & returned to main repo");
                }
                Err(e) => self.toast(format!("{e} (use Ctrl+K → Force-Clean Active Worktree)")),
            }
        } else {
            self.toast("Use Ctrl+K Command Palette for worktree actions");
        }
    }

    fn active_model_id(&self) -> String {
        self.pi_state
            .model
            .as_ref()
            .map(|m| m.id.clone())
            .unwrap_or_default()
    }

    pub fn active_thinking_levels(&self) -> Vec<String> {
        if matches!(self.backend, BackendKind::Agy | BackendKind::OpenCode) {
            if let Some(levels) = &self.agy_thought_levels {
                return levels.clone();
            }
        }
        self.backend
            .thinking_levels_for(&self.active_model_id())
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    }

    pub fn cycle_thinking(&mut self) {
        let levels = self.active_thinking_levels();
        if levels.is_empty() {
            self.toast(format!(
                "{}: thinking is {}",
                self.backend.badge(),
                self.backend.thinking_unavailable_note()
            ));
            return;
        }
        let cur = self.current_thinking_label();
        let idx = levels
            .iter()
            .position(|l| l.eq_ignore_ascii_case(cur))
            .unwrap_or(0);
        let next = levels[(idx + 1) % levels.len()].clone();
        self.set_thinking(&next);
    }

    pub fn set_thinking(&mut self, level: &str) {
        let levels = self.active_thinking_levels();
        if levels.is_empty() {
            self.toast(format!(
                "{}: thinking is {}",
                self.backend.badge(),
                self.backend.thinking_unavailable_note()
            ));
            return;
        }
        let Some(valid) = levels
            .iter()
            .find(|l| l.eq_ignore_ascii_case(level))
            .cloned()
        else {
            self.toast(format!(
                "{} thinking levels: {}",
                self.backend.badge(),
                levels.join(" | ")
            ));
            return;
        };
        self.pi_state.thinking_level = valid.to_string();
        self.pending_actions
            .push(PendingAction::SetThinking(valid.to_string()));
        self.toast(format!("Thinking: {valid}"));
    }

    /// Apply a model from the picker and keep thinking inside what that model accepts.
    pub fn apply_model_choice(&mut self, model: ModelInfo) {
        let name = model.display_name().to_string();
        // Reset cached ACP thought levels so the new model's levels apply immediately until ACP pushes an update.
        self.agy_thought_levels = None;
        self.pi_state.model = Some(model.clone());
        if self.backend == BackendKind::Pi && !model.id.trim().is_empty() {
            self.config.default_model = model.id.clone();
            self.config.save();
        }
        self.pending_actions.push(PendingAction::SetModel {
            provider: model.provider,
            model_id: model.id.clone(),
        });
        let levels = self.backend.thinking_levels_for(&model.id);
        if levels.is_empty() {
            self.pi_state.thinking_level.clear();
            self.toast(format!("Model: {name}"));
            return;
        }
        let cur = self.current_thinking_label().to_string();
        if levels.iter().any(|l| l.eq_ignore_ascii_case(&cur)) {
            self.toast(format!("Model: {name}"));
            return;
        }
        let fallback = levels
            .iter()
            .copied()
            .find(|l| *l == "medium" || *l == "default" || *l == "low")
            .unwrap_or(levels[0]);
        self.pi_state.thinking_level = fallback.to_string();
        self.pending_actions
            .push(PendingAction::SetThinking(fallback.to_string()));
        self.toast(format!(
            "{name} accepts {}. Using {fallback}.",
            levels.join(", ")
        ));
    }

    pub fn toggle_all_thinking(&mut self) {
        let any_collapsed = self.items.iter().any(|it| {
            matches!(
                it,
                ChatItem::Assistant {
                    thinking,
                    thinking_expanded: false,
                    ..
                } if !thinking.is_empty()
            )
        });
        for it in &mut self.items {
            if let ChatItem::Assistant {
                thinking_expanded, ..
            } = it
            {
                *thinking_expanded = any_collapsed;
            }
        }
    }

    pub fn toggle_all_tools(&mut self) {
        let any_collapsed = self.items.iter().any(|it| {
            matches!(
                it,
                ChatItem::ToolCall {
                    expanded: false,
                    ..
                }
            )
        });
        for it in &mut self.items {
            if let ChatItem::ToolCall { expanded, .. } = it {
                *expanded = any_collapsed;
            }
        }
    }

    // --- Composer text editing + @file & /slash autocomplete ---
}

/// Whether a tool call can change files. Read-only lookups such as `env` must not.
pub fn tool_may_edit_files(name: &str, args: &serde_json::Value) -> bool {
    let n = name.to_ascii_lowercase();
    match n.as_str() {
        "read" | "grep" | "find" | "ls" | "glob" | "list" | "webfetch" | "web_fetch"
        | "websearch" => false,
        "bash" | "shell" | "exec" => {
            let cmd = args
                .get("command")
                .or_else(|| args.get("cmd"))
                .or_else(|| args.get("script"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            !shell_command_is_read_only(cmd)
        }
        _ => true,
    }
}

fn single_shell_stage_is_read_only(stage: &str) -> bool {
    let t = stage
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .trim();
    if t.is_empty() {
        return false;
    }
    let tokens: Vec<&str> = t.split_whitespace().collect();
    let Some(head) = tokens.first().copied() else {
        return false;
    };
    let base = head.rsplit('/').next().unwrap_or(head);
    if base == "git" {
        // Skip leading global flags like `-C dir`
        let mut idx = 1;
        while idx < tokens.len() && tokens[idx].starts_with('-') {
            if matches!(tokens[idx], "-C" | "-c" | "--git-dir" | "--work-tree") {
                idx += 2;
            } else {
                idx += 1;
            }
        }
        let sub = tokens.get(idx).copied().unwrap_or("");
        if sub == "branch" {
            // Only read-only if listing branches (no -d/-D/-m/-M/-c/-f or branch-name creation)
            return tokens[idx + 1..].iter().all(|a| {
                matches!(
                    *a,
                    "-a" | "--all"
                        | "-r"
                        | "--remotes"
                        | "-v"
                        | "-vv"
                        | "--list"
                        | "--show-current"
                )
            });
        }
        return matches!(
            sub,
            "status" | "diff" | "log" | "show" | "rev-parse" | "ls-files" | "describe" | "tag"
        ) && (sub != "tag"
            || tokens[idx + 1..]
                .iter()
                .all(|a| *a == "-l" || *a == "--list"));
    }
    if base == "find"
        && tokens
            .iter()
            .any(|a| matches!(*a, "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir"))
    {
        return false;
    }
    if matches!(base, "sort" | "sed")
        && tokens
            .iter()
            .any(|a| *a == "-o" || *a == "-i" || a.starts_with("-i"))
    {
        return false;
    }
    matches!(
        base,
        "env"
            | "printenv"
            | "pwd"
            | "ls"
            | "cat"
            | "head"
            | "tail"
            | "rg"
            | "grep"
            | "find"
            | "which"
            | "type"
            | "whoami"
            | "echo"
            | "printf"
            | "true"
            | "false"
            | "wc"
            | "sort"
            | "uniq"
            | "cut"
            | "tr"
            | "awk"
            | "uname"
            | "date"
            | "id"
            | "hostname"
    )
}

fn shell_command_is_read_only(cmd: &str) -> bool {
    let t = cmd.trim();
    // Unknown / missing command payload -> conservatively assume it may edit files.
    if t.is_empty() {
        return false;
    }
    // Redirections, subshells, command chaining, or backgrounding may mutate files.
    if t.contains('>')
        || t.contains(';')
        || t.contains("&&")
        || t.contains("||")
        || t.contains('&')
        || t.contains('`')
        || t.contains("$(")
        || t.contains('\n')
    {
        return false;
    }
    // Every stage in a pipeline (`a | b | c`) must individually be read-only.
    t.split('|').all(single_shell_stage_is_read_only)
}

impl App {
    pub fn insert_char(&mut self, ch: char) {
        self.input.insert(self.cursor, ch);
        self.cursor += ch.len_utf8();
        self.composer_select = None;
        self.update_completions();
    }

    pub fn insert_str(&mut self, s: &str) {
        let clean = crate::markdown::sanitize_terminal_text(s);
        if clean.is_empty() {
            return;
        }
        self.input.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
        self.composer_select = None;
        self.update_completions();
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let prev = self.input[..self.cursor]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0);
        self.input.drain(prev..self.cursor);
        self.cursor = prev;
        self.composer_select = None;
        self.update_completions();
    }

    pub fn delete_char(&mut self) {
        if self.cursor >= self.input.len() {
            return;
        }
        let next = self.input[self.cursor..]
            .char_indices()
            .nth(1)
            .map(|(i, _)| self.cursor + i)
            .unwrap_or(self.input.len());
        self.input.drain(self.cursor..next);
        self.composer_select = None;
        self.update_completions();
    }

    pub fn move_cursor_left(&mut self) {
        if self.cursor > 0 {
            self.cursor = self.input[..self.cursor]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.update_completions();
        }
    }

    pub fn move_cursor_right(&mut self) {
        if self.cursor < self.input.len() {
            self.cursor = self.input[self.cursor..]
                .char_indices()
                .nth(1)
                .map(|(i, _)| self.cursor + i)
                .unwrap_or(self.input.len());
            self.update_completions();
        }
    }

    /// Return strictly the active agent's native slash commands (`(/name, description)`).
    /// `agent-tui` UI commands live in the `Ctrl+K` Command Palette instead of `/`.
    pub fn active_agent_slash_commands(&self) -> Vec<(String, String)> {
        let caps = self.backend.capabilities();
        let mut cmds: Vec<(String, String)> = Vec::new();
        let mut seen = std::collections::HashSet::new();

        if caps.supports_backend_commands {
            for c in &self.pi_commands {
                let name = c.name.trim().trim_start_matches('/');
                if name.is_empty() {
                    continue;
                }
                let key = name.to_ascii_lowercase();
                if seen.insert(key) {
                    cmds.push((format!("/{name}"), c.description.clone()));
                }
            }
        }
        // Pi exposes `/compact` as a native RPC command in addition to `get_commands` extensions/skills.
        if self.backend == BackendKind::Pi && seen.insert("compact".to_string()) {
            cmds.push(("/compact".to_string(), "Compact context window".to_string()));
        }
        cmds
    }

    pub fn update_completions(&mut self) {
        self.completion_items.clear();
        self.completion_trigger = None;
        self.completion_selected = 0;

        let before = &self.input[..self.cursor];
        // Slash command at start of input: strictly the active agent's native slash commands.
        if let Some(rest) = before.strip_prefix('/') {
            if !rest.contains(' ') && !rest.contains('\n') && !rest.contains('\t') {
                let q = rest.to_lowercase();
                let mut matches: Vec<(bool, String, String)> = self
                    .active_agent_slash_commands()
                    .into_iter()
                    .filter_map(|(name, desc)| {
                        let bare = name.strip_prefix('/').unwrap_or(&name).to_lowercase();
                        if q.is_empty() || bare.contains(&q) {
                            let is_prefix = bare.starts_with(&q);
                            Some((is_prefix, name, desc))
                        } else {
                            None
                        }
                    })
                    .collect();
                // Rank prefix matches ahead of substring matches, preserving original order otherwise.
                matches.sort_by_key(|a| std::cmp::Reverse(a.0));
                self.completion_items = matches
                    .into_iter()
                    .map(|(_, name, desc)| (name, desc))
                    .collect();
                if !self.completion_items.is_empty() {
                    self.completion_trigger = Some((0, '/'));
                }
                return;
            }
        }

        // @file & virtual context mentions (@diff, @terminal) after whitespace or start
        if let Some(at_pos) = before.rfind('@') {
            let valid_boundary = at_pos == 0
                || before[..at_pos]
                    .chars()
                    .next_back()
                    .map(|c| c.is_whitespace())
                    .unwrap_or(false);
            let query = &before[at_pos + 1..];
            if valid_boundary && !query.contains(char::is_whitespace) {
                let q = query.to_lowercase();
                let mut items: Vec<(String, String)> = Vec::new();
                for (tok, desc) in [
                    ("@diff", "current git diff"),
                    ("@terminal", "recent terminal output"),
                ] {
                    let bare = &tok[1..];
                    if q.is_empty() || bare.contains(&q) {
                        items.push((tok.to_string(), desc.to_string()));
                    }
                }
                for f in &self.workspace_files {
                    if items.len() >= 10 {
                        break;
                    }
                    if q.is_empty() || f.to_lowercase().contains(&q) {
                        items.push((format!("@{f}"), "file".to_string()));
                    }
                }
                self.completion_items = items;
                if !self.completion_items.is_empty() {
                    self.completion_trigger = Some((at_pos, '@'));
                }
            }
        }
    }

    pub fn accept_completion(&mut self) -> bool {
        let Some((start, _)) = self.completion_trigger else {
            return false;
        };
        if start > self.cursor
            || self.cursor > self.input.len()
            || !self.input.is_char_boundary(start)
            || !self.input.is_char_boundary(self.cursor)
        {
            self.completion_items.clear();
            self.completion_trigger = None;
            return false;
        }
        let Some((chosen, _)) = self.completion_items.get(self.completion_selected).cloned() else {
            return false;
        };
        let replacement = if chosen.ends_with(' ') {
            chosen
        } else {
            format!("{chosen} ")
        };
        self.input.replace_range(start..self.cursor, &replacement);
        self.cursor = start + replacement.len();
        self.composer_select = None;
        self.completion_items.clear();
        self.completion_trigger = None;
        true
    }

    #[allow(dead_code)]
    pub fn palette_entries_for_backend(
        kind: BackendKind,
    ) -> Vec<(&'static str, &'static str, &'static str)> {
        Self::palette_entries_with_thinking(kind, kind.capabilities().supports_thinking())
    }

    /// Command palette entries synced to the active session's backend and model capabilities.
    pub fn palette_entries(&self) -> Vec<(&'static str, &'static str, &'static str)> {
        Self::palette_entries_with_thinking(self.backend, !self.active_thinking_levels().is_empty())
    }

    pub fn palette_entries_with_thinking(
        kind: BackendKind,
        supports_thinking: bool,
    ) -> Vec<(&'static str, &'static str, &'static str)> {
        let caps = kind.capabilities();
        let mut entries = vec![
            (
                "new_agent",
                "New Conversation (Pick CLI / Folder)…",
                "Ctrl+N",
            ),
            ("new", "Quick New Session (Current Folder)", ""),
            ("switch_backend", "Switch Agent CLI (Cycle Backend)", ""),
            ("model", "Switch Model", "Alt+M / F4"),
        ];
        if supports_thinking {
            entries.push(("think", "Cycle Thinking Level", "Ctrl+T"));
        }
        if caps.modes.len() > 1 {
            let mode_label = if caps.modes.contains(&AgentMode::Ask) {
                "Cycle Mode (Agent / Plan / Ask)"
            } else {
                "Cycle Mode (Agent / Plan)"
            };
            entries.push(("mode", mode_label, "Shift+Tab"));
        }
        if caps.supports_permissions() {
            entries.push(("perm", "Cycle Permission Policy", ""));
        }
        entries.extend([
            ("abort", "Stop / Abort Running Agent", "Esc"),
            (
                "jump_attention",
                "Jump to Waiting / Finished Agent",
                "Alt+A",
            ),
            ("checkpoints", "Rewind to Checkpoint", ""),
            ("rename", "Rename Active Conversation", ""),
            ("archive", "Archive Active Conversation", ""),
            ("automations", "Automations & Scheduled Prompts…", ""),
            ("sched_clear", "Clear All Scheduled Prompts", ""),
            ("sidebar", "Toggle Sessions Sidebar", "Alt+B / Ctrl+B"),
            ("inspector", "Toggle Workspace Inspector", "Ctrl+R"),
            ("diffs", "Open Inspector: Diffs", "Alt+3"),
            ("terminal", "Open Inspector: Terminal", "Alt+3"),
            ("fzf", "Fuzzy Find @file (fzf + bat)", "Ctrl+F"),
            ("yazi", "Open File Manager (yazi)", "Ctrl+E"),
            (
                "lume_preview",
                "Open Selected File in lume (--pixel)",
                "l (Files)",
            ),
            (
                "edit_file",
                "Edit Selected File in $EDITOR",
                "e (Inspector)",
            ),
            ("delta", "Open Full Diff Pager (delta)", "d (Diffs)"),
            ("stage_all", "Git: Stage All Changes", "Shift+S (Diffs)"),
            ("commit", "Git: Commit Staged Changes…", "Shift+C (Diffs)"),
            ("wt_list", "Git: List Active Worktrees", ""),
            ("wt_clean", "Git: Clean Active Session Worktree", ""),
            ("wt_clean_force", "Git: Force-Clean Active Worktree", ""),
            (
                "customize",
                "Customizations (Rules / MCP / Extensions / Settings)",
                "Alt+, / F6",
            ),
            ("theme", "Cycle Color Theme", ""),
            ("toggle_mouse", "Toggle Mouse Capture", "F9"),
            ("toggle_think", "Expand/Collapse All Thinking Blocks", "F2"),
            ("toggle_tools", "Expand/Collapse All Tool Cards", "F3"),
        ]);
        if caps.supports_compact {
            entries.push(("compact", "Compact Conversation Context", ""));
        }
        entries.extend([
            ("refresh", "Refresh Git Diff & Sessions", "F5"),
            ("help", "Keyboard & Mouse Shortcuts", "F1"),
            ("quit", "Quit agent-tui", "Ctrl+Q"),
        ]);
        entries
    }

    pub fn execute_palette_action(&mut self, id: &str) {
        self.modal = ActiveModal::None;
        match id {
            "new_agent" => self.open_new_agent_modal(),
            "new" => self.start_new_session(),
            "switch_backend" => self.cycle_backend(),
            "model" => self.open_model_picker(),
            "think" => self.cycle_thinking(),
            "mode" => self.cycle_mode(),
            "perm" => self.cycle_permission_policy(),
            "abort" => {
                self.pending_actions.push(PendingAction::Abort);
                self.toast("Stopping agent…");
            }
            "jump_attention" => self.jump_to_next_attention(),
            "checkpoints" => self.open_checkpoints_modal(),
            "rename" => {
                self.save_active_session();
                if let Some(live_idx) = self
                    .live_sessions
                    .iter()
                    .position(|s| s.key == self.active_session_key)
                {
                    self.open_rename_conversation(ConversationTarget::Live { live_idx });
                } else {
                    self.toast("Start a conversation first to rename it");
                }
            }
            "archive" => {
                self.save_active_session();
                if let Some(live_idx) = self
                    .live_sessions
                    .iter()
                    .position(|s| s.key == self.active_session_key)
                {
                    self.archive_conversation(ConversationTarget::Live { live_idx });
                } else {
                    self.toast("No active conversation to archive");
                }
            }
            "automations" => self.open_automations(),
            "sched_clear" => self.handle_schedule_command("clear"),
            "sidebar" => self.show_sidebar = !self.show_sidebar,
            "inspector" => {
                self.show_inspector = !self.show_inspector;
                if self.show_inspector {
                    self.refresh_git_and_files();
                }
            }
            "diffs" => {
                self.show_inspector = true;
                self.inspector_tab = InspectorTab::Diffs;
                self.focus = FocusPane::Inspector;
                self.refresh_git_and_files();
            }
            "terminal" => {
                self.show_inspector = true;
                self.inspector_tab = InspectorTab::Terminal;
                self.focus = FocusPane::Inspector;
            }
            "fzf" => self
                .pending_actions
                .push(PendingAction::RunExternal(ExternalTool::FzfMention)),
            "yazi" => self
                .pending_actions
                .push(PendingAction::RunExternal(ExternalTool::Yazi)),
            "lume_preview" => {
                if let Some(f) = self.workspace_files.get(self.selected_file).cloned() {
                    self.pending_actions
                        .push(PendingAction::RunExternal(ExternalTool::Lume(f)));
                } else {
                    self.toast("No file selected in Inspector Files");
                }
            }
            "edit_file" => {
                let target = match self.inspector_tab {
                    InspectorTab::Diffs => self
                        .git
                        .files
                        .get(self.selected_diff_file)
                        .map(|d| d.path.clone()),
                    _ => self.workspace_files.get(self.selected_file).cloned(),
                };
                if let Some(f) = target {
                    self.pending_actions
                        .push(PendingAction::RunExternal(ExternalTool::Editor(f)));
                } else {
                    self.toast("No file selected in Inspector");
                }
            }
            "delta" => {
                let f = self
                    .git
                    .files
                    .get(self.selected_diff_file)
                    .map(|d| d.path.clone());
                self.pending_actions
                    .push(PendingAction::RunExternal(ExternalTool::DeltaDiff(f)));
            }
            "stage_all" => self.stage_all_diffs(),
            "commit" => self.open_git_commit_modal(),
            "wt_list" => self.handle_worktree_command("list"),
            "wt_clean" => self.handle_worktree_command("clean"),
            "wt_clean_force" => self.handle_worktree_command("clean --force"),
            "sched_list" => self.handle_schedule_command("list"),
            "customize" => self.open_customizations(),
            "theme" => {
                self.config.theme = self.config.theme.next();
                set_theme_preset(self.config.theme);
                self.config.save();
                self.toast(format!("Theme: {}", self.config.theme.label()));
            }
            "toggle_mouse" => {
                self.pending_actions.push(PendingAction::ToggleMouseCapture);
            }
            "toggle_think" => self.toggle_all_thinking(),
            "toggle_tools" => self.toggle_all_tools(),
            "compact" => {
                self.pending_actions.push(PendingAction::Compact);
                self.toast("Compacting context…");
            }
            "refresh" => {
                self.refresh_git_and_files();
                self.refresh_sessions();
                self.toast("Refreshed workspace");
            }
            "help" => self.modal = ActiveModal::Help,
            "quit" => self.should_quit = true,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn test_app() -> App {
        use std::sync::atomic::{AtomicU64, Ordering};
        static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("agent-tui-app-test-{}-{seq}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(
            dir.join("hello.rs"),
            "fn main() {\n    println!(\"hi\");\n}\n",
        )
        .unwrap();
        std::fs::write(dir.join("bin.dat"), b"\x00\x01\x02binary").unwrap();
        let mut app = App::new(dir, "pi".to_string());
        app.workspace_files = vec!["hello.rs".to_string(), "bin.dat".to_string()];
        app
    }

    #[test]
    fn rpc_streaming_lifecycle_updates_timeline_and_tokens() {
        let mut app = test_app();
        app.handle_rpc_event(RpcEvent::AgentStart);
        assert!(app.is_streaming);

        app.handle_rpc_event(RpcEvent::AssistantMessageStart);
        app.handle_rpc_event(RpcEvent::ThinkingDelta("plan ".into()));
        app.handle_rpc_event(RpcEvent::ThinkingDelta("step 1".into()));
        app.handle_rpc_event(RpcEvent::TextDelta("Hello ".into()));
        app.handle_rpc_event(RpcEvent::TextDelta("world".into()));
        app.handle_rpc_event(RpcEvent::ToolStart {
            tool_call_id: "c1".into(),
            tool_name: "bash".into(),
            args: json!({"command": "echo hi"}),
        });
        app.handle_rpc_event(RpcEvent::ToolUpdate {
            tool_call_id: "c1".into(),
            tool_name: "bash".into(),
            output: "hi".into(),
        });
        app.handle_rpc_event(RpcEvent::ToolEnd {
            tool_call_id: "c1".into(),
            tool_name: "bash".into(),
            output: "hi\n".into(),
            is_error: false,
            duration_ms: Some(15),
        });
        app.handle_rpc_event(RpcEvent::AssistantMessageEnd {
            usage: Some(TokenUsage {
                input: 100,
                output: 50,
                total: 150,
            }),
            error_message: None,
        });
        app.handle_rpc_event(RpcEvent::AgentEnd);

        assert!(!app.is_streaming);
        assert_eq!(app.total_tokens.total, 150);
        assert_eq!(app.items.len(), 2);
        match &app.items[0] {
            ChatItem::Assistant { thinking, text, .. } => {
                assert_eq!(thinking, "plan step 1");
                assert_eq!(text, "Hello world");
            }
            other => panic!("unexpected: {other:?}"),
        }
        match &app.items[1] {
            ChatItem::ToolCall {
                name,
                output,
                running,
                duration_ms,
                ..
            } => {
                assert_eq!(name, "bash");
                assert_eq!(output, "hi\n");
                assert!(!running);
                assert_eq!(*duration_ms, Some(15));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn composer_editing_utf8_word_delete_and_history() {
        let mut app = test_app();
        for c in "hello café world".chars() {
            app.insert_char(c);
        }
        assert_eq!(app.input, "hello café world");

        app.delete_prev_word();
        assert_eq!(app.input, "hello café ");

        app.move_cursor_left();
        app.backspace();
        assert_eq!(app.input, "hello caf ");

        app.submit_composer();
        assert!(app.input.is_empty());
        assert_eq!(app.prompt_history.len(), 1);

        app.history_up();
        assert_eq!(app.input, "hello caf");
        app.history_down();
        assert!(app.input.is_empty());

        app.insert_char('x');
        app.clear_input();
        assert!(app.input.is_empty());
    }

    #[test]
    fn autocomplete_slash_and_at_file_mentions() {
        let mut app = test_app();
        // `/` strictly lists the active agent's native slash commands (never agent-tui UI actions)
        app.backend = BackendKind::Agy;
        app.handle_rpc_event(RpcEvent::Commands(vec![
            PiCommandInfo {
                name: "goal".into(),
                description: "Run until goal finished".into(),
                source: "acp".into(),
            },
            PiCommandInfo {
                name: "grill-me".into(),
                description: "Interview to align on plan".into(),
                source: "acp".into(),
            },
        ]));
        for c in "/go".chars() {
            app.insert_char(c);
        }
        assert_eq!(app.completion_items.len(), 1);
        assert_eq!(app.completion_items[0].0, "/goal");
        assert!(app.accept_completion());
        assert_eq!(app.input, "/goal ");

        // Typing a TUI action name like `/customize` does not match agent slash commands
        app.clear_input();
        for c in "/cus".chars() {
            app.insert_char(c);
        }
        assert!(app.completion_items.is_empty());

        app.clear_input();
        for c in "check @hel".chars() {
            app.insert_char(c);
        }
        assert!(!app.completion_items.is_empty());
        assert_eq!(app.completion_items[0].0, "@hello.rs");
        assert!(app.accept_completion());
        assert_eq!(app.input, "check @hello.rs ");
    }

    #[test]
    fn modes_prefix_prompts_and_slash_commands_dispatch() {
        let mut app = test_app();
        app.backend = BackendKind::Pi;
        app.agent_mode = AgentMode::Plan;
        app.input = "design auth".into();
        app.submit_composer();
        match app.pending_actions.pop() {
            Some(PendingAction::SendPrompt(msg)) => {
                assert!(msg.starts_with("[PLAN MODE"));
                assert!(msg.contains("design auth"));
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Native slash commands on Pi must NOT be prefixed with `[PLAN MODE]`
        app.is_streaming = false;
        app.input = "/mcp".into();
        app.submit_composer();
        match app.pending_actions.pop() {
            Some(PendingAction::SendPrompt(msg)) => {
                assert_eq!(msg, "/mcp");
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Pi native `/compact` dispatches RPC Compact
        app.is_streaming = false;
        app.input = "/compact".into();
        app.submit_composer();
        assert!(matches!(
            app.pending_actions.pop(),
            Some(PendingAction::Compact)
        ));

        // Antigravity applies mode on the session and forwards its own `/compact` verbatim!
        app.backend = BackendKind::Agy;
        app.agent_mode = AgentMode::Ask;
        app.is_streaming = false;
        app.input = "/compact".into();
        app.submit_composer();
        match app.pending_actions.pop() {
            Some(PendingAction::SendPrompt(msg)) => {
                assert_eq!(msg, "/compact");
                assert!(!msg.contains("ASK MODE"));
            }
            other => panic!("unexpected: {other:?}"),
        }
        app.cycle_mode();
        assert_eq!(
            app.agent_mode,
            AgentMode::Agent,
            "Ask is not an Antigravity mode"
        );

        app.backend = BackendKind::Pi;
        // Steering while streaming on Pi (supports_steer == true)
        app.is_streaming = true;
        app.agent_mode = AgentMode::Ask;
        app.input = "stop and explain".into();
        app.submit_composer();
        assert!(matches!(
            app.pending_actions.pop(),
            Some(PendingAction::Steer(_))
        ));

        // TUI actions execute via Ctrl+K Command Palette (not `/` in chat composer)
        app.execute_palette_action("customize");
        assert!(matches!(app.modal, ActiveModal::Customizations { .. }));

        let prev = app.show_sidebar;
        app.execute_palette_action("sidebar");
        assert_eq!(app.show_sidebar, !prev);

        app.execute_palette_action("quit");
        assert!(app.should_quit);
    }

    #[test]
    fn file_preview_loads_text_and_detects_binary() {
        let mut app = test_app();
        app.selected_file = 0;
        app.file_preview_path.clear();
        app.load_selected_file_preview();
        assert_eq!(app.file_preview_path, "hello.rs");
        let first_text: String = app.file_preview_lines[0]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(first_text.contains("fn main()"));

        app.selected_file = 1;
        app.load_selected_file_preview();
        assert_eq!(app.file_preview_path, "bin.dat");
        assert!(!app.file_preview_lines.is_empty());
    }

    #[test]
    fn toggles_all_thinking_and_tools() {
        let mut app = test_app();
        app.items.push(ChatItem::Assistant {
            thinking: "deep thought".into(),
            thinking_expanded: false,
            text: "answer".into(),
            streaming: false,
        });
        app.items.push(ChatItem::ToolCall {
            id: "1".into(),
            name: "read".into(),
            args: json!({"path": "hello.rs"}),
            output: "fn main() {}".into(),
            is_error: false,
            running: false,
            duration_ms: Some(3),
            expanded: false,
        });

        app.toggle_all_thinking();
        assert!(matches!(
            app.items[0],
            ChatItem::Assistant {
                thinking_expanded: true,
                ..
            }
        ));
        app.toggle_all_thinking();
        assert!(matches!(
            app.items[0],
            ChatItem::Assistant {
                thinking_expanded: false,
                ..
            }
        ));

        app.toggle_all_tools();
        assert!(matches!(
            app.items[1],
            ChatItem::ToolCall { expanded: true, .. }
        ));
    }

    #[test]
    fn parallel_background_session_streams_while_viewing_another() {
        let mut app = test_app();
        app.active_session_key = "s1".into();
        app.items.push(ChatItem::User {
            text: "task one".into(),
        });
        app.is_streaming = true;
        app.save_active_session();

        // Switch to a second session s2
        app.active_session_key = "s2".into();
        app.items.clear();
        app.is_streaming = false;

        // Background s1 receives streaming deltas and completes!
        app.handle_rpc_event_for("s1", RpcEvent::AssistantMessageStart);
        app.handle_rpc_event_for("s1", RpcEvent::TextDelta("done in bg".into()));
        app.handle_rpc_event_for("s1", RpcEvent::AgentEnd);

        // Active s2 is untouched; s1 has the streamed text + unread_done flag
        assert!(app.items.is_empty());
        assert_eq!(app.live_sessions[0].key, "s1");
        assert!(!app.live_sessions[0].is_streaming);
        assert!(app.live_sessions[0].unread_done);

        // Switching back to s1 restores its timeline and clears unread_done
        app.switch_to_live_session(0);
        assert_eq!(app.active_session_key, "s1");
        assert_eq!(app.items.len(), 2);
        assert!(!app.live_sessions[0].unread_done);
    }

    #[test]
    fn diff_comment_stacks_into_composer_and_focuses_composer() {
        let mut app = test_app();
        app.git.branch = Some("main".into());
        app.git.files = vec![crate::git::DiffFile {
            path: "hello.rs".into(),
            status: "M".into(),
            staged: false,
            unstaged: true,
            added: 1,
            removed: 0,
            diff_lines: vec!["@@ -1 +1 @@".into(), "+println!(\"hi\");".into()],
        }];
        app.selected_diff_file = 0;
        app.inspector_scroll = 1;

        app.open_diff_comment_modal();
        assert!(matches!(
            app.modal,
            ActiveModal::DiffComment {
                ref file,
                ref diff_line,
                ..
            } if file == "hello.rs" && diff_line.as_deref() == Some("+println!(\"hi\");")
        ));

        app.submit_diff_comment("hello.rs", Some("+println!(\"hi\");"), "use tracing");
        assert_eq!(app.modal, ActiveModal::None);
        assert_eq!(app.focus, FocusPane::Composer);
        assert!(app
            .input
            .contains("[Review on @hello.rs | `+println!(\"hi\");`]: use tracing"));

        // Second comment appends on a new line cleanly
        app.submit_diff_comment("hello.rs", None, "also add doc comment");
        assert!(app
            .input
            .contains("[Review on @hello.rs]: also add doc comment"));
    }

    #[test]
    fn unified_session_roundtrip_and_resume_action_for_non_pi_backend() {
        let store_dir =
            std::env::temp_dir().join(format!("agent-tui-app-unified-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&store_dir);
        std::fs::create_dir_all(&store_dir).unwrap();

        let mut app = test_app();
        app.backend = BackendKind::Claude;
        app.active_unified_id = "ut-test-claude-1".into();
        app.items.push(ChatItem::User {
            text: "Refactor parser".into(),
        });
        app.items.push(ChatItem::Assistant {
            thinking: "plan".into(),
            thinking_expanded: false,
            text: "Done refactoring".into(),
            streaming: false,
        });
        app.handle_rpc_event(RpcEvent::BackendSessionId("claude-sess-xyz".into()));
        assert_eq!(
            app.active_backend_session_id.as_deref(),
            Some("claude-sess-xyz")
        );

        let saved = SavedSession {
            id: app.active_unified_id.clone(),
            backend: BackendKind::Claude,
            cwd: app.cwd.clone(),
            worktree_path: None,
            branch: Some("main".into()),
            model_id: Some("claude-sonnet".into()),
            title: "Refactor parser".into(),
            backend_session_id: Some("claude-sess-xyz".into()),
            updated_at: Utc::now(),
            archived: false,
            items: App::to_saved_items(&app.items),
        };
        let path = session_store::save_session_to(&store_dir, &saved).unwrap();

        // Inject into sidebar group and activate -> verifies full restore + resume action
        app.workspaces = vec![WorkspaceGroup {
            cwd: app.cwd.clone(),
            label: "demo".into(),
            collapsed: false,
            sessions: vec![crate::pi::sessions::SessionSummary {
                id: saved.id.clone(),
                path: path.clone(),
                cwd: app.cwd.clone(),
                title: "Refactor parser".into(),
                modified: Utc::now(),
                message_count: 2,
                backend: BackendKind::Claude,
                is_unified: true,
                backend_session_id: Some("claude-sess-xyz".into()),
                worktree_path: None,
                model_id: Some("claude-sonnet".into()),
            }],
        }];
        app.items.clear();
        app.pending_actions.clear();
        app.backend = BackendKind::Pi;

        app.activate_sidebar_row(SidebarRow::Session {
            group_idx: 0,
            session_idx: 0,
        });

        assert_eq!(app.backend, BackendKind::Claude);
        assert_eq!(app.items.len(), 2);
        assert_eq!(
            app.active_backend_session_id.as_deref(),
            Some("claude-sess-xyz")
        );
        match app.pending_actions.pop() {
            Some(PendingAction::SwitchSession {
                backend,
                is_unified,
                backend_session_id,
                model_id,
                ..
            }) => {
                assert_eq!(backend, BackendKind::Claude);
                assert!(is_unified);
                assert_eq!(backend_session_id.as_deref(), Some("claude-sess-xyz"));
                assert_eq!(model_id.as_deref(), Some("claude-sonnet"));
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&store_dir);
    }

    #[test]
    fn selecting_a_conversation_does_not_duplicate_it() {
        let mut app = test_app();
        app.active_session_key = "s1".into();
        app.active_unified_id = "ut-current".into();
        app.items.push(ChatItem::User {
            text: "current task".into(),
        });
        let cwd = std::fs::canonicalize(&app.cwd).unwrap_or_else(|_| app.cwd.clone());
        app.cwd = cwd.clone();
        app.workspaces = vec![WorkspaceGroup {
            cwd: cwd.clone(),
            label: "proj".into(),
            collapsed: false,
            sessions: vec![crate::pi::sessions::SessionSummary {
                id: "pi-sess-1".into(),
                path: cwd.join("missing.jsonl"),
                cwd: cwd.clone(),
                title: "Fix the parser".into(),
                modified: Utc::now(),
                message_count: 1,
                backend: BackendKind::Pi,
                is_unified: false,
                backend_session_id: None,
                worktree_path: None,
                model_id: None,
            }],
        }];

        app.activate_sidebar_row(SidebarRow::Session {
            group_idx: 0,
            session_idx: 0,
        });
        let rows = app.visible_sidebar_rows();
        let saved = rows
            .iter()
            .filter(|r| matches!(r, SidebarRow::Session { .. }))
            .count();
        let live = rows
            .iter()
            .filter(|r| matches!(r, SidebarRow::LiveSession { .. }))
            .count();
        assert_eq!(saved, 1, "saved conversation stays a single row");
        assert_eq!(live, 1, "the conversation we left is snapshotted once");
        assert_eq!(app.live_sessions[0].unified_id, "ut-current");

        // The resume handler assigns a new key; the opened transcript keeps its own id.
        app.active_session_key = "s2".into();
        app.items = vec![ChatItem::User {
            text: "Fix the parser".into(),
        }];
        app.active_unified_id = "pi-sess-1".into();
        app.activate_sidebar_row(SidebarRow::Session {
            group_idx: 0,
            session_idx: 0,
        });
        app.activate_sidebar_row(SidebarRow::Session {
            group_idx: 0,
            session_idx: 0,
        });

        let parser_rows = app
            .live_sessions
            .iter()
            .filter(|s| s.unified_id == "pi-sess-1")
            .count();
        assert_eq!(
            parser_rows, 1,
            "selecting again must not clone the conversation"
        );
        let rows = app.visible_sidebar_rows();
        let saved = rows
            .iter()
            .filter(|r| matches!(r, SidebarRow::Session { .. }))
            .count();
        assert_eq!(
            saved, 0,
            "the saved row is the same conversation as the live one"
        );
    }

    #[test]
    fn drag_selection_copies_only_the_covered_conversation_text() {
        let lines = vec![
            (2, 5, "hello world".to_string()),
            (2, 6, "second line".to_string()),
            (2, 7, "tail".to_string()),
        ];
        assert_eq!(
            App::chat_selection_text(&lines, (2, 5), (2, 5)),
            "",
            "a click is not a selection"
        );
        assert_eq!(App::chat_selection_text(&lines, (2, 5), (6, 5)), "hello");
        assert_eq!(
            App::chat_selection_text(&lines, (4, 5), (3, 6)),
            "llo world\nse"
        );
    }

    #[test]
    fn staying_in_a_conversation_does_not_list_its_session_file_again() {
        let mut app = test_app();
        let cwd = std::fs::canonicalize(&app.cwd).unwrap_or_else(|_| app.cwd.clone());
        app.cwd = cwd.clone();
        app.active_session_key = "s1".into();
        app.active_unified_id = "ut-open".into();
        let session_path = cwd.join("2026-session.jsonl");
        app.active_session_path = Some(session_path.clone());
        app.pi_state.session_file = Some(session_path.display().to_string());
        app.pi_state.session_id = "pi-sess-open".into();
        app.items.push(ChatItem::User {
            text: "what model are you".into(),
        });
        app.save_active_session();
        app.workspaces = vec![WorkspaceGroup {
            cwd: cwd.clone(),
            label: "agent-tui".into(),
            collapsed: false,
            sessions: vec![crate::pi::sessions::SessionSummary {
                id: "pi-sess-open".into(),
                path: session_path,
                cwd: cwd.clone(),
                title: "what model are you".into(),
                modified: Utc::now(),
                message_count: 2,
                backend: BackendKind::Pi,
                is_unified: false,
                backend_session_id: None,
                worktree_path: None,
                model_id: None,
            }],
        }];
        let rows = app.visible_sidebar_rows();
        let live = rows
            .iter()
            .filter(|r| matches!(r, SidebarRow::LiveSession { .. }))
            .count();
        let saved = rows
            .iter()
            .filter(|r| matches!(r, SidebarRow::Session { .. }))
            .count();
        assert_eq!(live, 1);
        assert_eq!(
            saved, 0,
            "the open chat's session file must not appear as a second conversation"
        );
    }

    #[test]
    fn asking_what_model_does_not_refresh_diffs() {
        use serde_json::json;
        assert!(!tool_may_edit_files(
            "bash",
            &json!({"command": "env | grep -i '^PI_' | sort"})
        ));
        assert!(!tool_may_edit_files("bash", &json!({"command": "echo hi"})));
        assert!(tool_may_edit_files(
            "bash",
            &json!({"command": "echo hi > notes.txt"})
        ));
        assert!(tool_may_edit_files("edit", &json!({"path": "src/main.rs"})));

        let mut app = test_app();
        app.git.files.push(crate::git::DiffFile {
            path: "already-dirty.rs".into(),
            status: "M".into(),
            staged: false,
            unstaged: true,
            added: 1,
            removed: 0,
            diff_lines: vec!["+x".into()],
        });
        app.handle_rpc_event(RpcEvent::AgentStart);
        app.handle_rpc_event(RpcEvent::ToolStart {
            tool_call_id: "c1".into(),
            tool_name: "bash".into(),
            args: json!({"command": "env | grep -i '^PI_' | sort"}),
        });
        app.handle_rpc_event(RpcEvent::ToolEnd {
            tool_call_id: "c1".into(),
            tool_name: "bash".into(),
            output: "PI_MODEL=ihub/qwen3.8-27b\n".into(),
            is_error: false,
            duration_ms: Some(5),
        });
        app.handle_rpc_event(RpcEvent::AgentEnd);
        assert_eq!(app.git.files.len(), 1);
        assert_eq!(app.git.files[0].path, "already-dirty.rs");
        assert!(!app.turn_may_edit);
    }

    #[test]
    fn paste_clipboard_inserts_copied_conversation_text_into_composer() {
        let mut app = test_app();
        app.clipboard = "from the conversation".into();
        app.input = "Hello ".into();
        app.cursor = app.input.len();
        app.paste_clipboard();
        assert_eq!(app.input, "Hello from the conversation");
        assert_eq!(app.focus, FocusPane::Composer);
    }

    #[test]
    fn cycle_backend_queues_switch_for_the_open_conversation() {
        let mut app = test_app();
        app.available_backends = vec![BackendKind::Pi, BackendKind::Agy];
        app.backend = BackendKind::Pi;
        app.pending_actions.clear();
        app.cycle_backend();
        assert!(matches!(
            app.pending_actions.last(),
            Some(PendingAction::SwitchActiveBackend(BackendKind::Agy))
        ));
    }

    #[test]
    fn app_diff_stage_commit_discard_and_worktree_commands_end_to_end() {
        let sandbox =
            std::env::temp_dir().join(format!("agent-tui-app-git-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sandbox);
        let repo = sandbox.join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        let git_run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(out.status.success());
        };
        git_run(&["init", "-b", "main"]);
        git_run(&["config", "user.email", "test@example.com"]);
        git_run(&["config", "user.name", "Test"]);
        std::fs::write(repo.join("a.txt"), "v1\n").unwrap();
        git_run(&["add", "a.txt"]);
        git_run(&["commit", "-m", "init"]);

        // Create a worktree and point App at it
        let wt = crate::git::create_session_worktree(&repo, Some("main"), "e2e").unwrap();
        let mut app = App::new(wt.path.clone(), "pi".into());
        app.active_worktree_repo = Some(wt.repo_root.clone());

        // Modify file in worktree, toggle stage, commit via `/commit`
        std::fs::write(wt.path.join("a.txt"), "v2\n").unwrap();
        app.refresh_git_and_files();
        assert_eq!(app.git.files.len(), 1);
        assert!(!app.git.files[0].staged);

        app.toggle_stage_selected_diff();
        assert!(app.git.files[0].staged);

        app.submit_git_commit("feat: update in worktree");
        assert!(app.git.files.is_empty());

        // Palette `wt_list` adds a system message listing worktrees
        app.execute_palette_action("wt_list");
        assert!(app.items.iter().any(|it| matches!(
            it,
            ChatItem::System { text, is_error: false } if text.contains("Git worktrees:")
        )));

        // Palette `wt_clean` removes clean worktree (and deletes its `agent/*` branch) and returns App to main repo
        app.execute_palette_action("wt_clean");
        assert!(app.active_worktree_repo.is_none());
        assert_eq!(
            std::fs::canonicalize(&app.cwd).unwrap(),
            std::fs::canonicalize(&repo).unwrap()
        );
        assert!(!wt.path.exists());

        // Test discard flow on main repo
        std::fs::write(repo.join("scratch.txt"), "temp\n").unwrap();
        app.refresh_git_and_files();
        assert_eq!(app.git.files.len(), 1);
        app.open_discard_diff_modal();
        assert!(matches!(
            app.modal,
            ActiveModal::ConfirmDiscard {
                ref file,
                is_untracked: true
            } if file == "scratch.txt"
        ));
        app.confirm_discard_diff("scratch.txt", true);
        assert!(app.git.files.is_empty());

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn permissions_notifications_and_scheduler_integration() {
        let mut app = test_app();
        // Pi does not support permission policies; switching to Agy enables FullAuto/Ask/ReadOnly
        app.backend = BackendKind::Agy;
        app.sync_active_backend_capabilities();
        // Default permission policy is Turbo (FullAuto)
        assert_eq!(app.permission_policy, PermissionPolicy::FullAuto);

        // Permission policy switches via API / palette
        app.set_permission_policy(PermissionPolicy::Ask);
        assert_eq!(app.permission_policy, PermissionPolicy::Ask);
        assert!(matches!(
            app.pending_actions.pop(),
            Some(PendingAction::SetPermissionPolicy(PermissionPolicy::Ask))
        ));

        app.set_permission_policy(PermissionPolicy::FullAuto);
        assert_eq!(app.permission_policy, PermissionPolicy::FullAuto);

        // Switching to Cursor clamps unsupported ReadOnly policy back to FullAuto
        app.backend = BackendKind::Cursor;
        app.permission_policy = PermissionPolicy::ReadOnly;
        app.sync_active_backend_capabilities();
        assert_eq!(app.permission_policy, PermissionPolicy::FullAuto);
        app.backend = BackendKind::Agy;

        // PermissionRequest opens PermissionPrompt modal
        app.handle_rpc_event(RpcEvent::PermissionRequest {
            request_id: json!(7),
            tool_name: "bash".into(),
            detail: "cargo test".into(),
            allow_option_id: "allow_once".into(),
        });
        assert!(matches!(
            app.modal,
            ActiveModal::PermissionPrompt { ref tool_name, .. } if tool_name == "bash"
        ));
        app.modal = ActiveModal::None;

        // AgentEnd triggers Notify when notify_on_complete is true
        app.config.notify_on_complete = true;
        app.items.push(ChatItem::User { text: "hi".into() });
        app.pending_actions.clear();
        app.handle_rpc_event(RpcEvent::AgentEnd);
        assert!(app
            .pending_actions
            .iter()
            .any(|a| matches!(a, PendingAction::Notify(_))));

        // Disabled notification does not emit Notify
        app.config.notify_on_complete = false;
        app.pending_actions.clear();
        app.handle_rpc_event(RpcEvent::AgentEnd);
        assert!(!app
            .pending_actions
            .iter()
            .any(|a| matches!(a, PendingAction::Notify(_))));

        // Scheduler: add via handle_schedule_command (Automations modal), list, defer while streaming, fire when idle
        app.handle_schedule_command("1s check status");
        assert_eq!(app.scheduler.len(), 1);

        // Add an already-due task to verify poll_scheduler fires only when idle
        let past = Instant::now() - std::time::Duration::from_secs(5);
        app.scheduler.add_at(
            std::time::Duration::from_secs(1),
            false,
            "auto ping".into(),
            past,
        );
        app.is_streaming = true;
        app.pending_actions.clear();
        app.poll_scheduler();
        assert!(
            app.pending_actions.is_empty(),
            "must not fire while streaming"
        );

        app.is_streaming = false;
        app.poll_scheduler();
        assert!(app
            .pending_actions
            .iter()
            .any(|a| matches!(a, PendingAction::SendPrompt(p) if p.contains("auto ping"))));

        app.execute_palette_action("sched_clear");
        assert!(app.scheduler.is_empty());
    }

    #[test]
    fn archive_rename_dedup_and_project_add_end_to_end() {
        let proj = std::env::temp_dir().join(format!("ag-e2e-proj-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&proj);
        let proj_canon = std::fs::canonicalize(&proj).unwrap_or(proj.clone());
        let mut app = App::new(proj_canon.clone(), "/usr/bin/pi".into());
        let store_dir = std::env::temp_dir().join(format!("ag-e2e-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&store_dir);
        let _ = std::fs::create_dir_all(&store_dir);

        let saved = SavedSession {
            id: format!("e2e-sess-{}", std::process::id()),
            backend: BackendKind::Pi,
            cwd: proj_canon.clone(),
            worktree_path: None,
            branch: Some("main".into()),
            model_id: None,
            title: "Initial prompt title".into(),
            backend_session_id: None,
            updated_at: Utc::now(),
            archived: false,
            items: vec![SavedChatItem::User {
                text: "Initial prompt title".into(),
            }],
        };
        let path = session_store::save_session(&saved).unwrap();
        app.pin_workspace(proj_canon.clone());
        let group_idx = app
            .workspaces
            .iter()
            .position(|g| g.cwd == proj_canon)
            .expect("pinned workspace should be scanned");
        let session_idx = app.workspaces[group_idx]
            .sessions
            .iter()
            .position(|s| s.id == saved.id)
            .expect("saved session should appear under pinned project");

        // Live session with same unified_id must deduplicate the saved row in visible_sidebar_rows
        app.live_sessions.push(LiveSession {
            key: "s9".into(),
            title: "Initial prompt title".into(),
            custom_title: false,
            cwd: proj_canon.clone(),
            worktree_path: None,
            backend: BackendKind::Pi,
            backend_session_id: None,
            backend_sessions: HashMap::new(),
            last_backend_item_idx: HashMap::new(),
            pending_handoff: None,
            checkpoints: Vec::new(),
            unified_id: saved.id.clone(),
            items: vec![ChatItem::User {
                text: "Initial prompt title".into(),
            }],
            is_streaming: false,
            unread_done: false,
            waiting_permission: false,
            pi_state: PiState::default(),
            total_tokens: TokenUsage::default(),
        });
        let rows = app.visible_sidebar_rows();
        let live_count = rows
            .iter()
            .filter(|r| matches!(r, SidebarRow::LiveSession { .. }))
            .count();
        let saved_count = rows
            .iter()
            .filter(|r| matches!(r, SidebarRow::Session { .. }))
            .count();
        assert_eq!(live_count, 1);
        assert_eq!(
            saved_count, 0,
            "duplicate saved row should be hidden while live"
        );

        // Rename persisted session on disk and verify refresh_sessions keeps the new title
        app.rename_conversation(
            ConversationTarget::Saved {
                group_idx,
                session_idx,
            },
            "Renamed Conversation",
        );
        let reloaded = session_store::load_session_file(&path).unwrap();
        assert_eq!(reloaded.title, "Renamed Conversation");
        let group_idx = app
            .workspaces
            .iter()
            .position(|g| g.cwd == proj_canon)
            .unwrap();
        let session_idx = app.workspaces[group_idx]
            .sessions
            .iter()
            .position(|s| s.id == saved.id)
            .unwrap();
        assert_eq!(
            app.workspaces[group_idx].sessions[session_idx].title,
            "Renamed Conversation"
        );

        // Archive persisted session on disk and verify it disappears from refreshed sidebar
        app.archive_conversation(ConversationTarget::Saved {
            group_idx,
            session_idx,
        });
        let archived = session_store::load_session_file(&path).unwrap();
        assert!(archived.archived);
        let group_idx = app
            .workspaces
            .iter()
            .position(|g| g.cwd == proj_canon)
            .unwrap();
        assert!(
            !app.workspaces[group_idx]
                .sessions
                .iter()
                .any(|s| s.id == saved.id),
            "archived session must be removed from sidebar"
        );

        // Project [+] opens modal pre-filled with that project's folder
        app.open_new_agent_modal_in(Some(proj_canon.clone()));
        match &app.modal {
            ActiveModal::NewAgent(form) => {
                assert_eq!(form.folder, proj_canon.display().to_string());
            }
            other => panic!("expected NewAgent modal, got {other:?}"),
        }

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir_all(&proj);
        let _ = std::fs::remove_dir_all(&store_dir);
    }

    #[test]
    fn slash_commands_palette_and_new_agent_form_sync_to_backend_capabilities() {
        let mut app = test_app();

        // Pi: `/` strictly lists Pi's native commands (`/compact` + discovered `get_commands`), never TUI commands
        app.backend = BackendKind::Pi;
        app.sync_active_backend_capabilities();
        app.handle_rpc_event(RpcEvent::Commands(vec![PiCommandInfo {
            name: "mcp".into(),
            description: "Manage MCP servers".into(),
            source: "extension".into(),
        }]));
        app.input = "/".into();
        app.cursor = 1;
        app.update_completions();
        let pi_cmds: Vec<String> = app
            .completion_items
            .iter()
            .map(|(c, _)| c.clone())
            .collect();
        assert!(pi_cmds.iter().any(|c| c == "/compact"));
        assert!(pi_cmds.iter().any(|c| c == "/mcp"));
        assert!(!pi_cmds.iter().any(|c| c == "/sidebar" || c == "/yazi"));

        let pi_pal: Vec<&str> = App::palette_entries_for_backend(BackendKind::Pi)
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        assert!(pi_pal.contains(&"compact"));
        assert!(pi_pal.contains(&"think"));
        assert!(pi_pal.contains(&"switch_backend"));
        assert!(pi_pal.contains(&"automations"));
        assert!(!pi_pal.contains(&"perm"));

        // Agy: `/` strictly lists ACP `available_commands_update` commands; Command Palette has perm & think
        app.backend = BackendKind::Agy;
        app.pi_commands.clear();
        app.sync_active_backend_capabilities();
        app.handle_rpc_event(RpcEvent::Commands(vec![
            PiCommandInfo {
                name: "goal".into(),
                description: "Run until finished".into(),
                source: "acp".into(),
            },
            PiCommandInfo {
                name: "compact".into(),
                description: "Compact conversation".into(),
                source: "acp".into(),
            },
        ]));
        app.input = "/".into();
        app.cursor = 1;
        app.update_completions();
        assert_eq!(app.completion_items.len(), 2);
        assert!(app.completion_items.iter().any(|(c, _)| c == "/goal"));
        assert!(app.completion_items.iter().any(|(c, _)| c == "/compact"));
        assert!(!app.completion_items.iter().any(|(c, _)| c == "/perm "));

        // Cursor: exposes no native slash commands -> `/` shows empty list
        app.backend = BackendKind::Cursor;
        app.sync_active_backend_capabilities();
        app.input = "/".into();
        app.cursor = 1;
        app.update_completions();
        assert!(app.completion_items.is_empty());

        let agy_pal: Vec<&str> = App::palette_entries_for_backend(BackendKind::Agy)
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        assert!(agy_pal.contains(&"perm"));
        assert!(agy_pal.contains(&"think"));
        assert!(!agy_pal.contains(&"compact"));

        // NewAgentForm syncs parameters when switching backend & keeps worktree locked ON in git repos
        let mut form = NewAgentForm {
            backend: BackendKind::Agy,
            folder: "/tmp/repo".into(),
            branches: vec!["main".into()],
            branch_idx: 0,
            use_worktree: false,
            model_idx: 99,
            permission_policy: PermissionPolicy::ReadOnly,
            mode: AgentMode::Plan,
            thinking_idx: 4,
            field: 0,
        };
        form.backend = BackendKind::Cursor;
        let cur_models = app.models_for_backend(BackendKind::Cursor).to_vec();
        form.sync_to_backend(&cur_models);
        assert!(form.use_worktree, "worktree must always be ON in git repos");
        assert_eq!(form.model_idx, 0);
        assert_eq!(
            form.permission_policy,
            PermissionPolicy::FullAuto,
            "Cursor does not support ReadOnly, must clamp to FullAuto"
        );
    }

    #[test]
    fn matrix_invariants_and_crash_safety_regressions() {
        // 1. Every backend x representative model: `/` never exposes agent-tui UI commands,
        //    and palette/capabilities/thinking stay consistent.
        let tui_cmds = [
            "/sidebar",
            "/yazi",
            "/customize",
            "/wt",
            "/perm",
            "/quit",
            "/diff",
        ];
        let sample_models = [
            "gemini-4-neon",
            "ihub/qwen3.8-27b",
            "north-mini",
            "claude-opus",
            "gpt-5.3-codex",
            "auto",
            "default",
        ];
        for kind in BackendKind::ALL {
            for mid in sample_models {
                let mut app = test_app();
                app.backend = kind;
                app.pi_state.model = Some(ModelInfo {
                    id: mid.into(),
                    name: mid.into(),
                    provider: kind.badge().into(),
                    reasoning: true,
                    context_window: 0,
                    max_tokens: 0,
                });
                app.sync_active_backend_capabilities();
                app.input = "/".into();
                app.cursor = 1;
                app.update_completions();
                for forbidden in tui_cmds {
                    assert!(
                        !app.completion_items
                            .iter()
                            .any(|(c, _)| c.trim() == forbidden),
                        "Backend {kind:?} model {mid} leaked TUI command {forbidden} into `/`"
                    );
                }
                let pal = app.palette_entries();
                let has_think = !app.active_thinking_levels().is_empty();
                assert_eq!(
                    pal.iter().any(|(id, _, _)| *id == "think"),
                    has_think,
                    "Palette `think` out of sync with active_thinking_levels for {kind:?}/{mid}"
                );
                assert_eq!(
                    pal.iter().any(|(id, _, _)| *id == "perm"),
                    kind.capabilities().supports_permissions(),
                    "Palette `perm` out of sync for {kind:?}"
                );
                assert!(pal.iter().any(|(id, _, _)| *id == "switch_backend"));
                assert!(pal.iter().any(|(id, _, _)| *id == "automations"));
                assert!(pal.iter().any(|(id, _, _)| *id == "abort"));
            }
        }

        // 2. Ctrl+W on multi-byte UTF-8 whitespace (NBSP + CJK space) must never panic
        let mut app = test_app();
        app.insert_str("hello\u{00A0}world\u{3000}test");
        app.delete_prev_word();
        assert_eq!(app.input, "hello\u{00A0}world\u{3000}");
        app.delete_prev_word();
        assert_eq!(app.input, "hello\u{00A0}");

        // 3. Home + accept_completion while popup open must never panic
        app.clear_input();
        app.insert_str("check @hel");
        assert!(app.completion_trigger.is_some());
        app.cursor = 0;
        assert!(!app.accept_completion());

        // 4. Non-steering backend blocks Steer while streaming and preserves input
        app.backend = BackendKind::Agy;
        app.is_streaming = true;
        app.input = "keep my prompt".into();
        app.cursor = app.input.len();
        app.pending_actions.clear();
        app.submit_composer();
        assert!(app.pending_actions.is_empty());
        assert_eq!(app.input, "keep my prompt");

        // 5. Background ACP & post-tool replies must NOT be dropped in handle_rpc_event_for
        app.backend = BackendKind::Agy;
        app.is_streaming = false;
        app.live_sessions.push(LiveSession {
            key: "bg-agy".into(),
            title: "BG".into(),
            custom_title: false,
            cwd: app.cwd.clone(),
            worktree_path: None,
            backend: BackendKind::Agy,
            backend_session_id: None,
            backend_sessions: HashMap::new(),
            last_backend_item_idx: HashMap::new(),
            pending_handoff: None,
            checkpoints: Vec::new(),
            unified_id: "uid-bg".into(),
            items: vec![ChatItem::User { text: "hi".into() }],
            is_streaming: true,
            unread_done: false,
            waiting_permission: false,
            pi_state: PiState::default(),
            total_tokens: TokenUsage::default(),
        });
        app.handle_rpc_event_for("bg-agy", RpcEvent::TextDelta("Hello from ACP".into()));
        app.handle_rpc_event_for(
            "bg-agy",
            RpcEvent::ToolStart {
                tool_call_id: "t1".into(),
                tool_name: "read".into(),
                args: json!({"path": "a.rs"}),
            },
        );
        app.handle_rpc_event_for(
            "bg-agy",
            RpcEvent::ToolEnd {
                tool_call_id: "t1".into(),
                tool_name: "read".into(),
                output: "ok".into(),
                is_error: false,
                duration_ms: None,
            },
        );
        app.handle_rpc_event_for("bg-agy", RpcEvent::TextDelta("Post-tool reply".into()));
        app.handle_rpc_event_for("bg-agy", RpcEvent::AgentEnd);
        let bg = app
            .live_sessions
            .iter()
            .find(|s| s.key == "bg-agy")
            .unwrap();
        assert!(!bg.is_streaming);
        assert!(bg.items.iter().any(|it| matches!(
            it,
            ChatItem::Assistant { text, streaming: false, .. } if text == "Post-tool reply"
        )));

        // 6. Chained/piped/unknown shell commands must trigger diff refresh
        assert!(tool_may_edit_files(
            "bash",
            &json!({"command": "echo hi && rm -rf tmp"})
        ));
        assert!(tool_may_edit_files(
            "bash",
            &json!({"command": "cat a | tee b"})
        ));
        assert!(tool_may_edit_files(
            "bash",
            &json!({"command": "find . -delete"})
        ));
        assert!(tool_may_edit_files(
            "bash",
            &json!({"command": "git branch -D feat"})
        ));
        assert!(tool_may_edit_files("bash", &json!({})));
        assert!(!tool_may_edit_files(
            "bash",
            &json!({"command": "git status | head -n 5"})
        ));
        assert!(!tool_may_edit_files(
            "bash",
            &json!({"command": "git branch -a"})
        ));

        // 7. Wide Unicode drag-selection text matches display columns
        let lines = vec![(2u16, 5u16, "⚡Hello".to_string())];
        // `⚡` occupies cols 0..2 (screen x=2..4); `H` is at x=4
        assert_eq!(App::chat_selection_text(&lines, (4, 5), (8, 5)), "Hello");
        // Drag ending left of line_x=2 selects nothing
        assert_eq!(App::chat_selection_text(&lines, (0, 5), (1, 5)), "");
    }

    #[test]
    fn backend_switch_builds_handoff_context_and_expands_at_diff_and_terminal() {
        let mut app = test_app();
        app.backend = BackendKind::Agy;
        app.items.push(ChatItem::User {
            text: "Inspect parser bug".into(),
        });
        app.items.push(ChatItem::Assistant {
            thinking: String::new(),
            thinking_expanded: false,
            text: "Found root cause in src/backend.rs".into(),
            streaming: false,
        });
        app.items.push(ChatItem::ToolCall {
            id: "tc1".into(),
            name: "read".into(),
            args: json!({"path": "src/backend.rs"}),
            output: "ok".into(),
            is_error: false,
            running: false,
            duration_ms: Some(4),
            expanded: false,
        });

        let handoff = HandoffContext {
            from_backend: BackendKind::Agy,
            from_item_idx: 0,
        };
        let briefing = app
            .build_handoff_prefix(&handoff)
            .expect("non-empty handoff");
        assert!(briefing.contains("CONVERSATION HANDOFF from agy-cli (Antigravity ACP)"));
        assert!(briefing.contains("Inspect parser bug"));
        assert!(briefing.contains("Found root cause in src/backend.rs"));
        assert!(briefing.contains("Tool: read (ok)"));
        assert!(briefing.len() <= 8000);

        app.backend = BackendKind::OpenCode;
        app.pending_handoff = Some(handoff);
        app.pending_actions.clear();
        app.input = "Finish the fix using @diff and @terminal".into();
        app.cursor = app.input.len();
        app.submit_composer();

        assert!(
            app.pending_handoff.is_none(),
            "handoff consumed on first turn"
        );
        // User bubble stays concise
        assert!(matches!(
            app.items.last(),
            Some(ChatItem::User { text }) if text == "Finish the fix using @diff and @terminal"
        ));
        // Outbound prompt contains handoff + @diff + @terminal expansions
        let outbound = app
            .pending_actions
            .iter()
            .find_map(|a| match a {
                PendingAction::SendPrompt(p) => Some(p.clone()),
                _ => None,
            })
            .expect("SendPrompt queued");
        assert!(outbound.contains("CONVERSATION HANDOFF from agy-cli (Antigravity ACP)"));
        assert!(outbound.contains("<git_diff>"));
        assert!(outbound.contains("<terminal_output>"));

        // `@diff` completion offers @diff & @terminal ahead of files
        app.input = "check @d".into();
        app.cursor = app.input.len();
        app.update_completions();
        assert_eq!(
            app.completion_items.first().map(|(c, _)| c.as_str()),
            Some("@diff")
        );
    }

    #[test]
    fn background_permission_queues_and_jump_to_attention_opens_prompt() {
        let mut app = test_app();
        app.active_session_key = "s1".into();
        app.live_sessions.push(LiveSession {
            key: "s2".into(),
            title: "Worker Task".into(),
            custom_title: false,
            cwd: app.cwd.clone(),
            worktree_path: None,
            backend: BackendKind::Agy,
            backend_session_id: Some("agy-s2".into()),
            backend_sessions: HashMap::new(),
            last_backend_item_idx: HashMap::new(),
            pending_handoff: None,
            checkpoints: Vec::new(),
            unified_id: "uid-worker".into(),
            items: vec![ChatItem::User {
                text: "Run refactor".into(),
            }],
            is_streaming: true,
            unread_done: false,
            waiting_permission: false,
            pi_state: PiState::default(),
            total_tokens: TokenUsage::default(),
        });

        app.handle_rpc_event_for(
            "s2",
            RpcEvent::PermissionRequest {
                request_id: json!(42),
                tool_name: "bash".into(),
                detail: "rm -rf build".into(),
                allow_option_id: "allow_once".into(),
            },
        );
        // Duplicate request_id for same session does not double-queue
        app.handle_rpc_event_for(
            "s2",
            RpcEvent::PermissionRequest {
                request_id: json!(42),
                tool_name: "bash".into(),
                detail: "rm -rf build".into(),
                allow_option_id: "allow_once".into(),
            },
        );

        assert_eq!(app.attention_summary(), (1, 0));
        assert!(app.live_sessions[0].waiting_permission);

        app.jump_to_next_attention();
        assert_eq!(app.active_session_key, "s2");
        assert_eq!(app.attention_summary(), (0, 0));
        assert!(!app.live_sessions[0].waiting_permission);
        assert!(matches!(
            app.modal,
            ActiveModal::PermissionPrompt {
                ref tool_name,
                ref allow_option_id,
                ..
            } if tool_name == "bash" && allow_option_id == "allow_once"
        ));
    }

    #[test]
    fn rewind_to_checkpoint_aborts_streaming_and_truncates() {
        let mut app = test_app();
        app.items.push(ChatItem::User {
            text: "first".into(),
        });
        app.checkpoints.push(TurnCheckpoint {
            id: 1,
            item_idx: 0,
            prompt_preview: "first".into(),
            tree_oid: None,
            timestamp: "12:00:00".into(),
        });
        app.items.push(ChatItem::Assistant {
            thinking: String::new(),
            thinking_expanded: false,
            text: "streaming...".into(),
            streaming: true,
        });
        app.is_streaming = true;
        app.pending_actions.clear();

        app.rewind_to_checkpoint(0);

        assert!(!app.is_streaming);
        assert!(app.items.is_empty());
        assert!(app.checkpoints.is_empty());
        assert!(app
            .pending_actions
            .iter()
            .any(|a| matches!(a, PendingAction::Abort)));
    }

    #[test]
    fn concurrent_active_permission_requests_queue_and_clear_on_exit() {
        let mut app = test_app();
        app.active_session_key = "s1".into();

        app.handle_rpc_event(RpcEvent::PermissionRequest {
            request_id: json!(1),
            tool_name: "bash".into(),
            detail: "ls".into(),
            allow_option_id: "allow".into(),
        });
        // Second concurrent permission request must queue instead of overwriting the open prompt
        app.handle_rpc_event(RpcEvent::PermissionRequest {
            request_id: json!(2),
            tool_name: "edit".into(),
            detail: "src/main.rs".into(),
            allow_option_id: "allow".into(),
        });

        assert!(matches!(
            app.modal,
            ActiveModal::PermissionPrompt { ref tool_name, .. } if tool_name == "bash"
        ));
        assert_eq!(app.pending_permissions.len(), 1);

        // Answering first prompt allows opening the queued second prompt
        app.modal = ActiveModal::None;
        assert!(app.open_next_pending_permission_for_active());
        assert!(matches!(
            app.modal,
            ActiveModal::PermissionPrompt { ref tool_name, .. } if tool_name == "edit"
        ));
        assert!(app.pending_permissions.is_empty());

        // Queue another and verify ProcessExited clears both open prompt and active queue
        app.handle_rpc_event(RpcEvent::PermissionRequest {
            request_id: json!(3),
            tool_name: "write".into(),
            detail: "out.txt".into(),
            allow_option_id: "allow".into(),
        });
        assert_eq!(app.pending_permissions.len(), 1);
        app.handle_rpc_event(RpcEvent::ProcessExited(Some(1)));
        assert_eq!(app.modal, ActiveModal::None);
        assert!(app.pending_permissions.is_empty());
    }

    #[test]
    fn error_only_sessions_are_not_saved_and_stderr_attaches_to_exit() {
        let mut app = test_app();
        app.active_session_key = "s1".into();
        app.handle_rpc_event(RpcEvent::Stderr("Error: Model \"bad\" not found".into()));
        app.handle_rpc_event(RpcEvent::ProcessExited(Some(1)));

        assert!(matches!(
            app.items.last(),
            Some(ChatItem::System { text, is_error: true })
            if text.contains("exited (Some(1))") && text.contains("Model \"bad\" not found")
        ));
        app.save_active_session();
        assert!(
            app.live_sessions.is_empty(),
            "error-only sessions must not create ghost live_sessions"
        );
        assert!(!App::has_conversation_items(&app.items));
    }

    #[test]
    fn switch_to_live_session_zero_does_not_shift_after_saving_active() {
        let mut app = test_app();
        app.live_sessions.push(LiveSession {
            key: "s-existing".into(),
            title: "Existing Chat".into(),
            custom_title: false,
            cwd: app.cwd.clone(),
            worktree_path: None,
            backend: BackendKind::Pi,
            backend_session_id: None,
            backend_sessions: HashMap::new(),
            last_backend_item_idx: HashMap::new(),
            pending_handoff: None,
            checkpoints: Vec::new(),
            unified_id: "ut-existing".into(),
            items: vec![ChatItem::User {
                text: "existing prompt".into(),
            }],
            is_streaming: false,
            unread_done: false,
            waiting_permission: false,
            pi_state: PiState::default(),
            total_tokens: TokenUsage::default(),
        });

        app.active_session_key = "s-unsaved".into();
        app.active_unified_id = "ut-unsaved".into();
        app.items = vec![ChatItem::User {
            text: "unsaved active".into(),
        }];

        app.switch_to_live_session(0);
        assert_eq!(app.active_session_key, "s-existing");
        assert_eq!(app.active_unified_id, "ut-existing");
    }

    #[test]
    fn new_agent_form_clamps_thinking_and_tool_end_prefers_running_tool() {
        let models = vec![
            ModelInfo {
                id: "claude-opus".into(),
                name: "Claude Opus".into(),
                provider: "pi".into(),
                reasoning: true,
                context_window: 0,
                max_tokens: 0,
            },
            ModelInfo {
                id: "ihub/qwen3.8-27b".into(),
                name: "Qwen 3.8".into(),
                provider: "pi".into(),
                reasoning: true,
                context_window: 0,
                max_tokens: 0,
            },
        ];
        let mut form = NewAgentForm {
            backend: BackendKind::Pi,
            folder: "/tmp".into(),
            branches: Vec::new(),
            branch_idx: 0,
            use_worktree: false,
            model_idx: 0,
            permission_policy: PermissionPolicy::FullAuto,
            mode: AgentMode::Agent,
            thinking_idx: 4, // "high" on 5-level Pi default
            field: 4,
        };
        form.model_idx = 1; // switch to 4-level Qwen 3.8
        form.clamp_thinking(&models);
        assert!(form.thinking_idx < form.thinking_levels(&models).len());

        let mut app = test_app();
        app.items.push(ChatItem::ToolCall {
            id: "tool".into(),
            name: "read".into(),
            args: Value::Null,
            output: "first output".into(),
            is_error: false,
            running: false,
            duration_ms: None,
            expanded: false,
        });
        app.items.push(ChatItem::ToolCall {
            id: "tool".into(),
            name: "bash".into(),
            args: Value::Null,
            output: String::new(),
            is_error: false,
            running: true,
            duration_ms: None,
            expanded: false,
        });
        app.handle_rpc_event(RpcEvent::ToolEnd {
            tool_call_id: "tool".into(),
            tool_name: "bash".into(),
            output: "second output".into(),
            is_error: false,
            duration_ms: Some(10),
        });
        assert!(matches!(
            &app.items[0],
            ChatItem::ToolCall { output, .. } if output == "first output"
        ));
        assert!(matches!(
            &app.items[1],
            ChatItem::ToolCall { output, running: false, .. } if output == "second output"
        ));
    }
}
