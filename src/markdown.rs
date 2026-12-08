use crate::theme::Theme;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

/// Lightweight, fast streaming Markdown renderer -> styled Ratatui lines.
pub fn render_markdown(input: &str, max_width: usize) -> Vec<Line<'static>> {
    let width = max_width.max(20);
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut in_code_block = false;
    let mut code_lang = String::new();

    for raw_line in input.lines() {
        let trimmed = raw_line.trim_start();

        // Fenced code blocks
        if let Some(rest) = trimmed.strip_prefix("```") {
            if !in_code_block {
                in_code_block = true;
                code_lang = sanitize_terminal_text(rest.trim());
                let label = if code_lang.is_empty() {
                    " code ".to_string()
                } else {
                    format!(" {} ", code_lang)
                };
                out.push(Line::from(vec![
                    Span::styled("╭─", Style::default().fg(Theme::border())),
                    Span::styled(
                        label,
                        Style::default()
                            .fg(Theme::accent_cyan())
                            .bg(Theme::code_bg())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "─".repeat(width.saturating_sub(code_lang.len() + 6)),
                        Style::default().fg(Theme::border()),
                    ),
                ]));
            } else {
                in_code_block = false;
                code_lang.clear();
                out.push(Line::from(Span::styled(
                    format!("╰{}", "─".repeat(width.saturating_sub(2))),
                    Style::default().fg(Theme::border()),
                )));
            }
            continue;
        }

        if in_code_block {
            for chunk in wrap_plain(raw_line, width.saturating_sub(4)) {
                out.push(Line::from(vec![
                    Span::styled("│ ", Style::default().fg(Theme::border())),
                    Span::styled(
                        chunk,
                        Style::default().fg(Theme::text_soft()).bg(Theme::code_bg()),
                    ),
                ]));
            }
            continue;
        }

        // Empty line
        if trimmed.is_empty() {
            out.push(Line::from(""));
            continue;
        }

        // Horizontal rule
        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            out.push(Line::from(Span::styled(
                "─".repeat(width.saturating_sub(2)),
                Style::default().fg(Theme::border()),
            )));
            continue;
        }

        // Headings
        if let Some(h) = trimmed.strip_prefix("### ") {
            out.push(Line::from(Span::styled(
                sanitize_terminal_text(h),
                Style::default()
                    .fg(Theme::accent_cyan())
                    .add_modifier(Modifier::BOLD),
            )));
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("## ") {
            out.push(Line::from(Span::styled(
                sanitize_terminal_text(h),
                Style::default()
                    .fg(Theme::accent())
                    .add_modifier(Modifier::BOLD),
            )));
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("# ") {
            out.push(Line::from(Span::styled(
                sanitize_terminal_text(h),
                Style::default()
                    .fg(Theme::text())
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            )));
            continue;
        }

        // Blockquote
        if let Some(q) = trimmed.strip_prefix("> ") {
            for chunk in wrap_plain(q, width.saturating_sub(4)) {
                out.push(Line::from(vec![
                    Span::styled("┃ ", Style::default().fg(Theme::accent())),
                    Span::styled(
                        chunk,
                        Style::default()
                            .fg(Theme::text_soft())
                            .add_modifier(Modifier::ITALIC),
                    ),
                ]));
            }
            continue;
        }

        // Bullet list
        let indent_len = raw_line.len() - trimmed.len();
        if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let indent = " ".repeat(indent_len.min(8));
            let prefix = format!("{indent}• ");
            let cont = format!("{indent}  ");
            for (i, chunk) in wrap_plain(item, width.saturating_sub(prefix.len() + 1))
                .into_iter()
                .enumerate()
            {
                let mut spans = vec![Span::styled(
                    if i == 0 { prefix.clone() } else { cont.clone() },
                    Style::default().fg(Theme::accent()),
                )];
                spans.extend(parse_inline(&chunk));
                out.push(Line::from(spans));
            }
            continue;
        }

        // Regular paragraph with word wrap + inline formatting
        for chunk in wrap_plain(raw_line, width) {
            out.push(Line::from(parse_inline(&chunk)));
        }
    }

    if in_code_block {
        out.push(Line::from(Span::styled(
            format!("╰{}", "─".repeat(width.saturating_sub(2))),
            Style::default().fg(Theme::border()),
        )));
    }

    out
}

fn parse_inline(line: &str) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut i = 0;
    let mut buf = String::new();

    let flush = |buf: &mut String, spans: &mut Vec<Span<'static>>| {
        if !buf.is_empty() {
            spans.push(Span::styled(
                std::mem::take(buf),
                Style::default().fg(Theme::text()),
            ));
        }
    };

    while i < n {
        // Inline code: `...`
        if chars[i] == '`' {
            if let Some(end) = (i + 1..n).find(|&j| chars[j] == '`') {
                flush(&mut buf, &mut spans);
                let code: String = chars[i + 1..end].iter().collect();
                spans.push(Span::styled(
                    format!(" {code} "),
                    Style::default()
                        .fg(Theme::accent_cyan())
                        .bg(Theme::pill_bg()),
                ));
                i = end + 1;
                continue;
            }
        }
        // Bold: **...**
        if i + 1 < n && chars[i] == '*' && chars[i + 1] == '*' {
            if let Some(end) =
                (i + 2..n.saturating_sub(1)).find(|&j| chars[j] == '*' && chars[j + 1] == '*')
            {
                flush(&mut buf, &mut spans);
                let bold: String = chars[i + 2..end].iter().collect();
                spans.push(Span::styled(
                    bold,
                    Style::default()
                        .fg(Theme::text())
                        .add_modifier(Modifier::BOLD),
                ));
                i = end + 2;
                continue;
            }
        }
        buf.push(chars[i]);
        i += 1;
    }
    flush(&mut buf, &mut spans);
    if spans.is_empty() {
        spans.push(Span::raw(""));
    }
    spans
}

/// Strip raw ANSI escape sequences & control characters so untrusted output never corrupts Ratatui.
pub fn sanitize_terminal_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') | Some('P') | Some('_') | Some('^') | Some('X') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some('(' | ')' | '*' | '+' | '-' | '.' | '/') => {
                    chars.next();
                    let _ = chars.next();
                }
                Some(next) if (' '..='~').contains(&next) => {
                    chars.next();
                }
                _ => {}
            }
            continue;
        }
        if c == '\t' {
            out.push_str("    ");
        } else if c == '\r' || (c.is_control() && c != '\n') {
            continue;
        } else {
            out.push(c);
        }
    }
    out
}

pub fn wrap_plain(text: &str, max_width: usize) -> Vec<String> {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let w = max_width.max(10);
    let clean = sanitize_terminal_text(text);
    if clean.is_empty() {
        return vec![String::new()];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_w = 0usize;

    for word in clean.split_inclusive(' ') {
        let word_w = UnicodeWidthStr::width(word);
        if current_w + word_w <= w {
            current.push_str(word);
            current_w += word_w;
        } else if word_w > w {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                current_w = 0;
            }
            let mut chunk = String::new();
            let mut chunk_w = 0usize;
            for ch in word.chars() {
                let cw = UnicodeWidthChar::width(ch).unwrap_or(0).max(1);
                if chunk_w + cw > w && !chunk.is_empty() {
                    lines.push(std::mem::take(&mut chunk));
                    chunk_w = 0;
                }
                chunk.push(ch);
                chunk_w += cw;
                if chunk_w >= w {
                    lines.push(std::mem::take(&mut chunk));
                    chunk_w = 0;
                }
            }
            if !chunk.is_empty() {
                current_w = chunk_w;
                current = chunk;
            }
        } else {
            lines.push(std::mem::take(&mut current));
            current = word.to_string();
            current_w = word_w;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_code_blocks_and_inline() {
        let md = "# Title\n## Sub\n### H3\n> Quote\n- Bullet **bold** and `code`\n---\n```rust\nfn main() {}\n```";
        let lines = render_markdown(md, 60);
        let joined: String = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("Title"));
        assert!(joined.contains("Sub"));
        assert!(joined.contains("Quote"));
        assert!(joined.contains("• "));
        assert!(joined.contains("rust"));
        assert!(joined.contains("fn main() {}"));
    }

    #[test]
    fn handles_unclosed_streaming_code_block_and_long_words() {
        let md = "```python\nprint('streaming...')";
        let lines = render_markdown(md, 40);
        assert!(lines.len() >= 3); // header + body + auto-closed bottom border

        let wrapped = wrap_plain("supercalifragilisticexpialidocious", 12);
        assert!(wrapped.len() >= 3);
        assert!(wrapped.iter().all(|l| l.chars().count() <= 12));
    }

    #[test]
    fn sanitizes_csi_osc_dcs_charset_and_two_byte_escapes() {
        let dirty = "\x1b[31mred\x1b[0m \x1b]0;title\x07\x1bP1$r\x1b\\\x1b(B\x1b=hello\r\x00\n# \x1b[32mHead\x1b[0m";
        let clean = sanitize_terminal_text(dirty);
        assert_eq!(clean, "red hello\n# Head");
        let lines = render_markdown("# \x1b[32mHead\x1b[0m\n```\x1b[31mrust\x1b[0m\n```", 40);
        let joined: String = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("Head"));
        assert!(joined.contains("rust"));
        assert!(!joined.contains('\x1b'));
    }
}
