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
    std::env::split_paths(&path_var).any(|d| d.join(name).is_file())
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
        Some(p.strip_prefix(cwd).unwrap_or(p).display().to_string())
    });
    let _ = std::fs::remove_file(&chooser);
    Ok(chosen)
}

/// Open git diff in `delta` (from shell-tools) with side-by-side paging, falling back to `less -R`.
pub fn open_delta_diff(cwd: &Path, file: Option<&str>, tools: &AvailableTools) -> Result<()> {
    let target = file
        .map(|f| format!(" -- '{}'", f.replace('\'', "'\\''")))
        .unwrap_or_default();
    let pager = if tools.delta {
        "delta --paging=always --side-by-side --line-numbers"
    } else {
        "less -R"
    };
    let script = format!("git diff HEAD{target} | {pager}");
    let _ = Command::new("bash")
        .arg("-c")
        .arg(&script)
        .current_dir(cwd)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;
    Ok(())
}

/// Open a file in the user's editor (`$VISUAL`/`$EDITOR`/`nvim`/`micro`/`fresh`).
pub fn open_in_editor(cwd: &Path, file: &str, tools: &AvailableTools) -> Result<()> {
    let editor = tools
        .editor
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("No editor found ($EDITOR, nvim, micro, fresh)"))?;
    let _ = Command::new(editor)
        .arg(file)
        .current_dir(cwd)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;
    Ok(())
}

/// Copy text to the user's local desktop clipboard over SSH/tmux using OSC 52.
pub fn copy_to_clipboard_osc52(text: &str) -> Result<()> {
    let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let seq = if std::env::var("TMUX").is_ok() {
        format!("\x1bPtmux;\x1b\x1b]52;c;{b64}\x07\x1b\\")
    } else {
        format!("\x1b]52;c;{b64}\x07")
    };
    let mut stdout = std::io::stdout();
    stdout.write_all(seq.as_bytes())?;
    stdout.flush()?;
    Ok(())
}

/// Format an OSC 9 terminal desktop notification sequence (sanitized against control chars).
/// Works over SSH in iTerm2, WezTerm, Ghostty, Windows Terminal, and tmux (with passthrough).
pub fn format_osc9_sequence(message: &str, in_tmux: bool) -> String {
    let clean: String = message
        .chars()
        .filter(|c| !c.is_control())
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
    let seq = format_osc9_sequence(message, std::env::var("TMUX").is_ok());
    let mut stdout = std::io::stdout();
    stdout.write_all(seq.as_bytes())?;
    stdout.flush()?;
    Ok(())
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

/// Interactive fuzzy folder picker using `fd --type d | fzf`, anchored at `start_dir` (and `~/ss` if present).
pub fn pick_folder_fzf(start_dir: &Path, tools: &AvailableTools) -> Result<Option<String>> {
    if !tools.fzf {
        anyhow::bail!("`fzf` not found on PATH (load shell-tools SSM)");
    }

    let search_root = if start_dir.is_dir() {
        // If inside ~/ss/<project>, search ~/ss so sibling projects are one keystroke away!
        let home_ss = dirs::home_dir().map(|h| h.join("ss"));
        if let Some(ref ss) = home_ss {
            if ss.is_dir() && (start_dir == ss || start_dir.starts_with(ss)) {
                ss.clone()
            } else {
                start_dir.to_path_buf()
            }
        } else {
            start_dir.to_path_buf()
        }
    } else if let Some(p) = start_dir.parent().filter(|p| p.is_dir()) {
        p.to_path_buf()
    } else {
        dirs::home_dir()
            .map(|h| {
                let ss = h.join("ss");
                if ss.is_dir() {
                    ss
                } else {
                    h
                }
            })
            .unwrap_or_else(|| std::path::PathBuf::from("."))
    };

    let list_cmd = if tools.fd {
        "fd --type d --max-depth 2 --exclude .git --exclude target --exclude node_modules --exclude .pixi"
    } else {
        "find . -maxdepth 2 -type d -not -path '*/.*'"
    };
    let script = format!(
        "(echo '.'; {list_cmd}) | fzf --height=100% --border=rounded --prompt='Folder ({}) > '",
        search_root.display()
    );
    let out = Command::new("bash")
        .arg("-c")
        .arg(&script)
        .current_dir(&search_root)
        .stdin(Stdio::inherit())
        .stderr(Stdio::inherit())
        .stdout(Stdio::piped())
        .output()?;

    if out.status.success() {
        let rel = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !rel.is_empty() {
            let full = if rel == "." {
                search_root
            } else {
                search_root.join(&rel)
            };
            return Ok(Some(
                std::fs::canonicalize(&full)
                    .unwrap_or(full)
                    .display()
                    .to_string(),
            ));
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
pub fn checkout_git_branch(dir: &Path, branch: &str) -> Result<()> {
    let status = Command::new("git")
        .args(["checkout", branch])
        .current_dir(dir)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_osc9_safely_for_plain_and_tmux_terminals() {
        let plain = format_osc9_sequence("agent-tui: Done\x1b]0;bad\x07\n", false);
        assert_eq!(plain, "\x1b]9;agent-tui: Done]0;bad\x07");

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
