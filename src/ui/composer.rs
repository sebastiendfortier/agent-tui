use crate::app::{AgentMode, App, FocusPane};
use crate::theme::Theme;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use ratatui::Frame;

pub fn render(frame: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == FocusPane::Composer;
    let border_color = if focused {
        Theme::border_active()
    } else {
        Theme::border()
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(Theme::composer_bg()));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 2 || inner.width < 12 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);

    let editor_area = chunks[0];
    let toolbar_area = chunks[1];
    app.hits.composer_editor = editor_area;

    // Editor content or placeholder
    if app.input.is_empty() {
        let placeholder = if app.is_streaming {
            "Agent running… type to steer, or press Esc to stop".to_string()
        } else {
            format!(
                "Ask {} anything… (Enter send · Ctrl+Enter/Alt+Enter newline · @file · /cmd)",
                app.backend.badge()
            )
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                placeholder,
                Style::default().fg(Theme::dim()),
            ))),
            editor_area,
        );
    } else {
        let select = app.composer_select;
        let width = editor_area.width.max(1) as usize;
        let mut lines = Vec::new();
        let mut row = String::new();
        let flush = |row: &mut String, lines: &mut Vec<String>| {
            lines.push(std::mem::take(row));
        };
        for ch in app.input.chars() {
            if ch == '\n' {
                flush(&mut row, &mut lines);
                continue;
            }
            row.push(ch);
            if row.chars().count() >= width {
                flush(&mut row, &mut lines);
            }
        }
        if !row.is_empty() || lines.is_empty() {
            lines.push(row);
        }
        let rendered: Vec<Line<'static>> = lines
            .into_iter()
            .enumerate()
            .map(|(i, text)| {
                let y = editor_area.y + i as u16;
                app.hits
                    .composer_line_text
                    .push((editor_area.x, y, text.clone()));
                let line = Line::from(Span::styled(text, Style::default().fg(Theme::text())));
                match select {
                    Some(sel) => crate::ui::chat::highlight_line(line, editor_area.x, y, sel),
                    None => line,
                }
            })
            .collect();
        frame.render_widget(Paragraph::new(rendered), editor_area);
    }

    // Place terminal cursor accurately when composer is focused
    if focused && app.modal == crate::app::ActiveModal::None {
        let before = &app.input[..app.cursor];
        let mut row: u16 = 0;
        let mut col: u16 = 0;
        let max_w = editor_area.width.max(1);
        for ch in before.chars() {
            if ch == '\n' {
                row += 1;
                col = 0;
            } else {
                col += 1;
                if col >= max_w {
                    row += 1;
                    col = 0;
                }
            }
        }
        let cx = editor_area.x + col.min(editor_area.width.saturating_sub(1));
        let cy = editor_area.y + row.min(editor_area.height.saturating_sub(1));
        frame.set_cursor_position((cx, cy));
    }

    // Bottom pill toolbar (Cursor / Antigravity style!)
    render_toolbar(frame, app, toolbar_area);
}

fn render_toolbar(frame: &mut Frame, app: &mut App, area: Rect) {
    let caps = app.backend.capabilities();
    let mode_color = match app.agent_mode {
        AgentMode::Agent => Theme::accent(),
        AgentMode::Plan => Theme::purple(),
        AgentMode::Ask => Theme::accent_cyan(),
    };

    let backend_txt = if app.available_backends.len() > 1 {
        format!(" ◈ {} ", app.backend.badge())
    } else {
        format!(" {} ", app.backend.badge())
    };
    let mode_txt = format!(" {} {} ", app.agent_mode.icon(), app.agent_mode.label());
    let model_txt = format!(" ❖ {} ", app.current_model_name());
    let show_think = caps.supports_thinking();
    let think_txt = if show_think {
        format!(" ⚡ {} ", app.current_thinking_label())
    } else {
        String::new()
    };
    let send_txt = if app.is_streaming {
        " ■ Stop "
    } else {
        " Send ↵ "
    };

    let mut x = area.x;
    let backend_w = backend_txt.chars().count() as u16;
    app.hits.backend_pill = Rect::new(x, area.y, backend_w, 1);
    x += backend_w + 1;

    let mode_w = mode_txt.chars().count() as u16;
    app.hits.mode_pill = Rect::new(x, area.y, mode_w, 1);
    x += mode_w + 1;

    let model_w = model_txt.chars().count() as u16;
    app.hits.model_pill = Rect::new(x, area.y, model_w, 1);
    x += model_w;

    if show_think {
        x += 1;
        let think_w = think_txt.chars().count() as u16;
        app.hits.thinking_pill = Rect::new(x, area.y, think_w, 1);
        x += think_w;
    } else {
        app.hits.thinking_pill = Rect::default();
    }

    let send_w = send_txt.chars().count() as u16;
    let send_x = area.x + area.width.saturating_sub(send_w);
    app.hits.send_pill = Rect::new(send_x, area.y, send_w, 1);

    let pad = send_x.saturating_sub(x) as usize;

    let mut spans = vec![
        Span::styled(
            backend_txt,
            Style::default()
                .fg(Theme::bg())
                .bg(Theme::accent())
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            mode_txt,
            Style::default()
                .fg(mode_color)
                .bg(Theme::pill_bg())
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            model_txt,
            Style::default().fg(Theme::text_soft()).bg(Theme::pill_bg()),
        ),
    ];
    if show_think {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            think_txt,
            Style::default()
                .fg(if app.current_thinking_label() == "off" {
                    Theme::muted()
                } else {
                    Theme::amber()
                })
                .bg(Theme::pill_bg()),
        ));
    }
    spans.push(Span::raw(" ".repeat(pad)));
    spans.push(Span::styled(
        send_txt,
        Style::default()
            .fg(Theme::bg())
            .bg(if app.is_streaming {
                Theme::red()
            } else {
                Theme::accent()
            })
            .add_modifier(Modifier::BOLD),
    ));

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

pub fn render_completions(frame: &mut Frame, app: &App) {
    let comp = app.hits.composer_rect;
    if comp.width < 20 || comp.y < 4 {
        return;
    }

    let h = (app.completion_items.len() as u16 + 2).min(10).min(comp.y);
    let w = comp.width.min(56);
    let popup = Rect::new(comp.x + 1, comp.y.saturating_sub(h), w, h);

    frame.render_widget(Clear, popup);

    let title = match app.completion_trigger {
        Some((_, '@')) => " Mention File (Tab to insert) ",
        _ => " Slash Commands (Tab to insert) ",
    };

    let block = Block::default()
        .title(Span::styled(title, Style::default().fg(Theme::accent())))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Theme::border_active()))
        .style(Style::default().bg(Theme::card_bg()));

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let lines: Vec<Line<'static>> = app
        .completion_items
        .iter()
        .enumerate()
        .map(|(i, (label, desc))| {
            let selected = i == app.completion_selected;
            let bg = if selected {
                Theme::selection_bg()
            } else {
                Theme::card_bg()
            };
            Line::from(vec![
                Span::styled(
                    format!(" {label} "),
                    Style::default()
                        .fg(if selected {
                            Theme::accent()
                        } else {
                            Theme::text()
                        })
                        .bg(bg)
                        .add_modifier(if selected {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(desc.clone(), Style::default().fg(Theme::muted()).bg(bg)),
            ])
        })
        .collect();

    frame.render_widget(Paragraph::new(lines), inner);
}
