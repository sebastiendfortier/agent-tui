use crate::app::{App, ChatItem, FocusPane, InspectorTab};
use crate::pi::sessions::truncate_chars;
use crate::theme::Theme;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use ratatui::Frame;

pub fn render(frame: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == FocusPane::Inspector;
    let border_color = if focused {
        Theme::border_active()
    } else {
        Theme::border()
    };

    let block = Block::default()
        .title(Span::styled(
            " Workspace & Terminal ",
            Style::default()
                .fg(if focused {
                    Theme::accent()
                } else {
                    Theme::text_soft()
                })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(Theme::sidebar_bg()));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 5 || inner.width < 12 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(2),
            Constraint::Length(1),
        ])
        .split(inner);

    render_tabs(frame, app, chunks[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "─".repeat(chunks[1].width as usize),
            Style::default().fg(Theme::border()),
        ))),
        chunks[1],
    );

    match app.inspector_tab {
        InspectorTab::Diffs => render_diffs(frame, app, chunks[2]),
        InspectorTab::Files => render_files(frame, app, chunks[2]),
        InspectorTab::Tools => render_tools(frame, app, chunks[2]),
        InspectorTab::Terminal => render_terminal(frame, app, chunks[2]),
    }

    let hint = match app.inspector_tab {
        InspectorTab::Diffs => {
            " s/S stage · a/x hunk +/- · [/] hunk · c comment · C commit · r discard · d delta "
        }
        InspectorTab::Files => " ↵ @mention · l lume · b bat · e edit · [yazi] · drag ─ ",
        InspectorTab::Tools => " j/k select · scroll output · drag ─ to resize ",
        InspectorTab::Terminal => " Interactive login bash · Esc to leave focus · Ctrl+Q quit ",
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            truncate_chars(hint, chunks[3].width as usize),
            Style::default().fg(Theme::dim()),
        )))
        .style(Style::default().bg(Theme::card_bg())),
        chunks[3],
    );
}

fn render_tabs(frame: &mut Frame, app: &mut App, area: Rect) {
    let tool_count = app
        .items
        .iter()
        .filter(|it| matches!(it, ChatItem::ToolCall { .. }))
        .count();

    let t1 = format!(" Diffs({}) ", app.git.files.len());
    let t2 = format!(" Files({}) ", app.workspace_files.len());
    let t3 = format!(" Tools({}) ", tool_count);
    let t4 = " Term ".to_string();
    let ty = " yazi ";

    let mut x = area.x;
    let w1 = t1.chars().count() as u16;
    app.hits.tab_diffs = Rect::new(x, area.y, w1, 1);
    x += w1 + 1;

    let w2 = t2.chars().count() as u16;
    app.hits.tab_files = Rect::new(x, area.y, w2, 1);
    x += w2 + 1;

    let w3 = t3.chars().count() as u16;
    app.hits.tab_tools = Rect::new(x, area.y, w3, 1);
    x += w3 + 1;

    let w4 = t4.chars().count() as u16;
    app.hits.tab_terminal = Rect::new(x, area.y, w4, 1);
    x += w4 + 1;

    let wy = ty.chars().count() as u16;
    if x + wy <= area.x + area.width {
        app.hits.yazi_btn = Rect::new(x, area.y, wy, 1);
    }

    let style_for = |tab: InspectorTab| {
        if app.inspector_tab == tab {
            Style::default()
                .fg(Theme::bg())
                .bg(Theme::accent())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Theme::muted()).bg(Theme::pill_bg())
        }
    };

    let mut spans = vec![
        Span::styled(t1, style_for(InspectorTab::Diffs)),
        Span::raw(" "),
        Span::styled(t2, style_for(InspectorTab::Files)),
        Span::raw(" "),
        Span::styled(t3, style_for(InspectorTab::Tools)),
        Span::raw(" "),
        Span::styled(t4, style_for(InspectorTab::Terminal)),
    ];
    if x + wy <= area.x + area.width {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            ty,
            Style::default()
                .fg(Theme::accent_cyan())
                .bg(Theme::pill_bg()),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_diffs(frame: &mut Frame, app: &mut App, area: Rect) {
    if app.git.files.is_empty() {
        let msg = if app.git.branch.is_some() {
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    "  ✓ Working tree clean",
                    Style::default().fg(Theme::green()),
                )),
                Line::from(Span::styled(
                    "  Modified files appear here automatically.",
                    Style::default().fg(Theme::muted()),
                )),
            ]
        } else {
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    "  Not a git repository",
                    Style::default().fg(Theme::muted()),
                )),
                Line::from(Span::styled(
                    "  Click Files, Tools, or Term tab above.",
                    Style::default().fg(Theme::dim()),
                )),
            ]
        };
        frame.render_widget(Paragraph::new(msg), area);
        return;
    }

    let max_list = area.height.saturating_sub(4).max(3);
    let list_h = app.inspector_list_height.clamp(3, max_list);
    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(list_h),
            Constraint::Length(1),
            Constraint::Min(3),
        ])
        .split(area);
    app.hits.inspector_divider_y = Some(split[1].y);

    let w = split[0].width as usize;
    let mut file_lines = Vec::new();
    for (idx, f) in app
        .git
        .files
        .iter()
        .take(split[0].height as usize)
        .enumerate()
    {
        let selected = idx == app.selected_diff_file;
        let bg = if selected {
            Theme::selection_bg()
        } else {
            Theme::sidebar_bg()
        };
        app.hits.diff_file_rows.push((split[0].y + idx as u16, idx));

        let stats = format!("+{} -{}", f.added, f.removed);
        let max_p = w.saturating_sub(stats.len() + 6);
        let path = truncate_chars(&f.path, max_p);
        let badge = f.state_badge();
        let badge_col = if f.staged && f.unstaged {
            Theme::accent_cyan()
        } else if f.staged {
            Theme::green()
        } else {
            Theme::amber()
        };
        file_lines.push(Line::from(vec![
            Span::styled(
                format!(" {:>2} ", badge),
                Style::default()
                    .fg(badge_col)
                    .bg(bg)
                    .add_modifier(if f.staged {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    }),
            ),
            Span::styled(
                path,
                Style::default()
                    .fg(if selected {
                        Theme::text()
                    } else {
                        Theme::text_soft()
                    })
                    .bg(bg),
            ),
            Span::styled(" ", Style::default().bg(bg)),
            Span::styled(
                format!("+{}", f.added),
                Style::default().fg(Theme::green()).bg(bg),
            ),
            Span::styled(" ", Style::default().bg(bg)),
            Span::styled(
                format!("-{}", f.removed),
                Style::default().fg(Theme::red()).bg(bg),
            ),
        ]));
    }
    frame.render_widget(Paragraph::new(file_lines), split[0]);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "═".repeat(split[1].width as usize),
            Style::default().fg(Theme::border()),
        ))),
        split[1],
    );

    // Unified diff preview for selected file
    if let Some(file) = app.git.files.get(app.selected_diff_file) {
        let diff_w = split[2].width.saturating_sub(1) as usize;
        let view_h = split[2].height as usize;
        let max_scroll = file.diff_lines.len().saturating_sub(view_h);
        if app.inspector_scroll > max_scroll {
            app.inspector_scroll = max_scroll;
        }
        let total_hunks = file
            .diff_lines
            .iter()
            .filter(|l| l.starts_with("@@"))
            .count();
        let active_hunk = if total_hunks > 0 {
            app.selected_diff_hunk.min(total_hunks - 1)
        } else {
            0
        };
        let mut cur_hunk: isize = -1;
        let mut rendered: Vec<Line<'static>> = Vec::with_capacity(file.diff_lines.len());
        for dl in &file.diff_lines {
            if dl.starts_with("@@") {
                cur_hunk += 1;
                let is_sel = cur_hunk as usize == active_hunk;
                let label = if total_hunks > 0 && is_sel {
                    format!("{dl} [hunk {}/{total_hunks}]", active_hunk + 1)
                } else {
                    dl.clone()
                };
                let text = truncate_chars(&label, diff_w);
                let style = if is_sel {
                    Style::default()
                        .fg(Theme::accent_cyan())
                        .bg(Theme::selection_bg())
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Theme::accent_cyan())
                };
                rendered.push(Line::from(Span::styled(text, style)));
            } else {
                let text = truncate_chars(dl, diff_w);
                if dl.starts_with('+') && !dl.starts_with("+++") {
                    rendered.push(Line::from(Span::styled(
                        text,
                        Style::default().fg(Theme::green()).bg(Theme::diff_add_bg()),
                    )));
                } else if dl.starts_with('-') && !dl.starts_with("---") {
                    rendered.push(Line::from(Span::styled(
                        text,
                        Style::default().fg(Theme::red()).bg(Theme::diff_del_bg()),
                    )));
                } else {
                    rendered.push(Line::from(Span::styled(
                        text,
                        Style::default().fg(Theme::muted()),
                    )));
                }
            }
        }
        let diff_lines: Vec<Line<'static>> = rendered
            .into_iter()
            .skip(app.inspector_scroll)
            .take(view_h)
            .collect();
        frame.render_widget(Paragraph::new(diff_lines), split[2]);
    }
}

fn render_files(frame: &mut Frame, app: &mut App, area: Rect) {
    if app.workspace_files.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "  (empty workspace)",
                Style::default().fg(Theme::muted()),
            ))),
            area,
        );
        return;
    }

    let max_list = area.height.saturating_sub(4).max(3);
    let list_h = app.inspector_list_height.clamp(3, max_list);
    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(list_h),
            Constraint::Length(1),
            Constraint::Min(3),
        ])
        .split(area);
    app.hits.inspector_divider_y = Some(split[1].y);

    // Top: selectable file list
    let list_view = split[0].height as usize;
    let start = app
        .selected_file
        .saturating_sub(list_view.saturating_sub(1));
    let w = split[0].width.saturating_sub(4) as usize;

    let mut list_lines = Vec::new();
    for (offset, f) in app
        .workspace_files
        .iter()
        .enumerate()
        .skip(start)
        .take(list_view)
    {
        let selected = offset == app.selected_file;
        let bg = if selected {
            Theme::selection_bg()
        } else {
            Theme::sidebar_bg()
        };
        app.hits
            .file_rows
            .push((split[0].y + list_lines.len() as u16, offset));
        list_lines.push(Line::from(vec![
            Span::styled(
                if selected { " ▸ " } else { "   " },
                Style::default().fg(Theme::accent()).bg(bg),
            ),
            Span::styled(
                truncate_chars(f, w),
                Style::default()
                    .fg(if selected {
                        Theme::text()
                    } else {
                        Theme::text_soft()
                    })
                    .bg(bg)
                    .add_modifier(if selected {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    }),
            ),
        ]));
    }
    frame.render_widget(Paragraph::new(list_lines), split[0]);

    // Draggable divider with preview filename + shell-tools engine badge (bat/glow/duckdb/chafa/ouch)
    let badge = if app.file_preview_engine.is_empty() {
        String::new()
    } else {
        format!(" [{}]", app.file_preview_engine)
    };
    let header_name = truncate_chars(
        &app.file_preview_path,
        split[1].width.saturating_sub(badge.len() as u16 + 5) as usize,
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("═ ", Style::default().fg(Theme::border())),
            Span::styled(header_name, Style::default().fg(Theme::accent_cyan())),
            Span::styled(badge, Style::default().fg(Theme::amber())),
            Span::styled(" ═", Style::default().fg(Theme::border())),
        ])),
        split[1],
    );

    // Bottom: rich ANSI preview (bat / glow / duckdb / chafa / ouch)
    let preview_h = split[2].height as usize;
    let max_scroll = app.file_preview_lines.len().saturating_sub(preview_h);
    if app.inspector_scroll > max_scroll {
        app.inspector_scroll = max_scroll;
    }

    let visible: Vec<Line<'static>> = app
        .file_preview_lines
        .iter()
        .skip(app.inspector_scroll)
        .take(preview_h)
        .cloned()
        .collect();
    frame.render_widget(
        Paragraph::new(visible).style(Style::default().bg(Theme::code_bg())),
        split[2],
    );
}

fn render_tools(frame: &mut Frame, app: &mut App, area: Rect) {
    let tools: Vec<(usize, &ChatItem)> = app
        .items
        .iter()
        .enumerate()
        .filter(|(_, it)| matches!(it, ChatItem::ToolCall { .. }))
        .collect();

    if tools.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "  No tool calls in this session yet.",
                Style::default().fg(Theme::muted()),
            ))),
            area,
        );
        return;
    }

    if app.selected_tool >= tools.len() {
        app.selected_tool = tools.len() - 1;
    }

    let max_list = area.height.saturating_sub(4).max(3);
    let list_h = app.inspector_list_height.clamp(3, max_list);
    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(list_h),
            Constraint::Length(1),
            Constraint::Min(3),
        ])
        .split(area);
    app.hits.inspector_divider_y = Some(split[1].y);

    let list_view = split[0].height as usize;
    let start = app
        .selected_tool
        .saturating_sub(list_view.saturating_sub(1));
    let w = split[0].width.saturating_sub(14) as usize;

    let mut list_lines = Vec::new();
    for (idx, (_, it)) in tools.iter().enumerate().skip(start).take(list_view) {
        if let ChatItem::ToolCall {
            name,
            args,
            is_error,
            running,
            duration_ms,
            ..
        } = it
        {
            let selected = idx == app.selected_tool;
            let bg = if selected {
                Theme::selection_bg()
            } else {
                Theme::sidebar_bg()
            };
            let (sym, col) = if *running {
                ("●", Theme::amber())
            } else if *is_error {
                ("✗", Theme::red())
            } else {
                ("✓", Theme::green())
            };
            let target = args
                .get("path")
                .or_else(|| args.get("command"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let dur = duration_ms.map(|d| format!(" {d}ms")).unwrap_or_default();
            app.hits
                .tool_rows
                .push((split[0].y + list_lines.len() as u16, idx));
            list_lines.push(Line::from(vec![
                Span::styled(format!(" {sym} "), Style::default().fg(col).bg(bg)),
                Span::styled(
                    format!("{name:<6} "),
                    Style::default()
                        .fg(Theme::accent_cyan())
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    truncate_chars(target, w),
                    Style::default()
                        .fg(if selected {
                            Theme::text()
                        } else {
                            Theme::text_soft()
                        })
                        .bg(bg),
                ),
                Span::styled(dur, Style::default().fg(Theme::dim()).bg(bg)),
            ]));
        }
    }
    frame.render_widget(Paragraph::new(list_lines), split[0]);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "═".repeat(split[1].width as usize),
            Style::default().fg(Theme::border()),
        ))),
        split[1],
    );

    if let Some((
        _,
        ChatItem::ToolCall {
            name,
            args,
            output,
            is_error,
            ..
        },
    )) = tools.get(app.selected_tool)
    {
        let safe_name = crate::markdown::sanitize_terminal_text(name);
        let safe_args = crate::markdown::sanitize_terminal_text(&args.to_string());
        let mut detail = vec![
            Line::from(Span::styled(
                format!("Tool: {safe_name}"),
                Style::default()
                    .fg(Theme::accent_cyan())
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                truncate_chars(&safe_args, split[2].width.saturating_sub(1) as usize),
                Style::default().fg(Theme::muted()),
            )),
            Line::from(""),
        ];
        for l in output.lines().take(150) {
            if crate::pi::rpc::is_shell_env_noise(l) {
                continue;
            }
            let clean_l = crate::markdown::sanitize_terminal_text(l);
            detail.push(Line::from(Span::styled(
                truncate_chars(&clean_l, split[2].width.saturating_sub(1) as usize),
                Style::default().fg(if *is_error {
                    Theme::red()
                } else {
                    Theme::text_soft()
                }),
            )));
        }
        let view_h = split[2].height as usize;
        let max_scroll = detail.len().saturating_sub(view_h);
        if app.inspector_scroll > max_scroll {
            app.inspector_scroll = max_scroll;
        }
        let visible: Vec<Line<'static>> = detail
            .into_iter()
            .skip(app.inspector_scroll)
            .take(view_h)
            .collect();
        frame.render_widget(Paragraph::new(visible), split[2]);
    }
}

fn render_terminal(frame: &mut Frame, app: &mut App, area: Rect) {
    app.ensure_terminal();
    if let Some(ref mut term) = app.terminal {
        term.resize(area.height, area.width);
        let (lines, (crow, ccol)) = term.render_lines();
        frame.render_widget(
            Paragraph::new(lines).style(Style::default().bg(Theme::code_bg())),
            area,
        );
        if app.focus == FocusPane::Inspector
            && app.modal == crate::app::ActiveModal::None
            && crow < area.height
            && ccol < area.width
        {
            frame.set_cursor_position((area.x + ccol, area.y + crow));
        }
    } else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "  Starting login bash shell…",
                Style::default().fg(Theme::muted()),
            ))),
            area,
        );
    }
}
