use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Embedded interactive login terminal backed by `portable-pty` + `vt100`.
pub struct EmbeddedTerminal {
    pub cwd: PathBuf,
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    parser: Arc<Mutex<vt100::Parser>>,
    rows: u16,
    cols: u16,
    pub alive: Arc<std::sync::atomic::AtomicBool>,
}

impl EmbeddedTerminal {
    pub fn spawn(cwd: &Path, rows: u16, cols: u16) -> Result<Self> {
        let rows = rows.max(6);
        let cols = cols.max(20);
        let pty_system = native_pty_system();
        let pair = pty_system.openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })?;

        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());
        let mut cmd = CommandBuilder::new(&shell);
        cmd.arg("-l");
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");

        let _child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;

        let parser = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, 1000)));
        let parser_bg = Arc::clone(&parser);
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let alive_bg = Arc::clone(&alive);

        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        alive_bg.store(false, std::sync::atomic::Ordering::Relaxed);
                        break;
                    }
                    Ok(n) => {
                        if let Ok(mut p) = parser_bg.lock() {
                            p.process(&buf[..n]);
                        }
                    }
                }
            }
        });

        Ok(Self {
            cwd: cwd.to_path_buf(),
            master: pair.master,
            writer,
            parser,
            rows,
            cols,
            alive,
        })
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let rows = rows.max(4);
        let cols = cols.max(16);
        if rows == self.rows && cols == self.cols {
            return;
        }
        self.rows = rows;
        self.cols = cols;
        let _ = self.master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
        if let Ok(mut p) = self.parser.lock() {
            p.set_size(rows, cols);
        }
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) {
        let _ = self.writer.write_all(bytes);
        let _ = self.writer.flush();
    }

    pub fn send_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if let KeyCode::Char(c) = key.code {
                let lower = c.to_ascii_lowercase();
                if lower.is_ascii_lowercase() {
                    let ctrl_byte = (lower as u8) - b'a' + 1;
                    self.write_bytes(&[ctrl_byte]);
                    return;
                }
            }
        }
        match key.code {
            KeyCode::Enter => self.write_bytes(b"\r"),
            KeyCode::Backspace => self.write_bytes(b"\x7f"),
            KeyCode::Tab => self.write_bytes(b"\t"),
            KeyCode::Esc => self.write_bytes(b"\x1b"),
            KeyCode::Up => self.write_bytes(b"\x1b[A"),
            KeyCode::Down => self.write_bytes(b"\x1b[B"),
            KeyCode::Right => self.write_bytes(b"\x1b[C"),
            KeyCode::Left => self.write_bytes(b"\x1b[D"),
            KeyCode::Home => self.write_bytes(b"\x1b[H"),
            KeyCode::End => self.write_bytes(b"\x1b[F"),
            KeyCode::PageUp => self.write_bytes(b"\x1b[5~"),
            KeyCode::PageDown => self.write_bytes(b"\x1b[6~"),
            KeyCode::Delete => self.write_bytes(b"\x1b[3~"),
            KeyCode::Char(c) => {
                let mut buf = [0u8; 4];
                let s = c.encode_utf8(&mut buf);
                self.write_bytes(s.as_bytes());
            }
            _ => {}
        }
    }

    pub fn render_lines(&self) -> (Vec<Line<'static>>, (u16, u16)) {
        let Ok(p) = self.parser.lock() else {
            return (Vec::new(), (0, 0));
        };
        let screen = p.screen();
        let (rows, cols) = screen.size();
        let cursor = screen.cursor_position();
        let mut lines = Vec::with_capacity(rows as usize);

        for r in 0..rows {
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut cur_text = String::new();
            let mut cur_style = Style::default();

            for c in 0..cols {
                let Some(cell) = screen.cell(r, c) else {
                    continue;
                };
                let mut style = Style::default()
                    .fg(vt_color(cell.fgcolor()))
                    .bg(vt_color(cell.bgcolor()));
                if cell.bold() {
                    style = style.add_modifier(Modifier::BOLD);
                }
                if cell.italic() {
                    style = style.add_modifier(Modifier::ITALIC);
                }
                if cell.underline() {
                    style = style.add_modifier(Modifier::UNDERLINED);
                }
                if cell.inverse() {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                let contents = cell.contents();
                let ch = if contents.is_empty() {
                    " "
                } else {
                    contents.as_str()
                };
                if style == cur_style {
                    cur_text.push_str(ch);
                } else {
                    if !cur_text.is_empty() {
                        spans.push(Span::styled(std::mem::take(&mut cur_text), cur_style));
                    }
                    cur_style = style;
                    cur_text.push_str(ch);
                }
            }
            if !cur_text.is_empty() {
                spans.push(Span::styled(cur_text, cur_style));
            }
            lines.push(Line::from(spans));
        }

        (lines, cursor)
    }
}

fn vt_color(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}
