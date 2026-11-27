use crate::app::{App, FocusPane, SidebarRow};
use crate::pi::sessions::{format_relative_time, truncate_chars};
use crate::theme::Theme;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use ratatui::Frame;

pub fn render(frame: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == FocusPane::Sidebar;
    let border_color = if focused {
        Theme::border_active()
    } else {
        Theme::border()
    };

    let block = Block::default()
        .title(Span::styled(
            " Agents ",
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

    if inner.height < 3 || inner.width < 8 {
        return;
    }

    // Optional filter bar at top of sidebar
    let (filter_rect, list_rect) = if app.sidebar_filtering || !app.sidebar_filter.is_empty() {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(1)])
            .split(inner);
        (Some(chunks[0]), chunks[1])
    } else {
        (None, inner)
    };

    if let Some(fr) = filter_rect {
        let filter_line = Line::from(vec![
            Span::styled(" / ", Style::default().fg(Theme::accent())),
            Span::styled(
                if app.sidebar_filter.is_empty() {
                    "filter sessions…".to_string()
                } else {
                    app.sidebar_filter.clone()
                },
                Style::default().fg(if app.sidebar_filter.is_empty() {
                    Theme::dim()
                } else {
                    Theme::text()
                }),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(filter_line).style(Style::default().bg(Theme::card_bg())),
            fr,
        );
    }

    let rows = app.visible_sidebar_rows();
    if app.sidebar_selected >= rows.len() && !rows.is_empty() {
        app.sidebar_selected = rows.len() - 1;
    }

    let visible_h = list_rect.height as usize;
    let max_scroll = rows.len().saturating_sub(visible_h);
    // Clamp scroll to valid range ONLY (never snap back to sidebar_selected, so mouse wheel works smoothly!)
    if app.sidebar_scroll > max_scroll {
        app.sidebar_scroll = max_scroll;
    }

    let w = list_rect.width as usize;
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(visible_h);

    for (offset, row) in rows
        .iter()
        .skip(app.sidebar_scroll)
        .take(visible_h)
        .enumerate()
    {
        let global_idx = app.sidebar_scroll + offset;
        let is_selected = focused && global_idx == app.sidebar_selected;
        let screen_y = list_rect.y + offset as u16;
        let is_hovered = app
            .hover_pos
            .map(|(hx, hy)| {
                hy == screen_y && hx >= list_rect.x && hx < list_rect.x + list_rect.width
            })
            .unwrap_or(false);
        app.hits.sidebar_rows.push((screen_y, row.clone()));

        let line = match row {
            SidebarRow::NewAgent => {
                let bg = if is_selected || is_hovered {
                    Theme::accent()
                } else {
                    Theme::pill_bg()
                };
                let fg = if is_selected || is_hovered {
                    Theme::bg()
                } else {
                    Theme::accent()
                };
                let label = format!(" + New Agent{}", " ".repeat(w.saturating_sub(12)));
                Line::from(Span::styled(
                    label,
                    Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
                ))
            }
            SidebarRow::Workspace { group_idx } => {
                let g = &app.workspaces[*group_idx];
                let arrow = if g.collapsed { "▸" } else { "▾" };
                let count = format!(" ({})", g.sessions.len());
                let rm_btn = " × ";
                let max_name = w.saturating_sub(count.len() + rm_btn.len() + 5);
                let name = truncate_chars(&g.label, max_name);
                let bg = if is_selected || is_hovered {
                    Theme::selection_bg()
                } else {
                    Theme::sidebar_bg()
                };
                let used = 3 + name.chars().count() + count.len() + rm_btn.chars().count();
                let pad = w.saturating_sub(used);

                let rm_x = list_rect.x + list_rect.width.saturating_sub(3);
                app.hits
                    .sidebar_remove_btns
                    .push((Rect::new(rm_x, screen_y, 3, 1), *group_idx));

                Line::from(vec![
                    Span::styled(
                        format!(" {arrow} "),
                        Style::default().fg(Theme::accent_cyan()).bg(bg),
                    ),
                    Span::styled(
                        name,
                        Style::default()
                            .fg(Theme::text())
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(count, Style::default().fg(Theme::dim()).bg(bg)),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                    Span::styled(rm_btn, Style::default().fg(Theme::muted()).bg(bg)),
                ])
            }
            SidebarRow::LiveSession { live_idx } => {
                let ls = &app.live_sessions[*live_idx];
                let is_active = ls.key == app.active_session_key;
                let wt_tag = if ls.worktree_path.is_some() {
                    "⎇"
                } else {
                    ""
                };
                let badge = format!("{wt_tag}[{}]", ls.backend.badge());
                let max_title = w.saturating_sub(badge.chars().count() + 7);
                let title = truncate_chars(&ls.title, max_title);

                let (dot, dot_color) = if ls.is_streaming || (is_active && app.is_streaming) {
                    ("●", Theme::amber())
                } else if ls.unread_done {
                    ("★", Theme::green())
                } else if is_active {
                    ("●", Theme::green())
                } else {
                    ("○", Theme::accent_cyan())
                };

                let bg = if is_selected || is_hovered {
                    Theme::selection_bg()
                } else if is_active {
                    Theme::card_bg()
                } else {
                    Theme::sidebar_bg()
                };
                let pad = w.saturating_sub(title.chars().count() + badge.chars().count() + 5);
                Line::from(vec![
                    Span::styled(format!("   {dot} "), Style::default().fg(dot_color).bg(bg)),
                    Span::styled(
                        title,
                        Style::default()
                            .fg(if is_active || ls.unread_done {
                                Theme::text()
                            } else {
                                Theme::text_soft()
                            })
                            .bg(bg)
                            .add_modifier(if is_active {
                                Modifier::BOLD
                            } else {
                                Modifier::empty()
                            }),
                    ),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                    Span::styled(badge, Style::default().fg(Theme::accent()).bg(bg)),
                ])
            }
            SidebarRow::Session {
                group_idx,
                session_idx,
            } => {
                let s = &app.workspaces[*group_idx].sessions[*session_idx];
                let is_active = app
                    .active_session_path
                    .as_ref()
                    .map(|p| p == &s.path)
                    .unwrap_or(false);
                let rel = format_relative_time(s.modified);
                let right_tag = if s.is_unified {
                    let wt = if s.worktree_path.is_some() { "⎇" } else { "" };
                    format!("{wt}[{}] {rel}", s.backend.badge())
                } else {
                    rel
                };
                let max_title = w.saturating_sub(right_tag.chars().count() + 6);
                let title = truncate_chars(&s.title, max_title);

                let (dot, dot_color) = if is_active && app.is_streaming {
                    ("●", Theme::amber())
                } else if is_active {
                    ("●", Theme::green())
                } else {
                    ("○", Theme::dim())
                };

                let bg = if is_selected || is_hovered {
                    Theme::selection_bg()
                } else if is_active {
                    Theme::card_bg()
                } else {
                    Theme::sidebar_bg()
                };

                let pad = w.saturating_sub(title.chars().count() + right_tag.chars().count() + 5);
                Line::from(vec![
                    Span::styled(format!("   {dot} "), Style::default().fg(dot_color).bg(bg)),
                    Span::styled(
                        title,
                        Style::default()
                            .fg(if is_active {
                                Theme::text()
                            } else {
                                Theme::text_soft()
                            })
                            .bg(bg)
                            .add_modifier(if is_active {
                                Modifier::BOLD
                            } else {
                                Modifier::empty()
                            }),
                    ),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                    Span::styled(
                        right_tag,
                        Style::default()
                            .fg(if s.is_unified {
                                Theme::accent_cyan()
                            } else {
                                Theme::dim()
                            })
                            .bg(bg),
                    ),
                ])
            }
        };
        lines.push(line);
    }

    // Helpful Antigravity empty-state hint when no workspaces are pinned yet
    if app.workspaces.is_empty() && lines.len() + 3 <= visible_h {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "  No workspaces open.",
            Style::default().fg(Theme::muted()),
        )));
        lines.push(Line::from(Span::styled(
            "  Click + New Agent to",
            Style::default().fg(Theme::dim()),
        )));
        lines.push(Line::from(Span::styled(
            "  pick a folder & model.",
            Style::default().fg(Theme::dim()),
        )));
    }

    frame.render_widget(Paragraph::new(lines), list_rect);
}
