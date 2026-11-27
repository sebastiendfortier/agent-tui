use crate::app::{ActiveModal, App, CustomTab};
use crate::pi::sessions::truncate_chars;
use crate::theme::Theme;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use ratatui::Frame;

fn centered_rect(area: Rect, w: u16, h: u16) -> Rect {
    let cw = w.min(area.width.saturating_sub(4));
    let ch = h.min(area.height.saturating_sub(4));
    Rect::new(
        area.x + (area.width.saturating_sub(cw)) / 2,
        area.y + (area.height.saturating_sub(ch)) / 2,
        cw,
        ch,
    )
}

pub fn render_modal(frame: &mut Frame, app: &mut App, area: Rect) {
    match &app.modal {
        ActiveModal::None => {}
        ActiveModal::NewAgent(form) => {
            let popup = centered_rect(area, 78, 21);
            app.hits.modal_rect = popup;
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    " + New Agent (Tab: fzf · F2: yazi · ↑/↓ field · ←/→ cycle · ↵ start) ",
                    Style::default()
                        .fg(Theme::accent())
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Theme::border_active()))
                .style(Style::default().bg(Theme::card_bg()));

            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let backend_val = if app.available_backends.len() > 1 {
                format!(
                    "◀ {} ▶ ({} available)",
                    form.backend.label(),
                    app.available_backends.len()
                )
            } else {
                form.backend.label().to_string()
            };
            let branch_val = form
                .branches
                .get(form.branch_idx)
                .cloned()
                .unwrap_or_else(|| "(no git repo)".to_string());
            let wt_val = if form.branches.is_empty() {
                "(requires git repo)".to_string()
            } else if form.use_worktree {
                "◀ ON (isolated git worktree & branch) ▶".to_string()
            } else {
                let target_path = crate::external::expand_tilde(&form.folder);
                if app.has_live_session_in(&target_path) {
                    "◀ OFF (shared dir · parallel session active!) ▶".to_string()
                } else {
                    "◀ OFF (shared dir) ▶".to_string()
                }
            };
            let model_val = app
                .models
                .get(form.model_idx)
                .map(|m| format!("{} ({})", m.display_name(), m.id))
                .unwrap_or_else(|| app.config.default_model.clone());
            let think_val = crate::app::THINKING_LEVELS
                .get(form.thinking_idx)
                .copied()
                .unwrap_or("off")
                .to_string();

            let rows = [
                ("CLI", backend_val),
                ("Folder", form.folder.clone()),
                ("Branch", format!("◀ {} ▶", branch_val)),
                ("Worktree", wt_val),
                ("Model", format!("◀ {} ▶", model_val)),
                (
                    "Mode",
                    format!("◀ {} {} ▶", form.mode.icon(), form.mode.label()),
                ),
                ("Thinking", format!("◀ {} ▶", think_val)),
            ];

            let mut lines = vec![Line::from("")];
            for (i, (label, val)) in rows.iter().enumerate() {
                let row_y = inner.y + lines.len() as u16;
                app.hits.new_agent_field_rows.push((row_y, i));
                let is_sel = i == form.field;
                let bg = if is_sel {
                    Theme::selection_bg()
                } else {
                    Theme::card_bg()
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        if is_sel { " ▸ " } else { "   " },
                        Style::default().fg(Theme::accent()).bg(bg),
                    ),
                    Span::styled(
                        format!("{label:<10} "),
                        Style::default()
                            .fg(Theme::muted())
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        truncate_chars(val, inner.width.saturating_sub(16) as usize),
                        Style::default()
                            .fg(if is_sel {
                                Theme::text()
                            } else {
                                Theme::text_soft()
                            })
                            .bg(bg),
                    ),
                ]));
                if i == 1 {
                    // Clickable Browse buttons directly below Folder
                    let btn_y = inner.y + lines.len() as u16;
                    let b1 = " [Tab: Search fzf] ";
                    let b2 = " [F2: Browse yazi] ";
                    let x1 = inner.x + 14;
                    app.hits.new_agent_browse_fzf = Rect::new(x1, btn_y, b1.len() as u16, 1);
                    let x2 = x1 + b1.len() as u16 + 1;
                    app.hits.new_agent_browse_yazi = Rect::new(x2, btn_y, b2.len() as u16, 1);
                    lines.push(Line::from(vec![
                        Span::raw("              "),
                        Span::styled(
                            b1,
                            Style::default()
                                .fg(Theme::accent_cyan())
                                .bg(Theme::pill_bg()),
                        ),
                        Span::raw(" "),
                        Span::styled(
                            b2,
                            Style::default()
                                .fg(Theme::accent_cyan())
                                .bg(Theme::pill_bg()),
                        ),
                    ]));
                } else {
                    lines.push(Line::from(""));
                }
            }
            let start_y = inner.y + lines.len() as u16;
            let start_txt = " ↵ Start Agent in Folder ";
            app.hits.new_agent_start_btn =
                Rect::new(inner.x + 3, start_y, start_txt.chars().count() as u16, 1);
            lines.push(Line::from(vec![
                Span::raw("   "),
                Span::styled(
                    start_txt,
                    Style::default()
                        .fg(Theme::bg())
                        .bg(Theme::accent())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("   Esc Cancel", Style::default().fg(Theme::muted())),
            ]));

            frame.render_widget(Paragraph::new(lines), inner);
        }
        ActiveModal::ModelPicker { selected } => {
            let popup = centered_rect(area, 64, (app.models.len() as u16 + 5).clamp(8, 20));
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    " Select Model (Enter to apply, Esc to close) ",
                    Style::default()
                        .fg(Theme::accent())
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Theme::border_active()))
                .style(Style::default().bg(Theme::card_bg()));

            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let cur_id = app
                .pi_state
                .model
                .as_ref()
                .map(|m| m.id.as_str())
                .unwrap_or("");

            let lines: Vec<Line<'static>> = if app.models.is_empty() {
                vec![Line::from(Span::styled(
                    format!("  Loading models from {}…", app.backend.label()),
                    Style::default().fg(Theme::muted()),
                ))]
            } else {
                app.models
                    .iter()
                    .enumerate()
                    .map(|(i, m)| {
                        let is_sel = i == *selected;
                        let is_cur = m.id == cur_id;
                        let bg = if is_sel {
                            Theme::selection_bg()
                        } else {
                            Theme::card_bg()
                        };
                        let badge = if m.reasoning { " ⚡reasoning" } else { "" };
                        let ctx = if m.context_window > 0 {
                            format!(" {}k", m.context_window / 1000)
                        } else {
                            String::new()
                        };
                        Line::from(vec![
                            Span::styled(
                                if is_cur { " ● " } else { "   " },
                                Style::default().fg(Theme::green()).bg(bg),
                            ),
                            Span::styled(
                                format!("{:<22}", m.display_name()),
                                Style::default()
                                    .fg(Theme::text())
                                    .bg(bg)
                                    .add_modifier(if is_sel {
                                        Modifier::BOLD
                                    } else {
                                        Modifier::empty()
                                    }),
                            ),
                            Span::styled(
                                format!(" {} ", m.id),
                                Style::default().fg(Theme::muted()).bg(bg),
                            ),
                            Span::styled(ctx, Style::default().fg(Theme::accent_cyan()).bg(bg)),
                            Span::styled(badge, Style::default().fg(Theme::amber()).bg(bg)),
                        ])
                    })
                    .collect()
            };

            frame.render_widget(Paragraph::new(lines), inner);
        }

        ActiveModal::CommandPalette { query, selected } => {
            let popup = centered_rect(area, 68, 20);
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    " Command Palette ",
                    Style::default()
                        .fg(Theme::accent())
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Theme::border_active()))
                .style(Style::default().bg(Theme::card_bg()));

            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let q = query.to_lowercase();
            let filtered: Vec<_> = App::palette_entries()
                .into_iter()
                .filter(|(_, label, _)| q.is_empty() || label.to_lowercase().contains(&q))
                .collect();

            let mut lines = vec![
                Line::from(vec![
                    Span::styled(" > ", Style::default().fg(Theme::accent())),
                    Span::styled(
                        if query.is_empty() {
                            "Type to filter commands…".to_string()
                        } else {
                            query.clone()
                        },
                        Style::default().fg(if query.is_empty() {
                            Theme::dim()
                        } else {
                            Theme::text()
                        }),
                    ),
                ]),
                Line::from(Span::styled(
                    "─".repeat(inner.width as usize),
                    Style::default().fg(Theme::border()),
                )),
            ];

            for (i, (_, label, key)) in filtered.iter().enumerate() {
                let is_sel = i == *selected;
                let bg = if is_sel {
                    Theme::selection_bg()
                } else {
                    Theme::card_bg()
                };
                let pad = (inner.width as usize).saturating_sub(label.len() + key.len() + 4);
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  {label}"),
                        Style::default()
                            .fg(if is_sel {
                                Theme::text()
                            } else {
                                Theme::text_soft()
                            })
                            .bg(bg)
                            .add_modifier(if is_sel {
                                Modifier::BOLD
                            } else {
                                Modifier::empty()
                            }),
                    ),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                    Span::styled(
                        format!("{key}  "),
                        Style::default().fg(Theme::accent_cyan()).bg(bg),
                    ),
                ]));
            }

            frame.render_widget(Paragraph::new(lines), inner);
        }

        ActiveModal::Customizations { tab, selected } => {
            let popup = centered_rect(area, 74, 20);
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    " Customizations (Tab: switch · Enter/e: edit/toggle · Esc: close) ",
                    Style::default()
                        .fg(Theme::accent())
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Theme::border_active()))
                .style(Style::default().bg(Theme::card_bg()));

            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(1),
                    Constraint::Length(1),
                    Constraint::Min(3),
                    Constraint::Length(1),
                ])
                .split(inner);

            let tab_style = |t: CustomTab| {
                if *tab == t {
                    Style::default()
                        .fg(Theme::bg())
                        .bg(Theme::accent())
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Theme::muted()).bg(Theme::pill_bg())
                }
            };

            let tabs_line = Line::from(vec![
                Span::raw(" "),
                Span::styled(" Rules ", tab_style(CustomTab::Rules)),
                Span::raw(" "),
                Span::styled(" MCP Servers ", tab_style(CustomTab::Mcp)),
                Span::raw(" "),
                Span::styled(" Extensions ", tab_style(CustomTab::Extensions)),
                Span::raw(" "),
                Span::styled(" Settings ", tab_style(CustomTab::Settings)),
            ]);
            frame.render_widget(Paragraph::new(tabs_line), chunks[0]);
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    "─".repeat(chunks[1].width as usize),
                    Style::default().fg(Theme::border()),
                ))),
                chunks[1],
            );

            let w = chunks[2].width as usize;
            let lines: Vec<Line<'static>> = match tab {
                CustomTab::Settings => {
                    let on_off = |b: bool| if b { "ON" } else { "OFF" };
                    let rows = [
                        ("Color Theme", app.config.theme.label().to_string()),
                        (
                            "Show Sessions Sidebar by default",
                            on_off(app.config.show_sidebar).to_string(),
                        ),
                        (
                            "Show Review Inspector by default",
                            on_off(app.config.show_inspector).to_string(),
                        ),
                        (
                            "Auto-expand Thinking blocks",
                            on_off(app.config.auto_expand_thinking).to_string(),
                        ),
                        (
                            "Auto-expand Tool outputs",
                            on_off(app.config.auto_expand_tools).to_string(),
                        ),
                        (
                            "Auto-isolate new agents in Git worktree",
                            on_off(app.config.auto_worktree).to_string(),
                        ),
                        (
                            "Default Permission Policy",
                            app.config.permission_policy.label().to_string(),
                        ),
                        (
                            "Desktop Notify on Finish (OSC 9)",
                            on_off(app.config.notify_on_complete).to_string(),
                        ),
                    ];
                    rows.iter()
                        .enumerate()
                        .map(|(i, (label, val))| {
                            let is_sel = i == *selected;
                            let bg = if is_sel {
                                Theme::selection_bg()
                            } else {
                                Theme::card_bg()
                            };
                            let pad = w.saturating_sub(label.len() + val.len() + 6);
                            Line::from(vec![
                                Span::styled(
                                    if is_sel { " ▸ " } else { "   " },
                                    Style::default().fg(Theme::accent()).bg(bg),
                                ),
                                Span::styled(
                                    (*label).to_string(),
                                    Style::default().fg(Theme::text()).bg(bg),
                                ),
                                Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                                Span::styled(
                                    format!(" {val} "),
                                    Style::default()
                                        .fg(Theme::accent_cyan())
                                        .bg(Theme::pill_bg())
                                        .add_modifier(Modifier::BOLD),
                                ),
                            ])
                        })
                        .collect()
                }
                _ => {
                    let list = match tab {
                        CustomTab::Rules => &app.customizations.rules,
                        CustomTab::Mcp => &app.customizations.mcp_servers,
                        CustomTab::Extensions => &app.customizations.extensions,
                        CustomTab::Settings => unreachable!(),
                    };
                    if list.is_empty() {
                        vec![Line::from(Span::styled(
                            "  (none found)",
                            Style::default().fg(Theme::muted()),
                        ))]
                    } else {
                        list.iter()
                            .enumerate()
                            .map(|(i, item)| {
                                let is_sel = i == *selected;
                                let bg = if is_sel {
                                    Theme::selection_bg()
                                } else {
                                    Theme::card_bg()
                                };
                                let badge_col = match item.badge.as_str() {
                                    "active" | "enabled" => Theme::green(),
                                    "disabled" | "missing" => Theme::amber(),
                                    _ => Theme::accent_cyan(),
                                };
                                let sub_max =
                                    w.saturating_sub(item.title.len() + item.badge.len() + 10);
                                Line::from(vec![
                                    Span::styled(
                                        if is_sel { " ▸ " } else { "   " },
                                        Style::default().fg(Theme::accent()).bg(bg),
                                    ),
                                    Span::styled(
                                        format!("{} ", item.title),
                                        Style::default()
                                            .fg(Theme::text())
                                            .bg(bg)
                                            .add_modifier(Modifier::BOLD),
                                    ),
                                    Span::styled(
                                        format!("[{}] ", item.badge),
                                        Style::default().fg(badge_col).bg(bg),
                                    ),
                                    Span::styled(
                                        truncate_chars(&item.subtitle, sub_max),
                                        Style::default().fg(Theme::muted()).bg(bg),
                                    ),
                                ])
                            })
                            .collect()
                    }
                }
            };
            frame.render_widget(Paragraph::new(lines), chunks[2]);

            let footer = format!(
                " Config: {}",
                crate::config::AppConfig::config_path().display()
            );
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    truncate_chars(&footer, chunks[3].width as usize),
                    Style::default().fg(Theme::dim()),
                ))),
                chunks[3],
            );
        }

        ActiveModal::DiffComment {
            file,
            diff_line,
            input,
        } => {
            let popup = centered_rect(area, 76, 11);
            app.hits.modal_rect = popup;
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    format!(" Inline Diff Comment: {file} (Enter: add to prompt · Esc: cancel) "),
                    Style::default()
                        .fg(Theme::accent())
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Theme::border_active()))
                .style(Style::default().bg(Theme::card_bg()));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let snippet = diff_line
                .as_deref()
                .unwrap_or("(file-level comment)")
                .trim();
            let lines = vec![
                Line::from(""),
                Line::from(vec![
                    Span::styled("  Line: ", Style::default().fg(Theme::muted())),
                    Span::styled(
                        truncate_chars(snippet, inner.width.saturating_sub(10) as usize),
                        Style::default().fg(Theme::accent_cyan()),
                    ),
                ]),
                Line::from(""),
                Line::from(vec![
                    Span::styled("  ▸ ", Style::default().fg(Theme::accent())),
                    Span::styled(
                        if input.is_empty() {
                            "Type review feedback for the agent…".to_string()
                        } else {
                            input.clone()
                        },
                        Style::default().fg(if input.is_empty() {
                            Theme::dim()
                        } else {
                            Theme::text()
                        }),
                    ),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "  Press Enter to insert into Composer (you can add multiple comments before sending).",
                    Style::default().fg(Theme::dim()),
                )),
            ];
            frame.render_widget(Paragraph::new(lines), inner);
        }

        ActiveModal::GitCommit {
            message,
            staged_count,
        } => {
            let popup = centered_rect(area, 72, 10);
            app.hits.modal_rect = popup;
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    " Git Commit (Enter: commit · Esc: cancel) ",
                    Style::default()
                        .fg(Theme::accent())
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Theme::border_active()))
                .style(Style::default().bg(Theme::card_bg()));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let status_line = if *staged_count == 0 {
                Line::from(Span::styled(
                    "  ⚠ No files staged yet — press Esc and hit `s` or `Shift+S` in Diffs first.",
                    Style::default().fg(Theme::amber()),
                ))
            } else {
                Line::from(Span::styled(
                    format!("  ✓ {staged_count} staged file(s) ready to commit."),
                    Style::default().fg(Theme::green()),
                ))
            };
            let lines = vec![
                Line::from(""),
                status_line,
                Line::from(""),
                Line::from(vec![
                    Span::styled("  Message: ", Style::default().fg(Theme::muted())),
                    Span::styled(
                        if message.is_empty() {
                            "feat: describe your change…".to_string()
                        } else {
                            message.clone()
                        },
                        Style::default().fg(if message.is_empty() {
                            Theme::dim()
                        } else {
                            Theme::text()
                        }),
                    ),
                ]),
            ];
            frame.render_widget(Paragraph::new(lines), inner);
        }

        ActiveModal::ConfirmDiscard { file, is_untracked } => {
            let popup = centered_rect(area, 68, 8);
            app.hits.modal_rect = popup;
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    " Discard Changes? (y/Enter: confirm · n/Esc: cancel) ",
                    Style::default()
                        .fg(Theme::red())
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Theme::red()))
                .style(Style::default().bg(Theme::card_bg()));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let action = if *is_untracked {
                "Delete untracked file"
            } else {
                "Revert unstaged changes in"
            };
            let lines = vec![
                Line::from(""),
                Line::from(vec![
                    Span::styled(
                        format!("  {action} "),
                        Style::default().fg(Theme::text_soft()),
                    ),
                    Span::styled(
                        file.clone(),
                        Style::default()
                            .fg(Theme::amber())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("?", Style::default().fg(Theme::text_soft())),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "  [y / Enter] Confirm    [n / Esc] Cancel",
                    Style::default().fg(Theme::muted()),
                )),
            ];
            frame.render_widget(Paragraph::new(lines), inner);
        }

        ActiveModal::PermissionPrompt {
            tool_name, detail, ..
        } => {
            let popup = centered_rect(area, 74, 11);
            app.hits.modal_rect = popup;
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    " 🛡 Tool Permission Request (a/Enter: Allow · A: Turbo · d/Esc: Deny) ",
                    Style::default()
                        .fg(Theme::amber())
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Theme::amber()))
                .style(Style::default().bg(Theme::card_bg()));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let lines = vec![
                Line::from(""),
                Line::from(vec![
                    Span::styled("  Tool:   ", Style::default().fg(Theme::muted())),
                    Span::styled(
                        tool_name.clone(),
                        Style::default()
                            .fg(Theme::accent_cyan())
                            .add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(vec![
                    Span::styled("  Detail: ", Style::default().fg(Theme::muted())),
                    Span::styled(
                        truncate_chars(detail, inner.width.saturating_sub(12) as usize),
                        Style::default().fg(Theme::text()),
                    ),
                ]),
                Line::from(""),
                Line::from(vec![
                    Span::styled(
                        "  [a / ↵] ",
                        Style::default()
                            .fg(Theme::green())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("Allow once   ", Style::default().fg(Theme::text_soft())),
                    Span::styled(
                        "[A] ",
                        Style::default()
                            .fg(Theme::amber())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "Switch to ⚡Turbo   ",
                        Style::default().fg(Theme::text_soft()),
                    ),
                    Span::styled(
                        "[d / Esc] ",
                        Style::default()
                            .fg(Theme::red())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("Deny", Style::default().fg(Theme::text_soft())),
                ]),
            ];
            frame.render_widget(Paragraph::new(lines), inner);
        }

        ActiveModal::Help => {
            let popup = centered_rect(area, 70, 24);
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    " Keyboard & Mouse Shortcuts (Esc to close) ",
                    Style::default()
                        .fg(Theme::accent())
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Theme::border_active()))
                .style(Style::default().bg(Theme::card_bg()));

            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let rows = [
                (
                    "Enter / Ctrl+Enter",
                    "Send prompt / insert newline (also Alt+Enter, Ctrl+J)",
                ),
                ("Up / Down (Composer)", "Navigate prompt history"),
                ("Ctrl+W / Ctrl+U", "Delete word / clear composer"),
                (
                    "Tab / Shift+Tab",
                    "Accept @file or /cmd · Cycle Agent/Plan/Ask",
                ),
                (
                    "Alt+1 / Alt+2 / Alt+3",
                    "Jump focus: Sidebar / Chat / Inspector",
                ),
                ("Ctrl+K / Ctrl+P", "Command Palette"),
                (
                    "Alt+, / F6 (/customize)",
                    "Customizations (Rules, MCP, Extensions, Theme)",
                ),
                ("Alt+M / F4 · Ctrl+T", "Model Picker / Cycle Thinking Level"),
                (
                    "Alt+B / Ctrl+B · Ctrl+R",
                    "Toggle Sessions Sidebar / Diff & File Inspector",
                ),
                (
                    "Ctrl+F / Ctrl+E",
                    "Fuzzy @file (fzf+bat) / File Explorer (yazi)",
                ),
                ("Ctrl+N", "New Agent (pick folder, branch, model & mode)"),
                (
                    "F9 / [Mouse:ON]",
                    "Toggle mouse capture (OFF = native drag-copy & right-click paste)",
                ),
                (
                    "Drag borders",
                    "Resize left/right panes, chat/composer, and list/preview",
                ),
                (
                    "d / b / e (Inspector)",
                    "Open delta diff / bat preview / $EDITOR",
                ),
                (
                    "s/S · c · C · r (Diffs)",
                    "Stage/All · Inline Comment · Commit · Discard",
                ),
                (
                    "/perm · /schedule · /wt",
                    "Permissions (Turbo/Ask/RO) · Timers · Worktrees",
                ),
                ("Ctrl+N / Esc", "New Session / Stop running agent"),
                ("F2 / F3 / F5", "Toggle Thinking / Tool outputs / Refresh"),
                ("Mouse", "Click panes, files, pills; scroll; drag borders"),
                ("Ctrl+Q", "Quit agent-tui"),
            ];

            let lines: Vec<Line<'static>> = rows
                .iter()
                .map(|(k, desc)| {
                    Line::from(vec![
                        Span::styled(
                            format!("  {k:<24}"),
                            Style::default()
                                .fg(Theme::accent_cyan())
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled((*desc).to_string(), Style::default().fg(Theme::text_soft())),
                    ])
                })
                .collect();

            frame.render_widget(Paragraph::new(lines), inner);
        }
    }
}
