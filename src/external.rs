use anyhow::Result;
use base64::Engine;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Default)]
pub struct AvailableTools {
    pub rg: bool,
    pub fd: bool,
    pub fzf: bool,
    pub bat: bool,
    pub delta: bool,
    pub yazi: bool,
    pub lume: bool,
    pub glow: bool,
    pub chafa: bool,
    pub duckdb: bool,
    pub ouch: bool,
    pub editor: Option<String>,
}

pub fn has_cmd(name: &str) -> bool {
    let Ok(path_var) = std::env::var("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|d| crate::pi::rpc::is_executable_file(&d.join(name)))
}

pub fn detect_tools() -> AvailableTools {
    let editor = std::env::var("VISUAL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            ["nvim", "micro", "fresh", "nano", "vi"]
                .into_iter()
                .find(|c| has_cmd(c))
                .map(|s| s.to_string())
        });

    AvailableTools {
        rg: has_cmd("rg"),
        fd: has_cmd("fd"),
        fzf: has_cmd("fzf"),
        bat: has_cmd("bat"),
        delta: has_cmd("delta"),
        yazi: has_cmd("yazi"),
        lume: has_cmd("lume"),
        glow: has_cmd("glow"),
        chafa: has_cmd("chafa"),
        duckdb: has_cmd("duckdb"),
        ouch: has_cmd("ouch"),
        editor,
    }
}

impl AvailableTools {
    pub fn summary(&self) -> String {
        let mut list = Vec::new();
        for (ok, name) in [
            (self.rg, "rg"),
            (self.fd, "fd"),
            (self.fzf, "fzf"),
            (self.bat, "bat"),
            (self.delta, "delta"),
            (self.lume, "lume"),
            (self.glow, "glow"),
            (self.chafa, "chafa"),
            (self.duckdb, "duckdb"),
            (self.yazi, "yazi"),
        ] {
            if ok {
                list.push(name);
            }
        }
        if let Some(ref ed) = self.editor {
            list.push(ed.as_str());
        }
        if list.is_empty() {
            "none (load shell-tools SSM)".to_string()
        } else {
            list.join(" · ")
        }
    }
}

/// Interactive `fzf` file picker with `bat` preview (uses `rg --files` when available).
pub fn pick_file_fzf(cwd: &Path, tools: &AvailableTools) -> Result<Option<String>> {
    if !tools.fzf {
        anyhow::bail!("`fzf` not found on PATH (load shell-tools SSM)");
    }

    let list_cmd = if tools.rg {
        "rg --files --hidden --glob '!.git'"
    } else {
        "git ls-files --cached --others --exclude-standard 2>/dev/null || find . -maxdepth 4 -type f"
    };

    let preview = if tools.bat {
        "bat --color=always --style=numbers --line-range :120 {}"
    } else {
        "head -n 80 {}"
    };

    let script = format!(
        "{list_cmd} | fzf --height=100% --border=rounded --prompt='@file > ' --preview \"{preview}\""
    );

    let out = Command::new("bash")
        .arg("-c")
        .arg(&script)
        .current_dir(cwd)
        .stdin(Stdio::inherit())
        .stderr(Stdio::inherit())
        .stdout(Stdio::piped())
        .output()?;

    if !out.status.success() {
        return Ok(None);
    }
    let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if chosen.is_empty() {
        Ok(None)
    } else {
        Ok(Some(chosen))
    }
}

fn user_temp_file(tag: &str) -> std::path::PathBuf {
    let user = std::env::var("USER").unwrap_or_else(|_| "user".to_string());
    std::env::temp_dir().join(format!("agent-tui-{user}-{}-{tag}", std::process::id()))
}

/// Open `yazi` file explorer; if user selects a file via Enter, returns its relative path.
pub fn open_yazi(cwd: &Path, tools: &AvailableTools) -> Result<Option<String>> {
    if !tools.yazi {
        anyhow::bail!("`yazi` not found on PATH (load shell-tools SSM)");
    }
    let chooser = user_temp_file("yazi-chooser");
    let _ = std::fs::remove_file(&chooser);

    let _ = Command::new("yazi")
        .arg(cwd)
        .arg("--chooser-file")
        .arg(&chooser)
        .current_dir(cwd)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;

    let chosen = std::fs::read_to_string(&chooser).ok().and_then(|s| {
        let first = s.lines().next()?.trim();
        if first.is_empty() {
            return None;
        }
        let p = Path::new(first);
        let canon_p = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let canon_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        let rel = canon_p
            .strip_prefix(&canon_cwd)
            .or_else(|_| p.strip_prefix(cwd))
            .unwrap_or(p);
        Some(rel.display().to_string())
    });
    let _ = std::fs::remove_file(&chooser);
    Ok(chosen)
}

/// Open git diff in `delta` (from shell-tools) with side-by-side paging, falling back to `less -R`.
pub fn open_delta_diff(cwd: &Path, file: Option<&str>, tools: &AvailableTools) -> Result<()> {
    let root = crate::git::git_repo_root(cwd).unwrap_or_else(|| cwd.to_path_buf());
    let target = file
        .map(|f| format!(" -- '{}'", f.replace('\'', "'\\''")))
        .unwrap_or_default();
    let pager = if tools.delta {
        "delta --paging=always --side-by-side --line-numbers"
    } else {
        "less -R"
    };
    let script = format!(
        "if git rev-parse --verify --quiet HEAD >/dev/null 2>&1; then git diff HEAD{target}; else git diff --cached{target}; fi | {pager}"
    );
    let _ = Command::new("bash")
        .arg("-c")
        .arg(&script)
        .current_dir(&root)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;
    Ok(())
}

/// Open a file in the user's editor (`$VISUAL`/`$EDITOR`/`nvim`/`micro`/`fresh`).
/// Supports editor strings containing flags (e.g. `code --wait`, `emacs -nw`).
pub fn open_in_editor(cwd: &Path, file: &str, tools: &AvailableTools) -> Result<()> {
    let editor = tools
        .editor
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("No editor found ($EDITOR, nvim, micro, fresh)"))?;
    let mut parts = editor.split_whitespace();
    let prog = parts
        .next()
        .ok_or_else(|| anyhow::anyhow!("Editor command is empty"))?;
    let mut cmd = Command::new(prog);
    for arg in parts {
        cmd.arg(arg);
    }
    let _ = cmd
        .arg(file)
        .current_dir(cwd)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;
    Ok(())
}

fn in_tmux_session() -> bool {
    std::env::var("TMUX")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
}

/// Copy text to the user's local desktop clipboard over SSH/tmux using OSC 52.
/// Caps payload at 74,994 bytes so base64 stays within tmux/xterm OSC 52 limits (~100 KB).
pub fn copy_to_clipboard_osc52(text: &str) -> Result<()> {
    const MAX_OSC52_BYTES: usize = 74_994;
    let slice = if text.len() > MAX_OSC52_BYTES {
        let mut end = MAX_OSC52_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        &text[..end]
    } else {
        text
    };
    let b64 = base64::engine::general_purpose::STANDARD.encode(slice.as_bytes());
    let seq = if in_tmux_session() {
        format!("\x1bPtmux;\x1b\x1b]52;c;{b64}\x07\x1b\\")
    } else {
        format!("\x1b]52;c;{b64}\x07")
    };
    let mut stdout = std::io::stdout();
    stdout.write_all(seq.as_bytes())?;
    stdout.flush()?;
    Ok(())
}

/// Format an OSC 9 terminal desktop notification sequence (sanitized against control chars & `;`).
/// Works over SSH in iTerm2, WezTerm, Ghostty, Windows Terminal, and tmux (with passthrough).
pub fn format_osc9_sequence(message: &str, in_tmux: bool) -> String {
    let clean: String = message
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == ';' { ':' } else { c })
        .take(180)
        .collect();
    if in_tmux {
        format!("\x1bPtmux;\x1b\x1b]9;{clean}\x07\x1b\\")
    } else {
        format!("\x1b]9;{clean}\x07")
    }
}

/// Emit a non-blocking OSC 9 desktop notification to the user's terminal.
pub fn send_terminal_notification(message: &str) -> Result<()> {
    let seq = format_osc9_sequence(message, in_tmux_session());
    let mut stdout = std::io::stdout();
    stdout.write_all(seq.as_bytes())?;
    stdout.flush()?;
    Ok(())
}

/// Check POSIX access permissions (`R_OK`, `W_OK`, `X_OK`) directly via kernel `access(2)`.
/// Respects Unix bits, supplementary groups, POSIX ACLs, read-only mounts, and follows symlinks.
#[cfg(unix)]
pub fn path_has_access(path: &Path, read: bool, write: bool, exec: bool) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn access(pathname: *const std::ffi::c_char, mode: std::ffi::c_int) -> std::ffi::c_int;
    }
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut mode: std::ffi::c_int = 0;
    if read {
        mode |= 4; // R_OK
    }
    if write {
        mode |= 2; // W_OK
    }
    if exec {
        mode |= 1; // X_OK
    }
    unsafe { access(cpath.as_ptr(), mode) == 0 }
}

#[cfg(not(unix))]
pub fn path_has_access(path: &Path, _read: bool, write: bool, _exec: bool) -> bool {
    match std::fs::metadata(path) {
        Ok(m) => !write || !m.permissions().readonly(),
        Err(_) => false,
    }
}

/// True if `path` exists, is a directory (following symlinks), and the user can read + traverse it.
pub fn is_dir_accessible(path: &Path) -> bool {
    std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
        && path_has_access(path, true, false, true)
}

/// True if `path` exists, is a directory (following symlinks), and the user can read + write + traverse it.
pub fn is_dir_writable(path: &Path) -> bool {
    std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
        && path_has_access(path, true, true, true)
}

/// Expand leading `~` to user home dir.
pub fn expand_tilde(raw: &str) -> std::path::PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    std::path::PathBuf::from(trimmed)
}

/// Interactive folder picker using `yazi --cwd-file` (navigate anywhere, press `q` to select folder).
pub fn pick_folder_yazi(start_dir: &Path, tools: &AvailableTools) -> Result<Option<String>> {
    if !tools.yazi {
        return pick_folder_fzf(start_dir, tools);
    }
    let cwd_file = user_temp_file("yazi-cwd");
    let _ = std::fs::remove_file(&cwd_file);

    let launch_dir = if start_dir.is_dir() {
        start_dir.to_path_buf()
    } else if let Some(p) = start_dir.parent().filter(|p| p.is_dir()) {
        p.to_path_buf()
    } else {
        dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."))
    };

    let _ = Command::new("yazi")
        .arg(&launch_dir)
        .arg("--cwd-file")
        .arg(&cwd_file)
        .current_dir(&launch_dir)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;

    let chosen = std::fs::read_to_string(&cwd_file)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && Path::new(s).is_dir());
    let _ = std::fs::remove_file(&cwd_file);
    Ok(chosen)
}

/// Interactive fuzzy folder picker using `fd --follow` (or `find -L`) across `$HOME` (including
/// symlinks to sitestores/ords), `start_dir`, and `zoxide` frecent directories if available.
pub fn pick_folder_fzf(start_dir: &Path, tools: &AvailableTools) -> Result<Option<String>> {
    if !tools.fzf {
        anyhow::bail!("`fzf` not found on PATH (load shell-tools SSM)");
    }

    let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    let home_q = home.display().to_string().replace('\'', "'\\''");
    let start_q = if start_dir.is_dir() {
        Some(start_dir.display().to_string().replace('\'', "'\\''"))
    } else {
        None
    };

    let scan_home = if tools.fd {
        format!(
            "fd --type d --follow --no-ignore --max-depth 4 \
             --exclude .git --exclude target --exclude node_modules \
             --exclude .pixi --exclude .cache --exclude .cargo \
             --exclude .local --exclude .mozilla --exclude .vscode-server \
             . '{home_q}' 2>/dev/null"
        )
    } else {
        format!(
            "find -L '{home_q}' -maxdepth 4 -type d \
             -not -path '*/.*' -not -path '*/target/*' -not -path '*/node_modules/*' 2>/dev/null"
        )
    };

    let scan_start = match &start_q {
        Some(sq) if sq != &home_q => {
            if tools.fd {
                format!(
                    "printf '%s\\n' '{sq}'; \
                     fd --type d --follow --no-ignore --max-depth 3 \
                     --exclude .git --exclude target --exclude node_modules --exclude .pixi \
                     . '{sq}' 2>/dev/null;"
                )
            } else {
                format!(
                    "printf '%s\\n' '{sq}'; \
                     find -L '{sq}' -maxdepth 3 -type d -not -path '*/.*' 2>/dev/null;"
                )
            }
        }
        _ => String::new(),
    };

    let script = format!(
        "( \
           if command -v zoxide >/dev/null 2>&1; then zoxide query -l 2>/dev/null; fi; \
           {scan_start} \
           printf '%s\\n' '{home_q}'; \
           {scan_home} \
         ) | sed 's:/*$::' | awk 'NF && !seen[$0]++' \
           | fzf --height=100% --border=rounded \
                 --prompt='Folder > ' \
                 --header='Enter: select folder · Esc: cancel (searching ~, symlinks & recent)'"
    );

    let out = Command::new("bash")
        .arg("-c")
        .arg(&script)
        .current_dir(&home)
        .stdin(Stdio::inherit())
        .stderr(Stdio::inherit())
        .stdout(Stdio::piped())
        .output()?;

    if out.status.success() {
        let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !chosen.is_empty() {
            let full = std::path::PathBuf::from(&chosen);
            if full.is_dir() {
                return Ok(Some(chosen));
            }
        }
    }
    Ok(None)
}

/// List local git branches for a folder.
pub fn list_git_branches(dir: &Path) -> Vec<String> {
    let Ok(out) = Command::new("git")
        .args(["branch", "--format=%(refname:short)"])
        .current_dir(dir)
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Checkout a git branch if different from current.
#[allow(dead_code)]
pub fn checkout_git_branch(dir: &Path, branch: &str) -> Result<()> {
    let status = Command::new("git")
        .args(["checkout", branch])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        anyhow::bail!("git checkout {branch} failed (uncommitted changes?)");
    }
    Ok(())
}

/// Open a file in `bat` (from shell-tools) with full syntax highlighting and paging.
pub fn open_bat_preview(cwd: &Path, file: &str, tools: &AvailableTools) -> Result<()> {
    if tools.bat {
        let _ = Command::new("bat")
            .args(["--paging=always", "--style=numbers,header,grid", file])
            .current_dir(cwd)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()?;
    } else {
        let _ = Command::new("less")
            .args(["-R", file])
            .current_dir(cwd)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()?;
    }
    Ok(())
}

/// Detect whether the enclosing terminal supports Kitty Graphics pixel rendering (WezTerm, Kitty, Ghostty).
pub fn supports_pixel_graphics() -> bool {
    if std::env::var_os("WEZTERM_EXECUTABLE").is_some()
        || std::env::var_os("KITTY_WINDOW_ID").is_some()
        || std::env::var_os("GHOSTTY_RESOURCES_DIR").is_some()
    {
        return true;
    }
    std::env::var("TERM_PROGRAM")
        .map(|v| {
            let l = v.to_ascii_lowercase();
            l.contains("wezterm") || l.contains("kitty") || l.contains("ghostty")
        })
        .unwrap_or(false)
}

/// Open a Markdown file interactively in `lume` (`--pixel -w` in WezTerm/Kitty/Ghostty, else `-w`).
pub fn open_lume_viewer(cwd: &Path, file: &str, tools: &AvailableTools) -> Result<()> {
    if !tools.lume {
        anyhow::bail!("`lume` not found on PATH");
    }
    let mut cmd = Command::new("lume");
    if supports_pixel_graphics() {
        cmd.arg("--pixel");
    }
    let _ = cmd
        .arg("-w")
        .arg(file)
        .current_dir(cwd)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_osc9_safely_for_plain_and_tmux_terminals() {
        let plain = format_osc9_sequence("agent-tui: Done\x1b]0;bad\x07\n", false);
        assert_eq!(plain, "\x1b]9;agent-tui: Done]0:bad\x07");

        let tmux = format_osc9_sequence("Finished build", true);
        assert_eq!(tmux, "\x1bPtmux;\x1b\x1b]9;Finished build\x07\x1b\\");
    }

    #[test]
    fn expands_tilde_paths() {
        let home = expand_tilde("~");
        assert!(!home.as_os_str().is_empty());
        let sub = expand_tilde("~/ss/agent-tui");
        assert!(sub.ends_with("ss/agent-tui"));
        assert_eq!(
            expand_tilde("/tmp/foo"),
            std::path::PathBuf::from("/tmp/foo")
        );
    }
}
