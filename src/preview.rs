use crate::external::AvailableTools;
use crate::theme::Theme;
use ansi_to_tui::IntoText;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use std::io::Read;
use std::path::Path;
use std::process::Command;

/// Rich inline file preview powered by `shell-tools`:
/// - `.md` -> `glow`
/// - `.csv`/`.tsv`/`.parquet` -> `duckdb`
/// - images (`.png`/`.jpg`/`.webp`/`.gif`/`.svg`) -> `chafa`
/// - archives (`.zip`/`.tar`/`.gz`/`.tgz`/`.7z`/`.ssm`) -> `ouch` / `7zz`
/// - code/text -> `bat --color=always` (rendered with true ANSI colors inside Ratatui!)
pub fn generate_rich_preview(
    cwd: &Path,
    rel_path: &str,
    width: u16,
    height: u16,
    tools: &AvailableTools,
) -> (String, Vec<Line<'static>>) {
    let full = cwd.join(rel_path);
    let ext = full
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let w = width.clamp(24, 240);
    let h = height.clamp(8, 80);

    // 1. Images -> chafa
    if matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg"
    ) && tools.chafa
    {
        if let Ok(out) = Command::new("chafa")
            .args([
                "--format",
                "symbols",
                "--symbols",
                "half",
                "--size",
                &format!("{w}x{h}"),
            ])
            .arg(&full)
            .output()
        {
            if out.status.success() && !out.stdout.is_empty() {
                if let Some(lines) = ansi_bytes_to_lines(&out.stdout) {
                    return ("chafa".to_string(), lines);
                }
            }
        }
    }

    // 2. Tabular / DB / JSON data -> duckdb
    if matches!(
        ext.as_str(),
        "csv" | "tsv" | "parquet" | "json" | "xlsx" | "db" | "duckdb"
    ) && tools.duckdb
    {
        let out = if matches!(ext.as_str(), "db" | "duckdb") {
            Command::new("duckdb")
                .args(["-readonly", "-box"])
                .arg(&full)
                .args(["-c", "SHOW TABLES;"])
                .output()
        } else {
            let escaped = full.display().to_string().replace('\'', "''");
            let sql = format!("SELECT * FROM read_auto('{escaped}') LIMIT 40;");
            Command::new("duckdb").args(["-box", "-c", &sql]).output()
        };
        if let Ok(out) = out {
            if out.status.success() && !out.stdout.is_empty() {
                let text = String::from_utf8_lossy(&out.stdout);
                let lines: Vec<Line<'static>> = text
                    .lines()
                    .take(200)
                    .map(|l| {
                        Line::from(Span::styled(
                            l.to_string(),
                            Style::default().fg(Theme::text_soft()),
                        ))
                    })
                    .collect();
                return ("duckdb".to_string(), lines);
            }
        }
    }

    // 3. Markdown -> lume (preferred) or glow
    if matches!(ext.as_str(), "md" | "markdown") {
        if tools.lume {
            if let Ok(out) = Command::new("lume")
                .args(["-p", "--ansi", "--width", &w.to_string()])
                .arg(&full)
                .output()
            {
                if out.status.success() && !out.stdout.is_empty() {
                    if let Some(lines) = ansi_bytes_to_lines(&out.stdout) {
                        return ("lume".to_string(), lines);
                    }
                }
            }
        }
        if tools.glow {
            if let Ok(out) = Command::new("glow")
                .args(["-s", "dark", "-w", &w.to_string()])
                .arg(&full)
                .env("CLICOLOR_FORCE", "1")
                .output()
            {
                if out.status.success() && !out.stdout.is_empty() {
                    if let Some(lines) = ansi_bytes_to_lines(&out.stdout) {
                        return ("glow".to_string(), lines);
                    }
                }
            }
        }
    }

    // 3.5. PDF page 1 -> pdftoppm + chafa
    if ext == "pdf" && tools.chafa && crate::external::has_cmd("pdftoppm") {
        let prefix = std::env::temp_dir().join(format!("agent-tui-pdf-{}", std::process::id()));
        let png_path =
            std::env::temp_dir().join(format!("agent-tui-pdf-{}.png", std::process::id()));
        let _ = std::fs::remove_file(&png_path);
        let ok = Command::new("pdftoppm")
            .args(["-png", "-singlefile", "-f", "1", "-l", "1", "-r", "100"])
            .arg(&full)
            .arg(&prefix)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok && png_path.is_file() {
            let rendered = Command::new("chafa")
                .args([
                    "--format",
                    "symbols",
                    "--symbols",
                    "half",
                    "--size",
                    &format!("{w}x{h}"),
                ])
                .arg(&png_path)
                .output();
            let _ = std::fs::remove_file(&png_path);
            if let Ok(out) = rendered {
                if out.status.success() && !out.stdout.is_empty() {
                    if let Some(lines) = ansi_bytes_to_lines(&out.stdout) {
                        return ("pdf+chafa".to_string(), lines);
                    }
                }
            }
        } else {
            let _ = std::fs::remove_file(&png_path);
        }
    }

    // 4. Archives -> ouch
    if matches!(
        ext.as_str(),
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "ssm" | "zst"
    ) && tools.ouch
    {
        if let Ok(out) = Command::new("ouch").arg("list").arg(&full).output() {
            if out.status.success() && !out.stdout.is_empty() {
                let text = String::from_utf8_lossy(&out.stdout);
                let lines: Vec<Line<'static>> = text
                    .lines()
                    .take(200)
                    .map(|l| {
                        Line::from(Span::styled(
                            l.to_string(),
                            Style::default().fg(Theme::accent_cyan()),
                        ))
                    })
                    .collect();
                return ("ouch".to_string(), lines);
            }
        }
    }

    // 4.5. Regular-file & binary sniff BEFORE invoking `bat` (bounded read prevents OOM/FIFO hang)
    let meta = match std::fs::metadata(&full) {
        Ok(m) if m.is_file() => m,
        Ok(_) => {
            return (
                "special".to_string(),
                vec![Line::from(Span::styled(
                    "(not a regular file)",
                    Style::default().fg(Theme::muted()),
                ))],
            );
        }
        Err(e) => {
            return (
                "error".to_string(),
                vec![Line::from(Span::styled(
                    format!("(unreadable: {e})"),
                    Style::default().fg(Theme::red()),
                ))],
            );
        }
    };
    let total_size = meta.len();
    let mut sample = Vec::new();
    if let Ok(f) = std::fs::File::open(&full) {
        let _ = std::io::Read::take(f, 256 * 1024).read_to_end(&mut sample);
    }
    if sample.is_empty() {
        return (
            "text".to_string(),
            vec![Line::from(Span::styled(
                "(empty file)",
                Style::default().fg(Theme::muted()),
            ))],
        );
    }
    if sample.iter().take(8192).any(|&b| b == 0) {
        return (
            "binary".to_string(),
            vec![Line::from(Span::styled(
                format!("(binary file, {total_size} bytes)"),
                Style::default().fg(Theme::muted()),
            ))],
        );
    }

    // 5. Code & text -> bat --no-config --color=always
    if tools.bat {
        if let Ok(out) = Command::new("bat")
            .args([
                "--no-config",
                "--color=always",
                "--style=numbers",
                "--paging=never",
                "--line-range",
                ":250",
                "--terminal-width",
                &w.to_string(),
                "--",
            ])
            .arg(&full)
            .output()
        {
            if out.status.success() && !out.stdout.is_empty() {
                if let Some(lines) = ansi_bytes_to_lines(&out.stdout) {
                    return ("bat".to_string(), lines);
                }
            }
        }
    }

    // Fallback: plain Rust reader with line numbers
    let text = String::from_utf8_lossy(&sample);
    let lines: Vec<Line<'static>> = text
        .lines()
        .take(250)
        .enumerate()
        .map(|(i, l)| {
            Line::from(vec![
                Span::styled(
                    format!("{:>4} ", i + 1),
                    Style::default().fg(Theme::dim()).bg(Theme::code_bg()),
                ),
                Span::styled(
                    l.to_string(),
                    Style::default().fg(Theme::text_soft()).bg(Theme::code_bg()),
                ),
            ])
        })
        .collect();
    ("text".to_string(), lines)
}

fn ansi_bytes_to_lines(bytes: &[u8]) -> Option<Vec<Line<'static>>> {
    let text = bytes.into_text().ok()?;
    let lines: Vec<Line<'static>> = text
        .lines
        .into_iter()
        .take(250)
        .map(|l| {
            let owned_spans: Vec<Span<'static>> = l
                .spans
                .into_iter()
                .map(|s| Span::styled(s.content.into_owned(), s.style))
                .collect();
            Line::from(owned_spans)
        })
        .collect();
    if lines.is_empty() {
        None
    } else {
        Some(lines)
    }
}
