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
    child: Box<dyn portable_pty::Child + Send + Sync>,
    parser: Arc<Mutex<vt100::Parser>>,
    rows: u16,
    cols: u16,
    pub alive: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for EmbeddedTerminal {
    fn drop(&mut self) {
        self.alive
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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

        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/bash".to_string());
        let mut cmd = CommandBuilder::new(&shell);
        cmd.arg("-l");
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");

        let child = pair.slave.spawn_command(cmd)?;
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
            child,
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

    pub fn write_paste(&mut self, text: &str) {
        let bracketed = self
            .parser
            .lock()
            .map(|p| p.screen().bracketed_paste())
            .unwrap_or(false);
        if bracketed {
            self.write_bytes(b"\x1b[200~");
            self.write_bytes(text.as_bytes());
            self.write_bytes(b"\x1b[201~");
        } else {
            self.write_bytes(text.as_bytes());
        }
    }

    /// Extract the last `max_lines` non-trailing-blank lines of the terminal screen as plain text.
    pub fn screen_text_tail(&self, max_lines: usize) -> String {
        let Ok(p) = self.parser.lock() else {
            return String::new();
        };
        let contents = p.screen().contents();
        let mut lines: Vec<&str> = contents.lines().map(str::trim_end).collect();
        while lines.last().map(|l| l.is_empty()).unwrap_or(false) {
            lines.pop();
        }
        let start = lines.len().saturating_sub(max_lines.max(1));
        lines[start..].join("\n")
    }

    pub fn send_key(&mut self, key: KeyEvent) {
        let app_cursor = self
            .parser
            .lock()
            .map(|p| p.screen().application_cursor())
            .unwrap_or(false);
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if let KeyCode::Char(c) = key.code {
                let ctrl_byte = match c.to_ascii_lowercase() {
                    'a'..='z' => Some((c.to_ascii_lowercase() as u8) - b'a' + 1),
                    '@' | ' ' => Some(0x00),
                    '[' => Some(0x1b),
                    '\\' => Some(0x1c),
                    ']' => Some(0x1d),
                    '^' => Some(0x1e),
                    '_' => Some(0x1f),
                    _ => None,
                };
                if let Some(b) = ctrl_byte {
                    if key.modifiers.contains(KeyModifiers::ALT) {
                        self.write_bytes(&[0x1b, b]);
                    } else {
                        self.write_bytes(&[b]);
                    }
                    return;
                }
            }
        }
        match key.code {
            KeyCode::Enter => self.write_bytes(b"\r"),
            KeyCode::Backspace => self.write_bytes(b"\x7f"),
            KeyCode::Tab => self.write_bytes(b"\t"),
            KeyCode::BackTab => self.write_bytes(b"\x1b[Z"),
            KeyCode::Esc => self.write_bytes(b"\x1b"),
            KeyCode::Up => self.write_bytes(if app_cursor { b"\x1bOA" } else { b"\x1b[A" }),
            KeyCode::Down => self.write_bytes(if app_cursor { b"\x1bOB" } else { b"\x1b[B" }),
            KeyCode::Right => self.write_bytes(if app_cursor { b"\x1bOC" } else { b"\x1b[C" }),
            KeyCode::Left => self.write_bytes(if app_cursor { b"\x1bOD" } else { b"\x1b[D" }),
            KeyCode::Home => self.write_bytes(if app_cursor { b"\x1bOH" } else { b"\x1b[H" }),
            KeyCode::End => self.write_bytes(if app_cursor { b"\x1bOF" } else { b"\x1b[F" }),
            KeyCode::Insert => self.write_bytes(b"\x1b[2~"),
            KeyCode::PageUp => self.write_bytes(b"\x1b[5~"),
            KeyCode::PageDown => self.write_bytes(b"\x1b[6~"),
            KeyCode::Delete => self.write_bytes(b"\x1b[3~"),
            KeyCode::F(n) => {
                let seq: Option<&[u8]> = match n {
                    1 => Some(b"\x1bOP"),
                    2 => Some(b"\x1bOQ"),
                    3 => Some(b"\x1bOR"),
                    4 => Some(b"\x1bOS"),
                    5 => Some(b"\x1b[15~"),
                    6 => Some(b"\x1b[17~"),
                    7 => Some(b"\x1b[18~"),
                    8 => Some(b"\x1b[19~"),
                    9 => Some(b"\x1b[20~"),
                    10 => Some(b"\x1b[21~"),
                    11 => Some(b"\x1b[23~"),
                    12 => Some(b"\x1b[24~"),
                    _ => None,
                };
                if let Some(bytes) = seq {
                    self.write_bytes(bytes);
                }
            }
            KeyCode::Char(c) => {
                let mut buf = [0u8; 4];
                let s = c.encode_utf8(&mut buf);
                if key.modifiers.contains(KeyModifiers::ALT) {
                    self.write_bytes(b"\x1b");
                }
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
                if cell.is_wide_continuation() {
                    continue;
                }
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
