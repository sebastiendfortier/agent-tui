use crate::app::{App, ConversationTarget, FocusPane, SidebarRow};
use crate::pi::sessions::truncate_chars;
use crate::theme::Theme;
use crate::ui::spinner_char;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

// Cohesive single-cell (1-column) Unicode icon set so every row aligns cleanly
// across all monospace terminal fonts without wide-emoji drift.
pub const ICON_NEW: &str = "+";
pub const ICON_AUTOMATIONS: &str = "◷";
pub const ICON_CUSTOMIZATIONS: &str = "⚙";
pub const ICON_EXPANDED: &str = "▾";
pub const ICON_COLLAPSED: &str = "▸";
pub const ICON_FOLDER: &str = "◰";
pub const ICON_PROJECT_ADD: &str = "+";
pub const ICON_ACTIVE: &str = "●";
pub const ICON_WAITING_PERM: &str = "!";
pub const ICON_UNREAD: &str = "★";
pub const ICON_IDLE: &str = "·";
pub const ICON_ARCHIVE: &str = "⊟";
pub const ICON_MENU: &str = "⋮";
pub const ICON_REMOVE: &str = "×";

fn hit_rect(hover: Option<(u16, u16)>, r: Rect) -> bool {
    hover
        .map(|(hx, hy)| hx >= r.x && hx < r.x + r.width && hy >= r.y && hy < r.y + r.height)
        .unwrap_or(false)
}

fn pad_to(width: usize, used: usize) -> String {
    " ".repeat(width.saturating_sub(used))
}

pub fn render(frame: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == FocusPane::Sidebar;
    let border_color = if focused {
        Theme::border_active()
    } else {
        Theme::border()
    };

    let block = Block::default()
        .title(Span::styled(
            " Antigravity ",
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

    if inner.height < 4 || inner.width < 12 {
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
                    "filter conversations…".to_string()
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
        let is_selected = focused && global_idx == app.sidebar_selected && row.is_selectable();
        let screen_y = list_rect.y + offset as u16;
        let is_hovered = row.is_selectable()
            && app
                .hover_pos
                .map(|(hx, hy)| {
                    hy == screen_y && hx >= list_rect.x && hx < list_rect.x + list_rect.width
                })
                .unwrap_or(false);
        app.hits.sidebar_rows.push((screen_y, row.clone()));

        let line = match row {
            SidebarRow::NewConversation => {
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
                let text = format!(" {ICON_NEW} New Conversation");
                let text_trunc = truncate_chars(&text, w);
                let pad = pad_to(w, text_trunc.width());
                Line::from(Span::styled(
                    format!("{text_trunc}{pad}"),
                    Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
                ))
            }
            SidebarRow::Automations => {
                let bg = if is_selected || is_hovered {
                    Theme::selection_bg()
                } else {
                    Theme::sidebar_bg()
                };
                let count_str = if app.scheduler.is_empty() {
                    String::new()
                } else {
                    format!(" {} ", app.scheduler.len())
                };
                let left = format!(" {ICON_AUTOMATIONS} Automations");
                let max_left = w.saturating_sub(count_str.width());
                let left_trunc = truncate_chars(&left, max_left);
                let pad = pad_to(w, left_trunc.width() + count_str.width());
                Line::from(vec![
                    Span::styled(
                        format!(" {ICON_AUTOMATIONS} "),
                        Style::default().fg(Theme::accent_cyan()).bg(bg),
                    ),
                    Span::styled(
                        truncate_chars("Automations", max_left.saturating_sub(3)),
                        Style::default()
                            .fg(if is_selected || is_hovered {
                                Theme::text()
                            } else {
                                Theme::text_soft()
                            })
                            .bg(bg),
                    ),
                    Span::styled(pad, Style::default().bg(bg)),
                    Span::styled(count_str, Style::default().fg(Theme::accent_cyan()).bg(bg)),
                ])
            }
            SidebarRow::Customizations => {
                let bg = if is_selected || is_hovered {
                    Theme::selection_bg()
                } else {
                    Theme::sidebar_bg()
                };
                let label = truncate_chars("Customizations", w.saturating_sub(3));
                let pad = pad_to(w, 3 + label.width());
                Line::from(vec![
                    Span::styled(
                        format!(" {ICON_CUSTOMIZATIONS} "),
                        Style::default().fg(Theme::accent_cyan()).bg(bg),
                    ),
                    Span::styled(
                        label,
                        Style::default()
                            .fg(if is_selected || is_hovered {
                                Theme::text()
                            } else {
                                Theme::text_soft()
                            })
                            .bg(bg),
                    ),
                    Span::styled(pad, Style::default().bg(bg)),
                ])
            }
            SidebarRow::ProjectsHeader => {
                let hdr = " PROJECTS";
                let rule_len = w.saturating_sub(hdr.width() + 2);
                Line::from(vec![
                    Span::styled(
                        hdr,
                        Style::default()
                            .fg(Theme::muted())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        if rule_len > 0 {
                            format!(" {}", "─".repeat(rule_len))
                        } else {
                            String::new()
                        },
                        Style::default().fg(Theme::border()),
                    ),
                ])
            }
            SidebarRow::Workspace { group_idx } => {
                let g = &app.workspaces[*group_idx];
                let arrow = if g.collapsed {
                    ICON_COLLAPSED
                } else {
                    ICON_EXPANDED
                };
                let remove_btn = format!(" {ICON_REMOVE} ");
                let add_btn = format!(" {ICON_PROJECT_ADD} ");
                let remove_w = remove_btn.width();
                let add_w = add_btn.width();
                // Left prefix: " ▾ ◰ " = 5 cells
                let prefix_w = 5;
                let max_name = w.saturating_sub(prefix_w + remove_w + add_w);
                let name = truncate_chars(&g.label, max_name);
                let bg = if is_selected || is_hovered {
                    Theme::selection_bg()
                } else {
                    Theme::sidebar_bg()
                };
                let used = prefix_w + name.width() + remove_w + add_w;
                let pad = pad_to(w, used);

                let add_x = list_rect.x + list_rect.width.saturating_sub(add_w as u16);
                let remove_x = add_x.saturating_sub(remove_w as u16);
                let add_rect = Rect::new(add_x, screen_y, add_w as u16, 1);
                let remove_rect = Rect::new(remove_x, screen_y, remove_w as u16, 1);
                let add_hovered = hit_rect(app.hover_pos, add_rect);
                let remove_hovered = hit_rect(app.hover_pos, remove_rect);
                app.hits
                    .sidebar_project_add_btns
                    .push((add_rect, *group_idx));
                app.hits.sidebar_remove_btns.push((remove_rect, *group_idx));

                Line::from(vec![
                    Span::styled(
                        format!(" {arrow} "),
                        Style::default().fg(Theme::dim()).bg(bg),
                    ),
                    Span::styled(
                        format!("{ICON_FOLDER} "),
                        Style::default().fg(Theme::accent_cyan()).bg(bg),
                    ),
                    Span::styled(
                        name,
                        Style::default()
                            .fg(Theme::text())
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(pad, Style::default().bg(bg)),
                    Span::styled(
                        remove_btn,
                        Style::default()
                            .fg(if remove_hovered {
                                Theme::bg()
                            } else {
                                Theme::red()
                            })
                            .bg(if remove_hovered { Theme::red() } else { bg })
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        add_btn,
                        Style::default()
                            .fg(if add_hovered {
                                Theme::bg()
                            } else {
                                Theme::accent()
                            })
                            .bg(if add_hovered { Theme::accent() } else { bg })
                            .add_modifier(Modifier::BOLD),
                    ),
                ])
            }
            SidebarRow::LiveSession { live_idx } => {
                let (title, is_active, is_busy, unread_done, waiting_perm) = {
                    let ls = &app.live_sessions[*live_idx];
                    let is_active = ls.key == app.active_session_key;
                    let is_busy = ls.is_streaming || (is_active && app.is_streaming);
                    (
                        ls.title.clone(),
                        is_active,
                        is_busy,
                        ls.unread_done,
                        ls.waiting_permission,
                    )
                };
                let target = ConversationTarget::Live {
                    live_idx: *live_idx,
                };
                render_conversation_row(
                    app,
                    list_rect,
                    screen_y,
                    w,
                    &title,
                    is_active,
                    is_busy,
                    unread_done,
                    waiting_perm,
                    is_selected,
                    is_hovered,
                    target,
                )
            }
            SidebarRow::Session {
                group_idx,
                session_idx,
            } => {
                let (title, is_active, is_busy) = {
                    let s = &app.workspaces[*group_idx].sessions[*session_idx];
                    let is_active = app
                        .active_session_path
                        .as_ref()
                        .map(|p| p == &s.path)
                        .unwrap_or(false);
                    let is_busy = is_active && app.is_streaming;
                    (s.title.clone(), is_active, is_busy)
                };
                let target = ConversationTarget::Saved {
                    group_idx: *group_idx,
                    session_idx: *session_idx,
                };
                render_conversation_row(
                    app,
                    list_rect,
                    screen_y,
                    w,
                    &title,
                    is_active,
                    is_busy,
                    false,
                    false,
                    is_selected,
                    is_hovered,
                    target,
                )
            }
        };
        lines.push(line);
    }

    // Helpful empty-state hint when no projects are added yet
    if app.workspaces.is_empty() && lines.len() + 3 <= visible_h {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "  No projects yet.",
            Style::default().fg(Theme::muted()),
        )));
        lines.push(Line::from(Span::styled(
            "  Click + New Conversation",
            Style::default().fg(Theme::dim()),
        )));
        lines.push(Line::from(Span::styled(
            "  to pick a folder.",
            Style::default().fg(Theme::dim()),
        )));
    }

    frame.render_widget(Paragraph::new(lines), list_rect);
}

#[allow(clippy::too_many_arguments)]
fn render_conversation_row(
    app: &mut App,
    list_rect: Rect,
    screen_y: u16,
    w: usize,
    raw_title: &str,
    is_active: bool,
    is_busy: bool,
    unread_done: bool,
    waiting_perm: bool,
    is_selected: bool,
    is_hovered: bool,
    target: ConversationTarget,
) -> Line<'static> {
    let (status_icon, status_color) = if waiting_perm {
        (ICON_WAITING_PERM, Theme::amber())
    } else if is_busy {
        (spinner_char(app.tick), Theme::amber())
    } else if unread_done {
        (ICON_UNREAD, Theme::green())
    } else if is_active {
        (ICON_ACTIVE, Theme::green())
    } else {
        (ICON_IDLE, Theme::dim())
    };

    let bg = if is_selected || is_hovered {
        Theme::selection_bg()
    } else if is_active {
        Theme::card_bg()
    } else {
        Theme::sidebar_bg()
    };

    // Left prefix: "   <1-cell icon> " = 5 cells
    // Right actions: " ⊟" (2 cells) + " ⋮ " (3 cells) = 5 cells
    let left_prefix_w = 5;
    let arch_str = format!(" {ICON_ARCHIVE}");
    let menu_str = format!(" {ICON_MENU} ");
    let arch_w = arch_str.width();
    let menu_w = menu_str.width();
    let right_w = arch_w + menu_w;

    let max_title = w.saturating_sub(left_prefix_w + right_w);
    let title = truncate_chars(raw_title, max_title);
    let pad = pad_to(w, left_prefix_w + title.width() + right_w);

    let menu_x = list_rect.x + list_rect.width.saturating_sub(menu_w as u16);
    let arch_x = menu_x.saturating_sub(arch_w as u16);
    let arch_rect = Rect::new(arch_x, screen_y, arch_w as u16, 1);
    let menu_rect = Rect::new(menu_x, screen_y, menu_w as u16, 1);
    let arch_hovered = hit_rect(app.hover_pos, arch_rect);
    let menu_hovered = hit_rect(app.hover_pos, menu_rect);

    app.hits
        .sidebar_archive_btns
        .push((arch_rect, target.clone()));
    app.hits.sidebar_menu_btns.push((menu_rect, target));

    let title_color = if is_busy {
        Theme::amber()
    } else if is_active || unread_done || is_selected || is_hovered {
        Theme::text()
    } else {
        Theme::text_soft()
    };

    Line::from(vec![
        Span::styled(
            format!("   {status_icon} "),
            Style::default().fg(status_color).bg(bg),
        ),
        Span::styled(
            title,
            Style::default()
                .fg(title_color)
                .bg(bg)
                .add_modifier(if is_active || is_busy {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ),
        Span::styled(pad, Style::default().bg(bg)),
        Span::styled(
            arch_str,
            Style::default()
                .fg(if arch_hovered {
                    Theme::red()
                } else if is_hovered || is_selected {
                    Theme::text_soft()
                } else {
                    Theme::dim()
                })
                .bg(bg),
        ),
        Span::styled(
            menu_str,
            Style::default()
                .fg(if menu_hovered {
                    Theme::accent()
                } else if is_hovered || is_selected {
                    Theme::text_soft()
                } else {
                    Theme::dim()
                })
                .bg(bg),
        ),
    ])
}
