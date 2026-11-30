use crate::app::{App, ChatItem, FocusPane};
use crate::markdown::{render_markdown, wrap_plain};
use crate::pi::sessions::truncate_chars;
use crate::theme::Theme;
use crate::ui::spinner_char;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};
use ratatui::Frame;
use serde_json::Value;
use similar::{ChangeTag, TextDiff};

pub fn render(frame: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == FocusPane::Chat;
    let border_color = if focused {
        Theme::border_active()
    } else {
        Theme::border()
    };

    let session_title = app
        .pi_state
        .session_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("Conversation");

    let block = Block::default()
        .title(Span::styled(
            format!(" {} ", truncate_chars(session_title, 40)),
            Style::default()
                .fg(if focused {
                    Theme::accent()
                } else {
                    Theme::text()
                })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(Theme::bg()));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 2 || inner.width < 12 {
        return;
    }

    if app.items.is_empty() {
        render_welcome(frame, app, inner);
        return;
    }

    let content_w = inner.width.saturating_sub(3) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    // Track (line_index, item_idx, is_thinking) so clicking toggles collapse/expand
    let mut toggle_anchors: Vec<(usize, usize, bool)> = Vec::new();
    // Track (line_index, item_idx) for clickable [Copy] button on assistant/tool messages
    let mut copy_anchors: Vec<(usize, usize)> = Vec::new();

    for (item_idx, item) in app.items.iter().enumerate() {
        match item {
            ChatItem::User { text } => {
                lines.push(Line::from(""));
                lines.push(Line::from(vec![
                    Span::styled("┃ ", Style::default().fg(Theme::accent())),
                    Span::styled(
                        "You",
                        Style::default()
                            .fg(Theme::accent())
                            .add_modifier(Modifier::BOLD),
                    ),
                ]));
                for raw in text.lines() {
                    for chunk in wrap_plain(raw, content_w.saturating_sub(3)) {
                        lines.push(Line::from(vec![
                            Span::styled("┃ ", Style::default().fg(Theme::accent())),
                            Span::styled(
                                chunk,
                                Style::default().fg(Theme::text()).bg(Theme::card_bg()),
                            ),
                        ]));
                    }
                }
                lines.push(Line::from(""));
            }

            ChatItem::Assistant {
                thinking,
                thinking_expanded,
                text,
                streaming,
            } => {
                if !thinking.is_empty() {
                    let arrow = if *thinking_expanded { "▾" } else { "▸" };
                    let label = if *streaming && text.is_empty() {
                        format!("{} Thinking…", spinner_char(app.tick))
                    } else {
                        format!("Thought ({} chars) — click or F2", thinking.chars().count())
                    };
                    toggle_anchors.push((lines.len(), item_idx, true));
                    lines.push(Line::from(vec![
                        Span::styled(format!("{arrow} "), Style::default().fg(Theme::purple())),
                        Span::styled(
                            label,
                            Style::default()
                                .fg(Theme::muted())
                                .add_modifier(Modifier::ITALIC),
                        ),
                    ]));
                    if *thinking_expanded {
                        for raw in thinking.lines().take(80) {
                            for chunk in wrap_plain(raw, content_w.saturating_sub(3)) {
                                lines.push(Line::from(vec![
                                    Span::styled("  │ ", Style::default().fg(Theme::dim())),
                                    Span::styled(
                                        chunk,
                                        Style::default()
                                            .fg(Theme::muted())
                                            .add_modifier(Modifier::ITALIC),
                                    ),
                                ]));
                            }
                        }
                    }
                }

                if !text.is_empty() {
                    if !*streaming {
                        copy_anchors.push((lines.len(), item_idx));
                        lines.push(Line::from(vec![
                            Span::styled(
                                "◈ Assistant ",
                                Style::default()
                                    .fg(Theme::accent_cyan())
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                " [Copy] ",
                                Style::default().fg(Theme::muted()).bg(Theme::pill_bg()),
                            ),
                        ]));
                    }
                    let md_lines = render_markdown(text, content_w);
                    lines.extend(md_lines);
                } else if *streaming && thinking.is_empty() {
                    lines.push(Line::from(Span::styled(
                        format!("{} Generating…", spinner_char(app.tick)),
                        Style::default().fg(Theme::amber()),
                    )));
                }
                lines.push(Line::from(""));
            }

            ChatItem::ToolCall {
                name,
                args,
                output,
                is_error,
                running,
                duration_ms,
                expanded,
                ..
            } => {
                let (icon, summary) = summarize_tool(name, args);
                let (status_sym, status_color) = if *running {
                    (spinner_char(app.tick), Theme::amber())
                } else if *is_error {
                    ("✗", Theme::red())
                } else {
                    ("✓", Theme::green())
                };
                let arrow = if *expanded { "▾" } else { "▸" };
                let dur = duration_ms.map(|ms| format!(" {ms}ms")).unwrap_or_default();

                toggle_anchors.push((lines.len(), item_idx, false));
                lines.push(Line::from(vec![
                    Span::styled("╭ ", Style::default().fg(Theme::border())),
                    Span::styled(format!("{status_sym} "), Style::default().fg(status_color)),
                    Span::styled(
                        format!("{icon} {name} "),
                        Style::default()
                            .fg(Theme::accent_cyan())
                            .bg(Theme::card_bg())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        truncate_chars(&summary, content_w.saturating_sub(name.len() + 18)),
                        Style::default().fg(Theme::text_soft()),
                    ),
                    Span::styled(dur, Style::default().fg(Theme::dim())),
                    Span::styled(format!("  {arrow}"), Style::default().fg(Theme::muted())),
                ]));

                // Inline colored diff preview for edit tool calls!
                if name == "edit" {
                    if let (Some(old), Some(new)) = (
                        args.get("oldText").and_then(|v| v.as_str()),
                        args.get("newText").and_then(|v| v.as_str()),
                    ) {
                        let diff = TextDiff::from_lines(old, new);
                        let max_diff_lines = if *expanded { 60 } else { 8 };
                        for change in diff.iter_all_changes().take(max_diff_lines) {
                            let (prefix, fg, bg) = match change.tag() {
                                ChangeTag::Delete => ("- ", Theme::red(), Theme::diff_del_bg()),
                                ChangeTag::Insert => ("+ ", Theme::green(), Theme::diff_add_bg()),
                                ChangeTag::Equal => ("  ", Theme::muted(), Theme::code_bg()),
                            };
                            let text_line = change.to_string().trim_end_matches('\n').to_string();
                            lines.push(Line::from(vec![
                                Span::styled("│ ", Style::default().fg(Theme::border())),
                                Span::styled(
                                    format!(
                                        "{prefix}{}",
                                        truncate_chars(&text_line, content_w.saturating_sub(6))
                                    ),
                                    Style::default().fg(fg).bg(bg),
                                ),
                            ]));
                        }
                    }
                }

                if *expanded && !output.trim().is_empty() {
                    let clean_lines: Vec<&str> = output
                        .lines()
                        .filter(|l| !crate::pi::rpc::is_shell_env_noise(l))
                        .take(40)
                        .collect();
                    for ol in clean_lines {
                        lines.push(Line::from(vec![
                            Span::styled("│ ", Style::default().fg(Theme::border())),
                            Span::styled(
                                truncate_chars(ol, content_w.saturating_sub(4)),
                                Style::default()
                                    .fg(if *is_error {
                                        Theme::red()
                                    } else {
                                        Theme::muted()
                                    })
                                    .bg(Theme::code_bg()),
                            ),
                        ]));
                    }
                }
                lines.push(Line::from(Span::styled(
                    "╰────────────────────────────────────────",
                    Style::default().fg(Theme::border()),
                )));
            }

            ChatItem::System { text, is_error } => {
                let color = if *is_error {
                    Theme::red()
                } else {
                    Theme::muted()
                };
                for chunk in wrap_plain(text, content_w.saturating_sub(4)) {
                    lines.push(Line::from(vec![
                        Span::styled("  ! ", Style::default().fg(color)),
                        Span::styled(chunk, Style::default().fg(color)),
                    ]));
                }
            }
        }
    }

    let total = lines.len();
    app.chat_total_lines = total;
    let view_h = inner.height as usize;
    let max_scroll = total.saturating_sub(view_h);

    if app.chat_auto_scroll || app.chat_scroll > max_scroll {
        app.chat_scroll = max_scroll;
    }

    // Record visible toggle & copy anchors for mouse click
    for (line_idx, item_idx, is_thinking) in toggle_anchors {
        if line_idx >= app.chat_scroll && line_idx < app.chat_scroll + view_h {
            let screen_y = inner.y + (line_idx - app.chat_scroll) as u16;
            app.hits
                .chat_toggles
                .push((screen_y, item_idx, is_thinking));
        }
    }
    for (line_idx, item_idx) in copy_anchors {
        if line_idx >= app.chat_scroll && line_idx < app.chat_scroll + view_h {
            let screen_y = inner.y + (line_idx - app.chat_scroll) as u16;
            // "◈ Assistant " is 12 chars wide, " [Copy] " is 8 chars wide
            app.hits
                .chat_copy_btns
                .push((Rect::new(inner.x + 12, screen_y, 8, 1), item_idx));
        }
    }

    let select = app.chat_select;
    let visible: Vec<Line<'static>> = lines
        .into_iter()
        .skip(app.chat_scroll)
        .take(view_h)
        .enumerate()
        .map(|(offset, mut line)| {
            let screen_y = inner.y + offset as u16;
            let plain: String = line.spans.iter().map(|s| s.content.to_string()).collect();
            app.hits.chat_line_text.push((inner.x, screen_y, plain));
            if let Some((ax, ay, bx, by)) = select {
                let y0 = ay.min(by);
                let y1 = ay.max(by);
                if screen_y >= y0 && screen_y <= y1 && !(ax == bx && ay == by) {
                    for span in &mut line.spans {
                        span.style = span.style.bg(Theme::selection_bg());
                    }
                }
            }
            line
        })
        .collect();

    frame.render_widget(Paragraph::new(visible), inner);

    // Subtle right scrollbar
    if total > view_h {
        let mut sb_state = ScrollbarState::new(max_scroll).position(app.chat_scroll);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .thumb_style(Style::default().fg(Theme::border_active()))
                .track_style(Style::default().fg(Theme::border())),
            inner,
            &mut sb_state,
        );
    }
}

fn render_welcome(frame: &mut Frame, app: &App, area: Rect) {
    let lines = vec![
        Line::from(""),
        Line::from(""),
        Line::from(Span::styled(
            "   ◈  Agent TUI",
            Style::default()
                .fg(Theme::accent())
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            format!(
                "   Cursor & Antigravity-inspired workspace · {}",
                app.backend.label()
            ),
            Style::default().fg(Theme::muted()),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("   Model     ", Style::default().fg(Theme::dim())),
            Span::styled(
                app.current_model_name(),
                Style::default()
                    .fg(Theme::text())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("   •   Thinking: ", Style::default().fg(Theme::dim())),
            Span::styled(
                app.current_thinking_label().to_string(),
                Style::default().fg(Theme::accent_cyan()),
            ),
        ]),
        Line::from(vec![
            Span::styled("   Backend   ", Style::default().fg(Theme::dim())),
            Span::styled(
                app.pi_bin_label.clone(),
                Style::default().fg(Theme::text_soft()),
            ),
        ]),
        Line::from(vec![
            Span::styled("   Tools     ", Style::default().fg(Theme::dim())),
            Span::styled(
                app.tools.summary(),
                Style::default().fg(Theme::accent_cyan()),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "   Quick tips:",
            Style::default()
                .fg(Theme::text_soft())
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            Span::styled("   • Type ", Style::default().fg(Theme::muted())),
            Span::styled("@file", Style::default().fg(Theme::accent_cyan())),
            Span::styled(
                " to mention files, or ",
                Style::default().fg(Theme::muted()),
            ),
            Span::styled("/command", Style::default().fg(Theme::accent_cyan())),
            Span::styled(" for actions", Style::default().fg(Theme::muted())),
        ]),
        Line::from(vec![
            Span::styled("   • Press ", Style::default().fg(Theme::muted())),
            Span::styled("Ctrl+K", Style::default().fg(Theme::accent())),
            Span::styled(
                " for Command Palette, ",
                Style::default().fg(Theme::muted()),
            ),
            Span::styled("Alt+M", Style::default().fg(Theme::accent())),
            Span::styled(" to switch models, ", Style::default().fg(Theme::muted())),
            Span::styled("F6", Style::default().fg(Theme::accent())),
            Span::styled(" for Customizations", Style::default().fg(Theme::muted())),
        ]),
        Line::from(vec![Span::styled(
            "   • Click any session on the left, click pills below, or drag pane borders",
            Style::default().fg(Theme::muted()),
        )]),
    ];

    frame.render_widget(Paragraph::new(lines), area);
}

fn summarize_tool(name: &str, args: &Value) -> (&'static str, String) {
    match name {
        "bash" => (
            "$",
            args.get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .lines()
                .next()
                .unwrap_or("")
                .to_string(),
        ),
        "read" => (
            "📖",
            args.get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        ),
        "edit" => (
            "✎",
            args.get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        ),
        "write" => (
            "✦",
            args.get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        ),
        "grep" | "find" | "ls" => (
            "🔎",
            args.get("pattern")
                .or_else(|| args.get("path"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        ),
        _ => ("⚙", args.to_string()),
    }
}
