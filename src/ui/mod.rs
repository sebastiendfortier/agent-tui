mod chat;
mod composer;
mod inspector;
pub mod modals;
pub mod sidebar;

use crate::app::{ActiveModal, App};
use crate::pi::sessions::shorten_path;
use crate::theme::Theme;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn spinner_char(tick: usize) -> &'static str {
    SPINNER[tick % SPINNER.len()]
}

pub fn render(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    app.hits = Default::default();

    // Paint deep slate background
    frame.render_widget(
        Block::default().style(Style::default().bg(Theme::bg())),
        area,
    );

    // Top bar (1 line) + main 3-pane body + bottom status bar (1 line)
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(8),
            Constraint::Length(1),
        ])
        .split(area);

    render_top_bar(frame, app, root[0]);
    render_body(frame, app, root[1]);
    render_bottom_bar(frame, app, root[2]);

    // Floating composer autocomplete popup (above composer)
    if !app.completion_items.is_empty() {
        composer::render_completions(frame, app);
    }

    // Centered modals
    if app.modal != ActiveModal::None {
        modals::render_modal(frame, app, area);
    }
}

fn render_top_bar(frame: &mut Frame, app: &mut App, area: Rect) {
    let backend_txt = format!(" ◈ {} ", app.backend.badge().to_uppercase());
    app.hits.backend_badge = Rect::new(area.x, area.y, backend_txt.chars().count() as u16, 1);
    let mut spans = vec![
        Span::styled(
            backend_txt,
            Style::default()
                .fg(Theme::bg())
                .bg(Theme::accent())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ", Style::default().bg(Theme::sidebar_bg())),
        Span::styled(
            shorten_path(&app.cwd),
            Style::default()
                .fg(Theme::text())
                .add_modifier(Modifier::BOLD),
        ),
    ];

    if let Some(ref branch) = app.git.branch {
        spans.push(Span::styled("  ⎇ ", Style::default().fg(Theme::muted())));
        spans.push(Span::styled(
            branch.clone(),
            Style::default().fg(Theme::accent_cyan()),
        ));
        if app.git.is_worktree || app.active_worktree_repo.is_some() {
            spans.push(Span::styled(
                " [WT]",
                Style::default()
                    .fg(Theme::purple())
                    .add_modifier(Modifier::BOLD),
            ));
        }
    }

    if !app.git.files.is_empty() {
        spans.push(Span::styled("  ", Style::default()));
        spans.push(Span::styled(
            format!("+{}", app.git.total_added),
            Style::default().fg(Theme::green()),
        ));
        spans.push(Span::styled(" ", Style::default()));
        spans.push(Span::styled(
            format!("-{}", app.git.total_removed),
            Style::default().fg(Theme::red()),
        ));
    }

    if !app.scheduler.is_empty() {
        spans.push(Span::styled("  ", Style::default()));
        spans.push(Span::styled(
            format!("⏰{}", app.scheduler.len()),
            Style::default().fg(Theme::accent_cyan()),
        ));
    }

    let running_n = app.running_agent_count();
    if running_n > 0 {
        spans.push(Span::styled("   ", Style::default()));
        let lbl = if running_n > 1 {
            format!("{} {} Running", spinner_char(app.tick), running_n)
        } else {
            format!("{} Running", spinner_char(app.tick))
        };
        spans.push(Span::styled(
            lbl,
            Style::default()
                .fg(Theme::amber())
                .add_modifier(Modifier::BOLD),
        ));
    } else if app.is_compacting {
        spans.push(Span::styled("   ", Style::default()));
        spans.push(Span::styled(
            format!("{} Compacting", spinner_char(app.tick)),
            Style::default().fg(Theme::purple()),
        ));
    }

    // Right-aligned clickable action buttons + token counter
    let ctx = app.context_window();
    let tok_str = if app.total_tokens.total > 0 && ctx > 0 {
        format!(" {} / {}k ", format_k(app.total_tokens.total), ctx / 1000)
    } else {
        String::new()
    };
    let mouse_btn = if app.mouse_capture {
        " Mouse:ON "
    } else {
        " Mouse:OFF (F9) "
    };
    let (perm_n, done_n) = app.attention_summary();
    let attn_btn = if perm_n > 0 {
        format!(" ! {perm_n} approval ")
    } else if done_n > 0 {
        format!(" ★ {done_n} done ")
    } else {
        String::new()
    };
    let show_attn = !attn_btn.is_empty();
    let show_perm = app.backend.capabilities().supports_permissions();
    let perm_btn = if show_perm {
        format!(" {} ", app.permission_policy.badge())
    } else {
        String::new()
    };
    let cust_btn = " ⚙ Customize ";
    let help_btn = " ? Help ";

    use unicode_width::UnicodeWidthStr;
    let tok_w = UnicodeWidthStr::width(tok_str.as_str());
    let attn_w = UnicodeWidthStr::width(attn_btn.as_str());
    let perm_w = UnicodeWidthStr::width(perm_btn.as_str());
    let mouse_w = UnicodeWidthStr::width(mouse_btn);
    let cust_w = UnicodeWidthStr::width(cust_btn);
    let help_w = UnicodeWidthStr::width(help_btn);

    let right_len = tok_w
        + if show_attn { attn_w + 1 } else { 0 }
        + if show_perm { perm_w + 1 } else { 0 }
        + mouse_w
        + cust_w
        + help_w
        + 2;
    let left_len: usize = spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    let pad = (area.width as usize).saturating_sub(left_len + right_len);

    let mut rx = area.x + (left_len + pad + tok_w) as u16;
    if show_attn {
        let aw = attn_w as u16;
        app.hits.attention_pill = Rect::new(rx, area.y, aw, 1);
        rx += aw + 1;
    } else {
        app.hits.attention_pill = Rect::default();
    }
    if show_perm {
        let pw = perm_w as u16;
        app.hits.perm_badge_btn = Rect::new(rx, area.y, pw, 1);
        rx += pw + 1;
    } else {
        app.hits.perm_badge_btn = Rect::default();
    }
    let mw = mouse_w as u16;
    app.hits.mouse_toggle_btn = Rect::new(rx, area.y, mw, 1);
    rx += mw + 1;
    let cw = cust_w as u16;
    app.hits.customize_btn = Rect::new(rx, area.y, cw, 1);
    rx += cw + 1;
    let hw = help_w as u16;
    app.hits.help_btn = Rect::new(rx, area.y, hw, 1);

    spans.push(Span::raw(" ".repeat(pad)));
    if !tok_str.is_empty() {
        spans.push(Span::styled(tok_str, Style::default().fg(Theme::muted())));
    }
    if show_attn {
        let attn_col = if perm_n > 0 {
            Theme::amber()
        } else {
            Theme::green()
        };
        spans.push(Span::styled(
            attn_btn,
            Style::default()
                .fg(Theme::bg())
                .bg(attn_col)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    if show_perm {
        let perm_col = match app.permission_policy {
            crate::config::PermissionPolicy::FullAuto => Theme::amber(),
            crate::config::PermissionPolicy::Ask => Theme::accent_cyan(),
            crate::config::PermissionPolicy::ReadOnly => Theme::green(),
        };
        spans.push(Span::styled(
            perm_btn,
            Style::default()
                .fg(perm_col)
                .bg(Theme::pill_bg())
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    spans.push(Span::styled(
        mouse_btn,
        Style::default()
            .fg(if app.mouse_capture {
                Theme::green()
            } else {
                Theme::amber()
            })
            .bg(Theme::pill_bg()),
    ));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        cust_btn,
        Style::default().fg(Theme::text_soft()).bg(Theme::pill_bg()),
    ));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        help_btn,
        Style::default()
            .fg(Theme::accent_cyan())
            .bg(Theme::pill_bg()),
    ));

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(Theme::sidebar_bg())),
        area,
    );
}

fn render_body(frame: &mut Frame, app: &mut App, area: Rect) {
    let mut constraints = Vec::new();
    let show_left = app.show_sidebar && area.width >= 70;
    let show_right = app.show_inspector && area.width >= 95;

    let max_left = ((u32::from(area.width) * 55) / 100) as u16;
    let max_right = ((u32::from(area.width) * 75) / 100) as u16;
    let left_w = app.sidebar_width.clamp(18, max_left.max(18));
    let right_w = app.inspector_width.clamp(24, max_right.max(24));

    if show_left {
        constraints.push(Constraint::Length(left_w));
    }
    constraints.push(Constraint::Min(28));
    if show_right {
        constraints.push(Constraint::Length(right_w));
    }

    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(constraints)
        .split(area);

    let mut idx = 0;
    if show_left {
        let rect = panes[idx];
        app.hits.sidebar_rect = rect;
        app.hits.left_divider_x = Some(rect.x + rect.width.saturating_sub(1));
        sidebar::render(frame, app, rect);
        idx += 1;
    }

    let center_rect = panes[idx];
    idx += 1;

    // Split center into Chat Timeline + draggable Composer
    let min_input_h = (app.input.lines().count().max(1) as u16 + 4).min(12);
    let max_comp_h = center_rect.height.saturating_sub(6).max(5);
    let composer_h = app.composer_height.max(min_input_h).clamp(5, max_comp_h);
    let center_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(6), Constraint::Length(composer_h)])
        .split(center_rect);

    app.hits.chat_rect = center_chunks[0];
    app.hits.composer_rect = center_chunks[1];
    app.hits.center_divider_y = Some(center_chunks[1].y);

    chat::render(frame, app, center_chunks[0]);
    composer::render(frame, app, center_chunks[1]);

    if show_right {
        let rect = panes[idx];
        app.hits.inspector_rect = rect;
        app.hits.right_divider_x = Some(rect.x);
        inspector::render(frame, app, rect);
    }
}

fn render_bottom_bar(frame: &mut Frame, app: &App, area: Rect) {
    let line = if let Some(tip) = app.hover_tooltip() {
        Line::from(vec![
            Span::styled(" ℹ ", Style::default().fg(Theme::accent_cyan())),
            Span::styled(tip.to_string(), Style::default().fg(Theme::text())),
        ])
    } else if let Some(toast) = app.current_toast() {
        Line::from(vec![
            Span::styled(" ● ", Style::default().fg(Theme::accent())),
            Span::styled(toast.to_string(), Style::default().fg(Theme::text())),
        ])
    } else {
        Line::from(vec![
            Span::styled(" Alt+B", Style::default().fg(Theme::accent())),
            Span::styled(" Sidebar  ", Style::default().fg(Theme::muted())),
            Span::styled("Ctrl+R", Style::default().fg(Theme::accent())),
            Span::styled(" Inspector  ", Style::default().fg(Theme::muted())),
            Span::styled("Alt+M", Style::default().fg(Theme::accent())),
            Span::styled(" Model  ", Style::default().fg(Theme::muted())),
            Span::styled("F6", Style::default().fg(Theme::accent())),
            Span::styled(" Customize  ", Style::default().fg(Theme::muted())),
            Span::styled("F9", Style::default().fg(Theme::accent())),
            Span::styled(" Mouse/Copy  ", Style::default().fg(Theme::muted())),
            Span::styled("Drag borders", Style::default().fg(Theme::accent_cyan())),
            Span::styled(" Resize  ", Style::default().fg(Theme::muted())),
            Span::styled("Ctrl+Q", Style::default().fg(Theme::accent())),
            Span::styled(" Quit", Style::default().fg(Theme::muted())),
        ])
    };

    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(Theme::sidebar_bg())),
        area,
    );
}

fn format_k(n: u64) -> String {
    if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{ChatItem, CustomTab, InspectorTab};
    use crate::git::DiffFile;
    use crate::pi::rpc::ModelInfo;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use serde_json::json;

    fn render_to_string(app: &mut App, w: u16, h: u16) -> String {
        let backend = TestBackend::new(w, h);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| render(f, app)).unwrap();
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..h {
            for x in 0..w {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn make_app() -> App {
        let dir = std::env::temp_dir().join(format!("agent-tui-ui-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("main.rs"), "fn main() {\n    // hello\n}\n").unwrap();
        let mut app = App::new(dir, "/usr/bin/pi".to_string());
        app.workspace_files = vec!["main.rs".to_string()];
        app.selected_file = 0;
        app.file_preview_path.clear();
        app.load_selected_file_preview();
        app.models = vec![ModelInfo {
            id: "example/qwen-coder".into(),
            name: "Qwen Coder".into(),
            provider: "openai".into(),
            reasoning: true,
            context_window: 229376,
            max_tokens: 32768,
        }];
        app.pi_state.model = Some(app.models[0].clone());
        app
    }

    #[test]
    fn renders_three_pane_welcome_and_model_pill() {
        let mut app = make_app();
        let screen = render_to_string(&mut app, 140, 40);
        assert!(screen.contains("Antigravity"));
        assert!(screen.contains("Conversation"));
        assert!(screen.contains("Workspace & Terminal"));
        assert!(screen.contains("Qwen Coder"));
        assert!(screen.contains("+ New Conversation"));
        assert!(screen.contains("Automations"));
        assert!(screen.contains("Customizations"));
        assert!(screen.contains("PROJECTS"));
        assert!(screen.contains("Mouse:ON"));
    }

    #[test]
    fn renders_chat_timeline_with_thinking_and_inline_edit_diff() {
        let mut app = make_app();
        app.items.push(ChatItem::User {
            text: "Fix bug in main.rs".into(),
        });
        app.items.push(ChatItem::Assistant {
            thinking: "Need to check line 2".into(),
            thinking_expanded: true,
            text: "Updated `main.rs` cleanly.".into(),
            streaming: false,
        });
        app.items.push(ChatItem::ToolCall {
            id: "t1".into(),
            name: "edit".into(),
            args: json!({
                "path": "main.rs",
                "oldText": "let x = 1;\n",
                "newText": "let x = 2;\n"
            }),
            output: "ok".into(),
            is_error: false,
            running: false,
            duration_ms: Some(12),
            expanded: true,
        });
        let screen = render_to_string(&mut app, 140, 40);
        assert!(screen.contains("Fix bug in main.rs"));
        assert!(screen.contains("Need to check line 2"));
        assert!(screen.contains("edit"));
        assert!(screen.contains("- let x = 1;"));
        assert!(screen.contains("+ let x = 2;"));
    }

    #[test]
    fn renders_inspector_diffs_files_and_tools_tabs() {
        let mut app = make_app();
        app.git.branch = Some("main".into());
        app.git.files = vec![DiffFile {
            path: "main.rs".into(),
            status: "M".into(),
            staged: false,
            unstaged: true,
            added: 2,
            removed: 1,
            diff_lines: vec![
                "@@ -1,2 +1,3 @@".into(),
                "-old line".into(),
                "+new line".into(),
            ],
        }];
        app.inspector_tab = InspectorTab::Diffs;
        let s_diffs = render_to_string(&mut app, 140, 40);
        assert!(s_diffs.contains("yazi"));
        assert!(s_diffs.contains("main.rs"));
        assert!(s_diffs.contains("+new line"));

        app.inspector_tab = InspectorTab::Files;
        let s_files = render_to_string(&mut app, 140, 40);
        assert!(s_files.contains("fn main()"));
        assert!(s_files.contains("@mention"));

        app.items.push(ChatItem::ToolCall {
            id: "1".into(),
            name: "bash".into(),
            args: json!({"command": "cargo test"}),
            output: "all passed".into(),
            is_error: false,
            running: false,
            duration_ms: Some(99),
            expanded: false,
        });
        app.inspector_tab = InspectorTab::Tools;
        let s_tools = render_to_string(&mut app, 140, 40);
        assert!(s_tools.contains("cargo test"));
        assert!(s_tools.contains("all passed"));
    }

    #[test]
    fn renders_all_modals_and_narrow_terminal_without_panic() {
        let mut app = make_app();
        app.modal = ActiveModal::ModelPicker { selected: 0 };
        assert!(render_to_string(&mut app, 120, 34).contains("example/qwen-coder"));

        app.modal = ActiveModal::CommandPalette {
            query: "model".into(),
            selected: 0,
        };
        assert!(render_to_string(&mut app, 120, 34).contains("Switch Model"));

        for tab in [
            CustomTab::Rules,
            CustomTab::Mcp,
            CustomTab::Extensions,
            CustomTab::Settings,
        ] {
            app.modal = ActiveModal::Customizations { tab, selected: 0 };
            assert!(render_to_string(&mut app, 120, 34).contains("Customizations"));
        }

        app.modal = ActiveModal::Help;
        assert!(render_to_string(&mut app, 120, 34).contains("Keyboard & Mouse Shortcuts"));

        app.open_new_agent_modal();
        let new_agent_screen = render_to_string(&mut app, 120, 34);
        assert!(new_agent_screen.contains("+ New Conversation"));
        assert!(new_agent_screen.contains("Branch"));
        assert!(new_agent_screen.contains("Worktree"));
        assert!(new_agent_screen.contains("Start Agent in Folder"));

        // Diff comment, git commit, and confirm discard modals
        app.modal = ActiveModal::DiffComment {
            file: "main.rs".into(),
            diff_line: Some("+let x = 1;".into()),
            input: "rename x".into(),
        };
        let dc_screen = render_to_string(&mut app, 120, 34);
        assert!(dc_screen.contains("Inline Diff Comment: main.rs"));
        assert!(dc_screen.contains("rename x"));

        app.modal = ActiveModal::GitCommit {
            message: "feat: clean".into(),
            staged_count: 2,
        };
        let gc_screen = render_to_string(&mut app, 120, 34);
        assert!(gc_screen.contains("Git Commit"));
        assert!(gc_screen.contains("2 staged file(s)"));

        app.modal = ActiveModal::ConfirmDiscard {
            file: "main.rs".into(),
            is_untracked: false,
        };
        assert!(render_to_string(&mut app, 120, 34).contains("Discard Changes?"));

        app.checkpoints.push(crate::app::TurnCheckpoint {
            id: 1,
            item_idx: 0,
            prompt_preview: "initial prompt".into(),
            tree_oid: Some("abc123".into()),
            timestamp: "12:00:00".into(),
        });
        app.modal = ActiveModal::Checkpoints { selected: 0 };
        let ck_screen = render_to_string(&mut app, 120, 34);
        assert!(ck_screen.contains("Turn Checkpoint"));
        assert!(ck_screen.contains("initial prompt"));
        let _ = render_to_string(&mut app, 20, 8);

        app.modal = ActiveModal::PermissionPrompt {
            request_id: json!(1),
            tool_name: "bash".into(),
            detail: "cargo test".into(),
            allow_option_id: "allow_once".into(),
        };
        let perm_screen = render_to_string(&mut app, 120, 34);
        assert!(perm_screen.contains("Tool Permission Request"));
        assert!(perm_screen.contains("cargo test"));

        // EditConfigText modal (settings text editor)
        app.config.pi_extra_args = "-e ~/ss/superpowers".into();
        app.modal = ActiveModal::EditConfigText {
            field: "pi_extra_args".into(),
            input: "-e ~/ss/superpowers".into(),
        };
        let ect_screen = render_to_string(&mut app, 120, 34);
        assert!(ect_screen.contains("pi_extra_args"));
        assert!(ect_screen.contains("-e ~/ss/superpowers"));

        // Settings tab row 7 (Pi extra args) renders with its value
        app.modal = ActiveModal::Customizations {
            tab: CustomTab::Settings,
            selected: 7,
        };
        let st8_screen = render_to_string(&mut app, 120, 34);
        assert!(st8_screen.contains("Pi extra args"));
        assert!(st8_screen.contains("-e ~/ss/superpowers"));

        // Worktree badge & Turbo permission badge in top bar (permission badge shown for capable backends, hidden for Pi)
        app.modal = ActiveModal::None;
        app.git.branch = Some("agent/s2".into());
        app.git.is_worktree = true;
        let pi_screen = render_to_string(&mut app, 120, 34);
        assert!(pi_screen.contains("[WT]"));
        assert!(!pi_screen.contains("Turbo"));

        app.backend = crate::backend::BackendKind::Agy;
        app.sync_active_backend_capabilities();
        let wt_screen = render_to_string(&mut app, 120, 34);
        assert!(wt_screen.contains("[WT]"));
        assert!(wt_screen.contains("Turbo"));
        // Agy has no separate thinking pill in the composer
        assert_eq!(app.hits.thinking_pill, Rect::default());

        // Narrow terminal responsive layout (hides sidebar & inspector cleanly)
        let narrow = render_to_string(&mut app, 60, 18);
        assert!(narrow.contains("Conversation"));
    }

    #[cfg(unix)]
    #[test]
    fn folder_browser_hides_unreadable_marks_readonly_and_follows_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let root = std::env::temp_dir().join(format!("agent-tui-fb-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("writable_proj")).unwrap();
        std::fs::create_dir_all(root.join("readonly_dir/nested_ok")).unwrap();
        std::fs::create_dir_all(root.join("secret_no_access")).unwrap();
        std::fs::create_dir_all(root.join("target_sitestore")).unwrap();
        symlink(root.join("target_sitestore"), root.join("ss_link")).unwrap();

        std::fs::set_permissions(
            root.join("readonly_dir"),
            std::fs::Permissions::from_mode(0o555),
        )
        .unwrap();
        std::fs::set_permissions(
            root.join("secret_no_access"),
            std::fs::Permissions::from_mode(0o000),
        )
        .unwrap();

        let mut app = make_app();
        app.open_new_agent_modal();
        let form = match app.modal.clone() {
            ActiveModal::NewAgent(f) => f,
            _ => unreachable!(),
        };

        let mut browser = crate::app::FolderBrowserState::open(root.clone(), form);
        assert!(browser.current_writable);

        let names: Vec<&str> = browser.entries.iter().map(|e| e.name.as_str()).collect();
        // Unreadable dir must be hidden!
        assert!(!names.contains(&"secret_no_access"));
        // Writable, symlink, and readable-but-readonly dirs are visible
        assert!(names.contains(&"writable_proj"));
        assert!(names.contains(&"readonly_dir"));
        assert!(names.contains(&"ss_link"));

        let link_entry = browser
            .entries
            .iter()
            .find(|e| e.name == "ss_link")
            .unwrap();
        assert!(link_entry.is_symlink);
        assert!(link_entry.writable);
        assert!(link_entry.symlink_target.is_some());

        let ro_entry = browser
            .entries
            .iter()
            .find(|e| e.name == "readonly_dir")
            .unwrap();
        assert!(!ro_entry.writable);

        // Render writable modal -> shows Select This Folder
        app.modal = ActiveModal::FolderBrowser(browser.clone());
        let writable_screen = render_to_string(&mut app, 120, 34);
        assert!(writable_screen.contains("Select This Folder"));
        assert!(writable_screen.contains("ss_link"));

        // Enter read-only dir -> current_writable becomes false, modal shows read-only warning
        browser.jump_to(root.join("readonly_dir"));
        assert!(!browser.current_writable);
        app.modal = ActiveModal::FolderBrowser(browser.clone());
        let ro_screen = render_to_string(&mut app, 120, 34);
        assert!(ro_screen.contains("Read-only folder"));
        assert!(!ro_screen.contains("Select This Folder"));

        // Restore perms and clean up
        let _ = std::fs::set_permissions(
            root.join("readonly_dir"),
            std::fs::Permissions::from_mode(0o755),
        );
        let _ = std::fs::set_permissions(
            root.join("secret_no_access"),
            std::fs::Permissions::from_mode(0o755),
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sidebar_icons_are_all_single_cell_width() {
        use unicode_width::UnicodeWidthStr;
        let icons = [
            sidebar::ICON_NEW,
            sidebar::ICON_AUTOMATIONS,
            sidebar::ICON_CUSTOMIZATIONS,
            sidebar::ICON_EXPANDED,
            sidebar::ICON_COLLAPSED,
            sidebar::ICON_FOLDER,
            sidebar::ICON_PROJECT_ADD,
            sidebar::ICON_ACTIVE,
            sidebar::ICON_WAITING_PERM,
            sidebar::ICON_UNREAD,
            sidebar::ICON_IDLE,
            sidebar::ICON_ARCHIVE,
            sidebar::ICON_MENU,
            sidebar::ICON_REMOVE,
        ];
        for icon in icons {
            assert_eq!(
                icon.width(),
                1,
                "Sidebar icon `{icon}` must be exactly 1 terminal cell wide"
            );
        }
        for tick in 0..SPINNER.len() {
            assert_eq!(spinner_char(tick).width(), 1);
        }
    }

    #[test]
    fn antigravity_sidebar_renders_projects_conversations_actions_busy_and_modals() {
        use crate::app::{ConversationTarget, LiveSession};
        use crate::backend::BackendKind;
        use crate::pi::rpc::{PiState, TokenUsage};
        use crate::pi::sessions::{SessionSummary, WorkspaceGroup};
        use chrono::Utc;
        use std::path::PathBuf;

        let mut app = make_app();
        let proj_a = std::env::temp_dir().join(format!("ag-proj-a-{}", std::process::id()));
        let proj_b = std::env::temp_dir().join(format!("ag-proj-b-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&proj_a);
        let _ = std::fs::create_dir_all(&proj_b);

        app.workspaces = vec![
            WorkspaceGroup {
                cwd: proj_a.clone(),
                label: "alpha-app".into(),
                collapsed: false,
                sessions: vec![SessionSummary {
                    id: "sess-1".into(),
                    path: proj_a.join("s1.json"),
                    cwd: proj_a.clone(),
                    title: "Fix login flow".into(),
                    modified: Utc::now(),
                    message_count: 3,
                    backend: BackendKind::Pi,
                    is_unified: true,
                    backend_session_id: None,
                    worktree_path: None,
                    model_id: None,
                }],
            },
            WorkspaceGroup {
                cwd: proj_b.clone(),
                label: "beta-lib".into(),
                collapsed: false,
                sessions: vec![],
            },
        ];
        app.live_sessions.push(LiveSession {
            key: "s2".into(),
            title: "Build sidebar UI".into(),
            custom_title: false,
            cwd: proj_a.clone(),
            worktree_path: None,
            backend: BackendKind::Pi,
            backend_session_id: None,
            backend_sessions: std::collections::HashMap::new(),
            last_backend_item_idx: std::collections::HashMap::new(),
            pending_handoff: None,
            checkpoints: Vec::new(),
            unified_id: "live-uid-2".into(),
            items: vec![ChatItem::User {
                text: "Build sidebar UI".into(),
            }],
            is_streaming: true,
            unread_done: false,
            waiting_permission: false,
            pi_state: PiState::default(),
            total_tokens: TokenUsage::default(),
        });
        app.scheduler
            .add(std::time::Duration::from_secs(60), true, "Run tests".into());

        let screen = render_to_string(&mut app, 140, 40);
        // Verify exact vertical order in left pane
        let pos_new = screen.find("+ New Conversation").unwrap();
        let pos_auto = screen.find("Automations").unwrap();
        let pos_cust = screen.find("Customizations").unwrap();
        let pos_proj = screen.find("PROJECTS").unwrap();
        let pos_a = screen.find("alpha-app").unwrap();
        let pos_live = screen.find("Build sidebar").unwrap();
        let pos_saved = screen.find("Fix login").unwrap();
        let pos_b = screen.find("beta-lib").unwrap();
        assert!(pos_new < pos_auto);
        assert!(pos_auto < pos_cust);
        assert!(pos_cust < pos_proj);
        assert!(pos_proj < pos_a);
        assert!(pos_a < pos_live);
        assert!(pos_live < pos_saved);
        assert!(pos_saved < pos_b);

        // Verify busy spinner, folder icon, archive & menu buttons, and hitboxes
        assert!(screen.contains(sidebar::ICON_FOLDER));
        assert!(screen.contains(sidebar::ICON_ARCHIVE));
        assert!(screen.contains(sidebar::ICON_MENU));
        assert!(screen.contains(spinner_char(app.tick)));
        assert_eq!(app.hits.sidebar_project_add_btns.len(), 2);
        assert_eq!(app.hits.sidebar_archive_btns.len(), 2);
        assert_eq!(app.hits.sidebar_menu_btns.len(), 2);

        // Verify Rename & Archive operations
        app.rename_conversation(
            ConversationTarget::Live { live_idx: 0 },
            "Custom Sidebar Title",
        );
        assert_eq!(app.live_sessions[0].title, "Custom Sidebar Title");
        assert!(app.live_sessions[0].custom_title);

        app.archive_conversation(ConversationTarget::Live { live_idx: 0 });
        assert!(app.live_sessions.is_empty());

        // Verify new modals render cleanly
        app.open_automations();
        let auto_screen = render_to_string(&mut app, 120, 34);
        assert!(auto_screen.contains("Automations"));
        assert!(auto_screen.contains("Run tests"));

        app.open_conversation_menu(ConversationTarget::Saved {
            group_idx: 0,
            session_idx: 0,
        });
        let menu_screen = render_to_string(&mut app, 120, 34);
        assert!(menu_screen.contains("Rename conversation"));
        assert!(menu_screen.contains("Archive conversation"));

        app.open_rename_conversation(ConversationTarget::Saved {
            group_idx: 0,
            session_idx: 0,
        });
        let rename_screen = render_to_string(&mut app, 120, 34);
        assert!(rename_screen.contains("Rename Conversation"));

        // Verify non-existent pinned paths are filtered out by scan_workspace_groups
        let bogus = PathBuf::from("/tmp/definitely-does-not-exist-agent-tui-999999");
        let scanned = crate::pi::sessions::scan_workspace_groups(
            &[bogus, proj_a.clone()],
            &[],
            &std::collections::BTreeMap::new(),
        );
        assert_eq!(scanned.len(), 1);
        assert_eq!(
            scanned[0].label,
            proj_a.file_name().unwrap().to_string_lossy()
        );

        let _ = std::fs::remove_dir_all(&proj_a);
        let _ = std::fs::remove_dir_all(&proj_b);
    }

    #[test]
    fn new_agent_modal_and_live_ui_sync_across_all_six_backends() {
        use crate::backend::BackendKind;

        let mut app = make_app();
        app.available_backends = BackendKind::ALL.to_vec();
        app.set_backend_models(
            BackendKind::Agy,
            vec![ModelInfo {
                id: "gemini-4-neon-high".into(),
                name: "Gemini 4 Neon (High)".into(),
                provider: "agy".into(),
                reasoning: true,
                context_window: 0,
                max_tokens: 0,
            }],
        );
        app.set_backend_models(
            BackendKind::Cursor,
            vec![ModelInfo {
                id: "composer-2.5".into(),
                name: "Composer 2.5".into(),
                provider: "cursor".into(),
                reasoning: true,
                context_window: 0,
                max_tokens: 0,
            }],
        );

        for kind in BackendKind::ALL {
            app.backend = kind;
            app.sync_active_backend_capabilities();
            app.open_new_agent_modal();
            let list = app.models_for_backend(kind).to_vec();
            if let ActiveModal::NewAgent(ref mut form) = app.modal {
                form.branches = vec!["main".into()];
                form.sync_to_backend(&list);
                assert!(form.use_worktree, "worktree locked ON for {kind:?}");
            }
            let modal_screen = render_to_string(&mut app, 130, 36);
            assert!(modal_screen.contains("Perms"));
            assert!(modal_screen.contains("always active"));
            if kind == BackendKind::Pi {
                assert!(modal_screen.contains("not supported by pi"));
            }
            if kind == BackendKind::Agy {
                assert!(
                    modal_screen.contains("◀ low ▶") || modal_screen.contains("◀ medium ▶"),
                    "agy gemini models expose thought_level"
                );
            }
            if kind == BackendKind::Cursor {
                assert!(modal_screen.contains("set effort= in the model id"));
            }

            // Live UI check
            app.modal = ActiveModal::None;
            let live_screen = render_to_string(&mut app, 130, 36);
            let caps = kind.capabilities();
            if caps.supports_permissions() {
                assert_ne!(app.hits.perm_badge_btn, Rect::default());
            } else {
                assert_eq!(app.hits.perm_badge_btn, Rect::default());
                assert!(!live_screen.contains("Turbo"));
            }
            if !app.active_thinking_levels().is_empty() {
                assert_ne!(app.hits.thinking_pill, Rect::default());
            } else {
                assert_eq!(app.hits.thinking_pill, Rect::default());
            }
        }

        // Narrow terminal widths down to 10x5 must never panic (clamp regression)
        for (w, h) in [(10, 5), (20, 8), (31, 12), (32, 12), (69, 20), (94, 24)] {
            app.show_sidebar = true;
            app.show_inspector = true;
            let _ = render_to_string(&mut app, w, h);
        }
    }
}
