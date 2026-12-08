use crate::app::{ActiveModal, App, CustomTab};
use crate::pi::sessions::truncate_chars;
use crate::theme::Theme;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use ratatui::Frame;

pub const SETTINGS_ROW_COUNT: usize = 8;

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
            let popup = centered_rect(area, 82, 23);
            app.hits.modal_rect = popup;
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    " + New Conversation (F3: Browse · Tab: fzf · F2: yazi · ↑/↓ field · ↵ start) ",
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

            let caps = form.backend.capabilities();
            let backend_models = app.models_for_backend(form.backend);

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
            } else {
                "🔒 ON (isolated git worktree — always active)".to_string()
            };
            let model_val = backend_models
                .get(form.model_idx)
                .map(|m| {
                    if m.display_name() == m.id {
                        format!("◀ {} ▶", m.id)
                    } else {
                        format!("◀ {} ({}) ▶", m.display_name(), m.id)
                    }
                })
                .unwrap_or_else(|| {
                    if form.backend == crate::backend::BackendKind::Pi
                        && !app.config.default_model.is_empty()
                    {
                        format!("◀ {} ▶", app.config.default_model)
                    } else {
                        "(default)".to_string()
                    }
                });
            let perm_val = if !caps.supports_permissions() {
                format!("(not supported by {})", form.backend.badge())
            } else {
                format!(
                    "◀ {} · {} ▶",
                    form.permission_policy.label(),
                    form.backend.permission_translation(form.permission_policy)
                )
            };
            let think_levels = form.thinking_levels(backend_models);
            let think_val = if think_levels.is_empty() {
                format!("({})", form.backend.thinking_unavailable_note())
            } else {
                let lvl = think_levels
                    .get(form.thinking_idx)
                    .copied()
                    .unwrap_or("off");
                format!("◀ {} ▶", lvl)
            };

            let rows = [
                ("CLI", backend_val, true),
                ("Folder", form.folder.clone(), true),
                (
                    "Branch",
                    format!("◀ {} ▶", branch_val),
                    !form.branches.is_empty(),
                ),
                ("Worktree", wt_val, false),
                ("Model", model_val, !backend_models.is_empty()),
                ("Perms", perm_val, caps.supports_permissions()),
                (
                    "Mode",
                    format!("◀ {} {} ▶", form.mode.icon(), form.mode.label()),
                    caps.modes.len() > 1,
                ),
                ("Thinking", think_val, !think_levels.is_empty()),
            ];

            let mut lines = vec![Line::from("")];
            for (i, (label, val, editable)) in rows.iter().enumerate() {
                let row_y = inner.y + lines.len() as u16;
                app.hits.new_agent_field_rows.push((row_y, i));
                let is_sel = i == form.field;
                let bg = if is_sel {
                    Theme::selection_bg()
                } else {
                    Theme::card_bg()
                };
                let val_fg = if !editable {
                    if i == 3 && !form.branches.is_empty() {
                        Theme::green()
                    } else {
                        Theme::dim()
                    }
                } else if is_sel {
                    Theme::text()
                } else {
                    Theme::text_soft()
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
                        Style::default().fg(val_fg).bg(bg),
                    ),
                ]));
                if i == 1 {
                    // Clickable Browse buttons directly below Folder
                    let btn_y = inner.y + lines.len() as u16;
                    let b0 = " [F3: Browse] ";
                    let b1 = " [Tab: fzf] ";
                    let b2 = " [F2: yazi (q=select)] ";
                    let x0 = inner.x + 14;
                    app.hits.new_agent_browse_builtin = Rect::new(x0, btn_y, b0.len() as u16, 1);
                    let x1 = x0 + b0.len() as u16 + 1;
                    app.hits.new_agent_browse_fzf = Rect::new(x1, btn_y, b1.len() as u16, 1);
                    let x2 = x1 + b1.len() as u16 + 1;
                    app.hits.new_agent_browse_yazi = Rect::new(x2, btn_y, b2.len() as u16, 1);
                    lines.push(Line::from(vec![
                        Span::raw("              "),
                        Span::styled(
                            b0,
                            Style::default()
                                .fg(Theme::bg())
                                .bg(Theme::accent_cyan())
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::raw(" "),
                        Span::styled(
                            b1,
                            Style::default()
                                .fg(Theme::accent_cyan())
                                .bg(Theme::pill_bg()),
                        ),
                        Span::raw(" "),
                        Span::styled(b2, Style::default().fg(Theme::muted()).bg(Theme::pill_bg())),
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
        ActiveModal::FolderBrowser(ref browser) => {
            let popup = centered_rect(area, 86, 26);
            app.hits.modal_rect = popup;
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    " Browse Folder (↑/↓ move · →/↵ open · ←/⌫ up · Space/Ctrl+S select · Esc back) ",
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
                    Constraint::Length(1), // 0: Quick-jump pills + Up + Hidden toggle
                    Constraint::Length(1), // 1: Current path + writable/read-only badge
                    Constraint::Length(1), // 2: Filter bar
                    Constraint::Length(1), // 3: Divider
                    Constraint::Min(4),    // 4: Scrollable directory list
                    Constraint::Length(1), // 5: Divider
                    Constraint::Length(1), // 6: Action buttons (Select / Read-only warning / Cancel)
                ])
                .split(inner);

            // Row 0: Quick-jump pills (~ Home, ~/ss, / Root, pinned) + [↑ Up] + [. Hidden]
            let mut jump_spans: Vec<Span<'static>> = vec![Span::raw(" ")];
            let mut jx = chunks[0].x + 1;
            let jy = chunks[0].y;

            let up_lbl = " ↑ Up ";
            app.hits.folder_browser_up_btn = Rect::new(jx, jy, up_lbl.chars().count() as u16, 1);
            jump_spans.push(Span::styled(
                up_lbl,
                Style::default()
                    .fg(Theme::text())
                    .bg(Theme::pill_bg())
                    .add_modifier(Modifier::BOLD),
            ));
            jx += up_lbl.chars().count() as u16 + 1;
            jump_spans.push(Span::raw(" "));

            let mut jump_targets: Vec<(String, std::path::PathBuf)> = Vec::new();
            if let Some(home) = dirs::home_dir() {
                if crate::external::is_dir_accessible(&home) {
                    jump_targets.push((" ~ Home ".to_string(), home.clone()));
                }
                let ss = home.join("ss");
                if crate::external::is_dir_accessible(&ss) {
                    jump_targets.push((" ~/ss ".to_string(), ss));
                }
            }
            jump_targets.push((" / Root ".to_string(), std::path::PathBuf::from("/")));
            for pw in app.config.pinned_workspaces.iter().take(2) {
                if crate::external::is_dir_accessible(pw)
                    && !jump_targets.iter().any(|(_, p)| p == pw)
                {
                    let label = pw
                        .file_name()
                        .map(|n| format!(" ★ {} ", truncate_chars(&n.to_string_lossy(), 12)))
                        .unwrap_or_else(|| " ★ ".to_string());
                    jump_targets.push((label, pw.clone()));
                }
            }

            let hidden_lbl = if browser.show_hidden {
                " . Hidden:ON "
            } else {
                " . Hidden:OFF "
            };
            let hidden_w = hidden_lbl.chars().count() as u16;

            for (lbl, path) in jump_targets {
                let w = lbl.chars().count() as u16;
                if jx + w + hidden_w + 2 > chunks[0].x + chunks[0].width {
                    break;
                }
                let active = browser.current_dir == path;
                app.hits
                    .folder_browser_jumps
                    .push((Rect::new(jx, jy, w, 1), path));
                jump_spans.push(Span::styled(
                    lbl,
                    if active {
                        Style::default()
                            .fg(Theme::bg())
                            .bg(Theme::accent())
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                            .fg(Theme::accent_cyan())
                            .bg(Theme::pill_bg())
                    },
                ));
                jump_spans.push(Span::raw(" "));
                jx += w + 1;
            }

            let hx = (chunks[0].x + chunks[0].width).saturating_sub(hidden_w + 1);
            if hx > jx {
                jump_spans.push(Span::raw(" ".repeat((hx - jx) as usize)));
                app.hits.folder_browser_hidden_btn = Rect::new(hx, jy, hidden_w, 1);
                jump_spans.push(Span::styled(
                    hidden_lbl,
                    Style::default()
                        .fg(if browser.show_hidden {
                            Theme::amber()
                        } else {
                            Theme::muted()
                        })
                        .bg(Theme::pill_bg()),
                ));
            }
            frame.render_widget(Paragraph::new(Line::from(jump_spans)), chunks[0]);

            // Row 1: Current path + writable / read-only badge
            let status_badge = if browser.current_writable {
                Span::styled(
                    " ✓ writable ",
                    Style::default()
                        .fg(Theme::bg())
                        .bg(Theme::green())
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Span::styled(
                    " ⚠ read-only ",
                    Style::default()
                        .fg(Theme::bg())
                        .bg(Theme::amber())
                        .add_modifier(Modifier::BOLD),
                )
            };
            let path_max = chunks[1].width.saturating_sub(18) as usize;
            let path_str = browser.current_dir.display().to_string();
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(" Path: ", Style::default().fg(Theme::muted())),
                    Span::styled(
                        truncate_chars(&path_str, path_max),
                        Style::default()
                            .fg(Theme::text())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" "),
                    status_badge,
                ])),
                chunks[1],
            );

            // Row 2: Live filter bar
            let filter_line = if browser.filter.is_empty() {
                Line::from(vec![
                    Span::styled(" Filter: ", Style::default().fg(Theme::muted())),
                    Span::styled(
                        "type to filter folders in this directory…",
                        Style::default().fg(Theme::dim()),
                    ),
                ])
            } else {
                Line::from(vec![
                    Span::styled(" Filter: ", Style::default().fg(Theme::accent_cyan())),
                    Span::styled(
                        browser.filter.clone(),
                        Style::default()
                            .fg(Theme::text())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("▏", Style::default().fg(Theme::accent())),
                ])
            };
            frame.render_widget(Paragraph::new(filter_line), chunks[2]);

            // Row 3: Divider
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    "─".repeat(chunks[3].width as usize),
                    Style::default().fg(Theme::border()),
                ))),
                chunks[3],
            );

            // Row 4: Accessible subfolder list
            let filtered = browser.filtered_entries();
            let list_h = chunks[4].height as usize;
            let start = if browser.selected >= browser.scroll + list_h {
                browser.selected + 1 - list_h
            } else if browser.selected < browser.scroll {
                browser.selected
            } else {
                browser.scroll
            };

            let mut list_lines: Vec<Line<'static>> = Vec::new();
            if filtered.is_empty() {
                list_lines.push(Line::from(""));
                list_lines.push(Line::from(Span::styled(
                    if browser.filter.is_empty() {
                        "   (no accessible subfolders here — press Space/Ctrl+S to select this folder or ← to go up)"
                    } else {
                        "   (no folders match filter — press Backspace to clear)"
                    },
                    Style::default().fg(Theme::muted()),
                )));
            } else {
                for (row_offset, (idx, entry)) in filtered
                    .iter()
                    .enumerate()
                    .skip(start)
                    .take(list_h)
                    .enumerate()
                {
                    let is_sel = idx == browser.selected;
                    let bg = if is_sel {
                        Theme::selection_bg()
                    } else {
                        Theme::card_bg()
                    };
                    app.hits
                        .folder_browser_rows
                        .push((chunks[4].y + row_offset as u16, idx));

                    let (icon, icon_color) = if !entry.writable {
                        ("🔒 ", Theme::amber())
                    } else if entry.is_symlink {
                        ("↗ ", Theme::accent_cyan())
                    } else {
                        ("📁 ", Theme::accent())
                    };

                    let mut spans = vec![
                        Span::styled(
                            if is_sel { " ▸ " } else { "   " },
                            Style::default().fg(Theme::accent()).bg(bg),
                        ),
                        Span::styled(icon, Style::default().fg(icon_color).bg(bg)),
                        Span::styled(
                            entry.name.clone(),
                            Style::default()
                                .fg(if !entry.writable {
                                    Theme::muted()
                                } else if is_sel {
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
                    ];

                    if entry.is_git_repo {
                        spans.push(Span::styled(
                            " [git]",
                            Style::default().fg(Theme::green()).bg(bg),
                        ));
                    }
                    if !entry.writable {
                        spans.push(Span::styled(
                            " [read-only]",
                            Style::default().fg(Theme::amber()).bg(bg),
                        ));
                    }
                    if let Some(ref target) = entry.symlink_target {
                        let used = 8
                            + entry.name.chars().count()
                            + if entry.is_git_repo { 6 } else { 0 }
                            + if !entry.writable { 12 } else { 0 };
                        let rem = (chunks[4].width as usize).saturating_sub(used + 5);
                        if rem > 4 {
                            spans.push(Span::styled(
                                format!(" → {}", truncate_chars(target, rem)),
                                Style::default().fg(Theme::dim()).bg(bg),
                            ));
                        }
                    }

                    list_lines.push(Line::from(spans));
                }
            }
            frame.render_widget(Paragraph::new(list_lines), chunks[4]);

            // Row 5: Divider
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    "─".repeat(chunks[5].width as usize),
                    Style::default().fg(Theme::border()),
                ))),
                chunks[5],
            );

            // Row 6: Action bar (Select / Read-only warning + Cancel)
            let act_y = chunks[6].y;
            let mut act_spans: Vec<Span<'static>> = vec![Span::raw(" ")];
            let mut ax = chunks[6].x + 1;

            if browser.current_writable {
                let sel_lbl = " ✓ Select This Folder (Space / Ctrl+S) ";
                let w = sel_lbl.chars().count() as u16;
                app.hits.folder_browser_select_btn = Rect::new(ax, act_y, w, 1);
                act_spans.push(Span::styled(
                    sel_lbl,
                    Style::default()
                        .fg(Theme::bg())
                        .bg(Theme::green())
                        .add_modifier(Modifier::BOLD),
                ));
                ax += w + 2;
                act_spans.push(Span::raw("  "));
            } else {
                let warn_lbl = browser
                    .warning
                    .as_deref()
                    .unwrap_or(" ⚠ Read-only folder — navigate into a writable subfolder ");
                let w = warn_lbl.chars().count() as u16;
                act_spans.push(Span::styled(
                    warn_lbl.to_string(),
                    Style::default()
                        .fg(Theme::amber())
                        .add_modifier(Modifier::BOLD),
                ));
                ax += w + 2;
                act_spans.push(Span::raw("  "));
            }

            let cancel_lbl = " Esc Back ";
            let cw = cancel_lbl.chars().count() as u16;
            app.hits.folder_browser_cancel_btn = Rect::new(ax, act_y, cw, 1);
            act_spans.push(Span::styled(
                cancel_lbl,
                Style::default().fg(Theme::muted()).bg(Theme::pill_bg()),
            ));

            if let Some(ref wmsg) = browser.warning {
                if browser.current_writable {
                    act_spans.push(Span::raw("  "));
                    act_spans.push(Span::styled(
                        wmsg.clone(),
                        Style::default().fg(Theme::amber()),
                    ));
                }
            }

            frame.render_widget(Paragraph::new(Line::from(act_spans)), chunks[6]);
        }
        ActiveModal::ModelPicker { selected } => {
            let models = app.models_for_backend(app.backend).to_vec();
            let popup = centered_rect(area, 68, (models.len() as u16 + 5).clamp(8, 22));
            app.hits.modal_rect = popup;
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    format!(
                        " Select Model — {} (Enter to apply, Esc to close) ",
                        app.backend.badge()
                    ),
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

            let lines: Vec<Line<'static>> = if models.is_empty() {
                vec![Line::from(Span::styled(
                    format!("  Loading models from {}…", app.backend.label()),
                    Style::default().fg(Theme::muted()),
                ))]
            } else {
                let visible_h = inner.height.max(1) as usize;
                let scroll = (*selected).saturating_sub(visible_h.saturating_sub(1));
                let mut lines_acc = Vec::new();
                for (offset, (i, m)) in models
                    .iter()
                    .enumerate()
                    .skip(scroll)
                    .take(visible_h)
                    .enumerate()
                {
                    app.hits.model_rows.push((inner.y + offset as u16, i));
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
                    lines_acc.push(Line::from(vec![
                        Span::styled(
                            if is_cur { " ● " } else { "   " },
                            Style::default().fg(Theme::green()).bg(bg),
                        ),
                        Span::styled(
                            format!("{:<28}", truncate_chars(m.display_name(), 28)),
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
                    ]));
                }
                lines_acc
            };

            frame.render_widget(Paragraph::new(lines), inner);
        }

        ActiveModal::CommandPalette { query, selected } => {
            let popup = centered_rect(area, 72, 22);
            app.hits.modal_rect = popup;
            frame.render_widget(Clear, popup);

            let q = query.to_lowercase();
            let filtered: Vec<_> = app
                .palette_entries()
                .into_iter()
                .filter(|(_, label, _)| q.is_empty() || label.to_lowercase().contains(&q))
                .collect();

            let title = format!(" Command Palette ({}) ", filtered.len());
            let block = Block::default()
                .title(Span::styled(
                    title,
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

            let list_h = inner.height.saturating_sub(2) as usize;
            let sel_clamped = (*selected).min(filtered.len().saturating_sub(1));
            let scroll = if filtered.len() > list_h && list_h > 0 {
                sel_clamped
                    .saturating_sub(list_h.saturating_sub(1))
                    .min(filtered.len().saturating_sub(list_h))
            } else {
                0
            };

            for (row_offset, (i, (_, label, key))) in filtered
                .iter()
                .enumerate()
                .skip(scroll)
                .take(list_h)
                .enumerate()
            {
                app.hits
                    .palette_rows
                    .push((inner.y + 2 + row_offset as u16, i));
                let is_sel = i == sel_clamped;
                let bg = if is_sel {
                    Theme::selection_bg()
                } else {
                    Theme::card_bg()
                };
                let label_w = unicode_width::UnicodeWidthStr::width(*label);
                let key_w = unicode_width::UnicodeWidthStr::width(*key);
                let pad = (inner.width as usize).saturating_sub(label_w + key_w + 4);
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
            app.hits.modal_rect = popup;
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

            let mut tab_x = chunks[0].x + 1;
            let tab_y = chunks[0].y;
            let mut tab_spans: Vec<Span<'static>> = vec![Span::raw(" ")];
            for (t, label) in [
                (CustomTab::Rules, " Rules "),
                (CustomTab::Mcp, " MCP Servers "),
                (CustomTab::Extensions, " Extensions "),
                (CustomTab::Settings, " Settings "),
            ] {
                let tw = unicode_width::UnicodeWidthStr::width(label) as u16;
                app.hits
                    .custom_tabs
                    .push((Rect::new(tab_x, tab_y, tw, 1), t));
                tab_spans.push(Span::styled(label, tab_style(t)));
                tab_spans.push(Span::raw(" "));
                tab_x += tw + 1;
            }
            let tabs_line = Line::from(tab_spans);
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
                            "Default Permission Policy",
                            app.config.permission_policy.label().to_string(),
                        ),
                        (
                            "Desktop Notify on Finish (OSC 9)",
                            on_off(app.config.notify_on_complete).to_string(),
                        ),
                        (
                            "Pi extra args (pi backend)",
                            if app.config.pi_extra_args.trim().is_empty() {
                                "(none)".to_string()
                            } else {
                                app.config.pi_extra_args.clone()
                            },
                        ),
                    ];
                    rows.iter()
                        .enumerate()
                        .map(|(i, (label, val))| {
                            app.hits.custom_rows.push((chunks[2].y + i as u16, i));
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
                                app.hits.custom_rows.push((chunks[2].y + i as u16, i));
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

        ActiveModal::Automations {
            selected,
            input,
            adding,
        } => {
            let popup = centered_rect(area, 76, 20);
            app.hits.modal_rect = popup;
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    " ◷ Automations (a: Add · d: Delete · Esc: Close) ",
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
                    Constraint::Min(4),
                    Constraint::Length(2),
                ])
                .split(inner);

            // Header bar with [+ Add Automation] button
            let add_lbl = " + Add Automation ";
            let add_w = add_lbl.chars().count() as u16;
            app.hits.automations_add_btn = Rect::new(chunks[0].x + 1, chunks[0].y, add_w, 1);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::raw(" "),
                    Span::styled(
                        add_lbl,
                        Style::default()
                            .fg(Theme::bg())
                            .bg(Theme::accent())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "   Format: 15m <prompt>  or  every 1h <prompt>",
                        Style::default().fg(Theme::dim()),
                    ),
                ])),
                chunks[0],
            );

            // Divider
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    "─".repeat(chunks[1].width as usize),
                    Style::default().fg(Theme::border()),
                ))),
                chunks[1],
            );

            // Task list
            let tasks = app.scheduler.tasks();
            let now = std::time::Instant::now();
            let mut list_lines: Vec<Line<'static>> = Vec::new();
            if tasks.is_empty() {
                list_lines.push(Line::from(""));
                list_lines.push(Line::from(Span::styled(
                    "  No scheduled automations yet.",
                    Style::default().fg(Theme::muted()),
                )));
                list_lines.push(Line::from(Span::styled(
                    "  Press 'a' or click [+ Add Automation] to schedule a prompt.",
                    Style::default().fg(Theme::dim()),
                )));
            } else {
                let row_w = chunks[2].width as usize;
                for (i, t) in tasks.iter().enumerate() {
                    let y = chunks[2].y + i as u16;
                    if y >= chunks[2].y + chunks[2].height {
                        break;
                    }
                    let is_sel = i == *selected && !*adding;
                    let bg = if is_sel {
                        Theme::selection_bg()
                    } else {
                        Theme::card_bg()
                    };
                    app.hits.automations_rows.push((y, i));
                    let del_lbl = " × ";
                    let del_x = chunks[2].x + chunks[2].width.saturating_sub(3);
                    app.hits
                        .automations_del_btns
                        .push((Rect::new(del_x, y, 3, 1), t.id));

                    let kind = if t.recurring {
                        format!(
                            "every {}",
                            crate::scheduler::format_duration_short(t.interval)
                        )
                    } else {
                        "once".to_string()
                    };
                    let rem = crate::scheduler::format_duration_short(
                        t.next_run.saturating_duration_since(now),
                    );
                    let meta = format!(" #{} [{} · in {}] ", t.id, kind, rem);
                    let max_prompt = row_w.saturating_sub(meta.chars().count() + 6);
                    let prompt = truncate_chars(&t.prompt, max_prompt);
                    let pad =
                        row_w.saturating_sub(meta.chars().count() + prompt.chars().count() + 5);
                    list_lines.push(Line::from(vec![
                        Span::styled(
                            if is_sel { " ▸" } else { "  " },
                            Style::default().fg(Theme::accent()).bg(bg),
                        ),
                        Span::styled(meta, Style::default().fg(Theme::accent_cyan()).bg(bg)),
                        Span::styled(prompt, Style::default().fg(Theme::text()).bg(bg)),
                        Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                        Span::styled(del_lbl, Style::default().fg(Theme::red()).bg(bg)),
                    ]));
                }
            }
            frame.render_widget(Paragraph::new(list_lines), chunks[2]);

            // Bottom input bar when adding
            let bottom_lines = if *adding {
                vec![
                    Line::from(Span::styled(
                        "─".repeat(chunks[3].width as usize),
                        Style::default().fg(Theme::border()),
                    )),
                    Line::from(vec![
                        Span::styled(" Schedule: ", Style::default().fg(Theme::accent_cyan())),
                        Span::styled(
                            input.clone(),
                            Style::default()
                                .fg(Theme::text())
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled("▏", Style::default().fg(Theme::accent())),
                    ]),
                ]
            } else {
                vec![
                    Line::from(Span::styled(
                        "─".repeat(chunks[3].width as usize),
                        Style::default().fg(Theme::border()),
                    )),
                    Line::from(Span::styled(
                        "  [a] New automation   [d / ×] Cancel selected   [Esc] Close",
                        Style::default().fg(Theme::muted()),
                    )),
                ]
            };
            frame.render_widget(Paragraph::new(bottom_lines), chunks[3]);
        }

        ActiveModal::ConversationMenu {
            current_title,
            selected,
            ..
        } => {
            let popup = centered_rect(area, 48, 8);
            app.hits.modal_rect = popup;
            frame.render_widget(Clear, popup);

            let title = format!(" ⋮ {} ", truncate_chars(current_title, 36));
            let block = Block::default()
                .title(Span::styled(
                    title,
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

            let options = [("Rename conversation", "r"), ("Archive conversation", "a")];
            let mut lines = vec![Line::from("")];
            for (i, (lbl, key)) in options.iter().enumerate() {
                let y = inner.y + lines.len() as u16;
                app.hits.conv_menu_rows.push((y, i));
                let is_sel = i == *selected;
                let bg = if is_sel {
                    Theme::selection_bg()
                } else {
                    Theme::card_bg()
                };
                let pad = (inner.width as usize).saturating_sub(lbl.len() + key.len() + 7);
                lines.push(Line::from(vec![
                    Span::styled(
                        if is_sel { " ▸ " } else { "   " },
                        Style::default().fg(Theme::accent()).bg(bg),
                    ),
                    Span::styled(
                        (*lbl).to_string(),
                        Style::default()
                            .fg(if i == 1 { Theme::red() } else { Theme::text() })
                            .bg(bg)
                            .add_modifier(if is_sel {
                                Modifier::BOLD
                            } else {
                                Modifier::empty()
                            }),
                    ),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                    Span::styled(
                        format!("[{key}] "),
                        Style::default().fg(Theme::dim()).bg(bg),
                    ),
                ]));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "  ↵ Select · Esc Cancel",
                Style::default().fg(Theme::muted()),
            )));
            frame.render_widget(Paragraph::new(lines), inner);
        }

        ActiveModal::RenameConversation { input, .. } => {
            let popup = centered_rect(area, 60, 8);
            app.hits.modal_rect = popup;
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    " Rename Conversation (↵ Save · Esc Cancel) ",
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

            let lines = vec![
                Line::from(""),
                Line::from(vec![
                    Span::styled("  Title: ", Style::default().fg(Theme::muted())),
                    Span::styled(
                        truncate_chars(input, inner.width.saturating_sub(12) as usize),
                        Style::default()
                            .fg(Theme::text())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("▏", Style::default().fg(Theme::accent())),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "  [Enter] Save   [Ctrl+U] Clear   [Esc] Cancel",
                    Style::default().fg(Theme::muted()),
                )),
            ];
            frame.render_widget(Paragraph::new(lines), inner);
        }

        ActiveModal::EditConfigText { field, input } => {
            let popup = centered_rect(area, 60, 8);
            app.hits.modal_rect = popup;
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    format!(" Edit: {field} (↵ Save · Esc Cancel) "),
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

            let lines = vec![
                Line::from(""),
                Line::from(vec![
                    Span::styled("  Value: ", Style::default().fg(Theme::muted())),
                    Span::styled(
                        truncate_chars(input, inner.width.saturating_sub(12) as usize),
                        Style::default()
                            .fg(Theme::text())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("▏", Style::default().fg(Theme::accent())),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "  [Enter] Save   [Ctrl+U] Clear   [Esc] Cancel",
                    Style::default().fg(Theme::muted()),
                )),
            ];
            frame.render_widget(Paragraph::new(lines), inner);
        }

        ActiveModal::Checkpoints { selected } => {
            let popup = centered_rect(area, 76, (app.checkpoints.len() as u16 + 5).clamp(8, 22));
            app.hits.modal_rect = popup;
            frame.render_widget(Clear, popup);

            let block = Block::default()
                .title(Span::styled(
                    " Rewind to Turn Checkpoint (Enter: restore · Esc: close) ",
                    Style::default()
                        .fg(Theme::amber())
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Theme::border_active()))
                .style(Style::default().bg(Theme::card_bg()));

            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let lines: Vec<Line<'static>> = if app.checkpoints.is_empty() {
                vec![Line::from(Span::styled(
                    "  No checkpoints recorded yet.",
                    Style::default().fg(Theme::muted()),
                ))]
            } else {
                let visible_h = inner.height.max(1) as usize;
                let sel_clamped = (*selected).min(app.checkpoints.len().saturating_sub(1));
                let scroll = sel_clamped.saturating_sub(visible_h.saturating_sub(1));
                let max_prompt = inner.width.saturating_sub(32) as usize;
                let mut acc = Vec::new();
                for (row_offset, (i, cp)) in app
                    .checkpoints
                    .iter()
                    .enumerate()
                    .skip(scroll)
                    .take(visible_h)
                    .enumerate()
                {
                    app.hits
                        .checkpoint_rows
                        .push((inner.y + row_offset as u16, i));
                    let is_sel = i == sel_clamped;
                    let bg = if is_sel {
                        Theme::selection_bg()
                    } else {
                        Theme::card_bg()
                    };
                    let scope = if cp.tree_oid.is_some() {
                        "[files+chat]"
                    } else {
                        "[chat only]"
                    };
                    acc.push(Line::from(vec![
                        Span::styled(
                            if is_sel { " ▸ " } else { "   " },
                            Style::default().fg(Theme::amber()).bg(bg),
                        ),
                        Span::styled(
                            format!("#{} {} ", cp.id, cp.timestamp),
                            Style::default().fg(Theme::accent_cyan()).bg(bg),
                        ),
                        Span::styled(
                            format!(
                                "{:<width$}",
                                truncate_chars(&cp.prompt_preview, max_prompt),
                                width = max_prompt
                            ),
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
                            format!(" {scope}"),
                            Style::default()
                                .fg(if cp.tree_oid.is_some() {
                                    Theme::green()
                                } else {
                                    Theme::muted()
                                })
                                .bg(bg),
                        ),
                    ]));
                }
                acc
            };
            frame.render_widget(Paragraph::new(lines), inner);
        }

        ActiveModal::Help => {
            let popup = centered_rect(area, 70, 24);
            app.hits.modal_rect = popup;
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
                    "Alt+, / F6",
                    "Customizations (Rules, MCP, Extensions, Settings)",
                ),
                ("Alt+M / F4 · Ctrl+T", "Model Picker / Cycle Thinking Level"),
                (
                    "Click ◈ agent",
                    "Switch the agent CLI without leaving this conversation",
                ),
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
                    "Ctrl+K Palette",
                    "Permissions, Automations, Worktrees & Checkpoints",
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
