use anyhow::{Context, Result};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static CKPT_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct DiffFile {
    pub path: String,
    pub status: String,
    pub staged: bool,
    pub unstaged: bool,
    pub added: usize,
    pub removed: usize,
    pub diff_lines: Vec<String>,
}

impl DiffFile {
    /// Compact badge showing staged/unstaged state: "S", "M", "S+M", "??", etc.
    pub fn state_badge(&self) -> String {
        if self.status == "??" {
            "??".to_string()
        } else if self.staged && self.unstaged {
            "SM".to_string()
        } else if self.staged {
            "S ".to_string()
        } else {
            self.status.clone()
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GitSnapshot {
    pub branch: Option<String>,
    pub is_worktree: bool,
    pub files: Vec<DiffFile>,
    pub total_added: usize,
    pub total_removed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub path: PathBuf,
    pub branch: String,
    pub repo_root: PathBuf,
}

pub fn git_repo_root(dir: &Path) -> Option<PathBuf> {
    let out = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(PathBuf::from(s))
    }
}

/// Returns true if `dir` is inside a linked git worktree (not the main working tree).
pub fn is_git_worktree(dir: &Path) -> bool {
    let git_dir = Command::new("git")
        .args(["rev-parse", "--git-dir"])
        .current_dir(dir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let common_dir = Command::new("git")
        .args(["rev-parse", "--git-common-dir"])
        .current_dir(dir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    match (git_dir, common_dir) {
        (Some(gd), Some(cd)) => {
            let p1 = std::fs::canonicalize(dir.join(&gd)).unwrap_or_else(|_| PathBuf::from(&gd));
            let p2 = std::fs::canonicalize(dir.join(&cd)).unwrap_or_else(|_| PathBuf::from(&cd));
            p1 != p2
        }
        _ => false,
    }
}

fn sanitize_slug(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "session".to_string()
    } else {
        trimmed
    }
}

/// Resolve the primary (main) repository root even when `cwd` is inside a linked worktree.
pub fn git_main_repo_root(cwd: &Path) -> Option<PathBuf> {
    let common = Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(cwd)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(c) = common {
        let p = PathBuf::from(&c);
        if p.file_name().and_then(|n| n.to_str()) == Some(".git") {
            if let Some(parent) = p.parent() {
                return Some(parent.to_path_buf());
            }
        }
    }
    git_repo_root(cwd)
}

fn git_branch_exists(repo_root: &Path, branch: &str) -> bool {
    Command::new("git")
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .current_dir(repo_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Create an isolated git worktree + dedicated branch for a parallel agent session.
/// Worktrees are placed in `<repo_parent>/.agent-worktrees/<repo>-<slug>-<ts>` so they stay
/// on the same filesystem (HPC-friendly, no $HOME quota issues) and never pollute `git status`.
pub fn create_session_worktree(
    repo_dir: &Path,
    base_branch: Option<&str>,
    label: &str,
) -> Result<WorktreeInfo> {
    let repo_root = git_main_repo_root(repo_dir)
        .ok_or_else(|| anyhow::anyhow!("{} is not a git repository", repo_dir.display()))?;
    let canon_root = std::fs::canonicalize(&repo_root).unwrap_or(repo_root);
    let repo_name = canon_root
        .file_name()
        .map(|n| sanitize_slug(&n.to_string_lossy()))
        .unwrap_or_else(|| "repo".to_string());

    let wt_parent = canon_root
        .parent()
        .unwrap_or(&canon_root)
        .join(".agent-worktrees");
    std::fs::create_dir_all(&wt_parent)
        .with_context(|| format!("Failed to create {}", wt_parent.display()))?;

    let slug = sanitize_slug(label);
    let ts = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let pid = std::process::id();

    // Ensure unique branch & directory even if two worktrees are created in the same second
    let mut attempt = 0u32;
    let (branch_name, wt_path) = loop {
        let suffix = if attempt == 0 {
            format!("{slug}-{ts}-{pid}")
        } else {
            format!("{slug}-{ts}-{pid}-{attempt}")
        };
        let b = format!("agent/{suffix}");
        let p = wt_parent.join(format!("{repo_name}-{suffix}"));
        if !p.exists() && !git_branch_exists(&canon_root, &b) {
            break (b, p);
        }
        attempt += 1;
    };

    let mut cmd = Command::new("git");
    cmd.args(["worktree", "add", "-b", &branch_name])
        .arg(&wt_path);
    if let Some(base) = base_branch.filter(|b| !b.trim().is_empty()) {
        cmd.arg(base);
    }
    let out = cmd
        .current_dir(&canon_root)
        .output()
        .context("Failed to execute `git worktree add`")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!("git worktree add failed: {stderr}");
    }

    let canon_wt = std::fs::canonicalize(&wt_path).unwrap_or(wt_path);
    Ok(WorktreeInfo {
        path: canon_wt,
        branch: branch_name,
        repo_root: canon_root,
    })
}

/// List all worktrees for the repository containing `repo_dir`.
pub fn list_worktrees(repo_dir: &Path) -> Vec<WorktreeInfo> {
    let Some(repo_root) = git_repo_root(repo_dir) else {
        return Vec::new();
    };
    let Ok(out) = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&repo_root)
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }

    let mut result = Vec::new();
    let mut cur_path: Option<PathBuf> = None;
    let mut cur_branch = String::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            if let Some(prev) = cur_path.take() {
                result.push(WorktreeInfo {
                    path: prev,
                    branch: std::mem::take(&mut cur_branch),
                    repo_root: repo_root.clone(),
                });
            }
            cur_path = Some(PathBuf::from(p.trim()));
            cur_branch.clear();
        } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
            cur_branch = b.trim().to_string();
        } else if line.trim() == "detached" && cur_branch.is_empty() {
            cur_branch = "(detached)".to_string();
        }
    }
    if let Some(prev) = cur_path {
        result.push(WorktreeInfo {
            path: prev,
            branch: cur_branch,
            repo_root,
        });
    }
    result
}

/// Remove a linked session worktree, prune metadata, and delete its `agent/*` branch.
pub fn remove_session_worktree(repo_root: &Path, wt_path: &Path, force: bool) -> Result<()> {
    let canon_wt = std::fs::canonicalize(wt_path).unwrap_or_else(|_| wt_path.to_path_buf());
    let wt_branch = list_worktrees(repo_root)
        .into_iter()
        .find(|w| std::fs::canonicalize(&w.path).unwrap_or_else(|_| w.path.clone()) == canon_wt)
        .map(|w| w.branch)
        .filter(|b| b.starts_with("agent/"));

    let mut cmd = Command::new("git");
    cmd.args(["worktree", "remove"]);
    if force {
        cmd.arg("--force");
    }
    cmd.arg(wt_path);
    let out = cmd
        .current_dir(repo_root)
        .output()
        .context("Failed to execute `git worktree remove`")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!("git worktree remove failed: {stderr}");
    }
    let _ = Command::new("git")
        .args(["worktree", "prune"])
        .current_dir(repo_root)
        .output();
    if let Some(branch) = wt_branch {
        let del_flag = if force { "-D" } else { "-d" };
        let _ = Command::new("git")
            .args(["branch", del_flag, &branch])
            .current_dir(repo_root)
            .output();
    }
    Ok(())
}

fn git_root_or_cwd(cwd: &Path) -> PathBuf {
    git_repo_root(cwd).unwrap_or_else(|| cwd.to_path_buf())
}

fn git_has_head(root: &Path) -> bool {
    Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Stage a single file (`git add -- <path>`).
pub fn stage_file(cwd: &Path, path: &str) -> Result<()> {
    let root = git_root_or_cwd(cwd);
    let out = Command::new("git")
        .args(["add", "--", path])
        .current_dir(&root)
        .output()
        .context("Failed to execute `git add`")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!("git add failed: {stderr}");
    }
    Ok(())
}

/// Unstage a single file (`git reset HEAD -- <path>`, falling back to `git rm --cached` on unborn HEAD).
pub fn unstage_file(cwd: &Path, path: &str) -> Result<()> {
    let root = git_root_or_cwd(cwd);
    if !git_has_head(&root) {
        let rm_out = Command::new("git")
            .args(["rm", "--cached", "--", path])
            .current_dir(&root)
            .output()
            .context("Failed to execute `git rm --cached`")?;
        if !rm_out.status.success() {
            let stderr = String::from_utf8_lossy(&rm_out.stderr).trim().to_string();
            anyhow::bail!("unstage failed: {stderr}");
        }
        return Ok(());
    }
    let out = Command::new("git")
        .args(["reset", "HEAD", "--", path])
        .current_dir(&root)
        .output()
        .context("Failed to execute `git reset HEAD`")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!("unstage failed: {stderr}");
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct DiffHunk {
    #[allow(dead_code)]
    pub header: String,
    pub patch: String,
}

/// Collect working tree diff (`git diff HEAD`, or `git diff --cached` on unborn HEAD), truncated to `max_bytes`.
pub fn working_tree_diff(cwd: &Path, max_bytes: usize) -> String {
    let root = git_root_or_cwd(cwd);
    let args: [&str; 2] = if git_has_head(&root) {
        ["diff", "HEAD"]
    } else {
        ["diff", "--cached"]
    };
    let Ok(out) = Command::new("git").args(args).current_dir(&root).output() else {
        return String::new();
    };
    if !out.status.success() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    if text.len() <= max_bytes {
        return text.trim_end().to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…(truncated)", text[..end].trim_end())
}

/// Split a single-file unified diff into standalone patches, one per `@@ ... @@` hunk.
pub fn parse_unified_hunks(raw_diff: &str) -> Vec<DiffHunk> {
    let mut file_header: Vec<&str> = Vec::new();
    let mut hunks: Vec<DiffHunk> = Vec::new();
    let mut cur_header: Option<String> = None;
    let mut cur_body: Vec<&str> = Vec::new();

    let flush_hunk = |header_lines: &[&str],
                      cur_header: &mut Option<String>,
                      cur_body: &mut Vec<&str>,
                      hunks: &mut Vec<DiffHunk>| {
        if let Some(hdr) = cur_header.take() {
            let mut patch = String::new();
            for h in header_lines {
                patch.push_str(h);
                patch.push('\n');
            }
            for l in cur_body.drain(..) {
                patch.push_str(l);
                patch.push('\n');
            }
            hunks.push(DiffHunk { header: hdr, patch });
        }
    };

    for line in raw_diff.lines() {
        if line.starts_with("@@") {
            flush_hunk(&file_header, &mut cur_header, &mut cur_body, &mut hunks);
            cur_header = Some(line.to_string());
            cur_body.push(line);
        } else if cur_header.is_some() {
            if line.starts_with("diff --git ") {
                flush_hunk(&file_header, &mut cur_header, &mut cur_body, &mut hunks);
                file_header.clear();
                file_header.push(line);
            } else {
                cur_body.push(line);
            }
        } else {
            file_header.push(line);
        }
    }
    flush_hunk(&file_header, &mut cur_header, &mut cur_body, &mut hunks);
    hunks
}

/// Parse `+start[,count]` from a unified diff `@@ -old +new @@` hunk header.
fn parse_hunk_new_range(header: &str) -> Option<(usize, usize)> {
    let plus_part = header.split_whitespace().find(|t| t.starts_with('+'))?;
    let spec = plus_part.trim_start_matches('+');
    if let Some((s, c)) = spec.split_once(',') {
        let start = s.parse::<usize>().ok()?;
        let count = c.parse::<usize>().ok()?;
        Some((start, count))
    } else {
        let start = spec.parse::<usize>().ok()?;
        Some((start, 1))
    }
}

/// Map the UI's `selected_hunk` (from `git diff HEAD` / `diff_lines`) to an index in
/// `unstaged_hunks` (`git diff -- <path>`). When `file_has_staged` is true, returns `None`
/// if the selected hunk is already staged rather than indexing a different unstaged hunk.
pub fn select_unstaged_hunk_index(
    diff_lines: &[String],
    selected_hunk: usize,
    unstaged_hunks: &[DiffHunk],
    file_has_staged: bool,
) -> Option<usize> {
    if unstaged_hunks.is_empty() {
        return None;
    }
    if !file_has_staged {
        return Some(selected_hunk.min(unstaged_hunks.len() - 1));
    }
    let headers: Vec<&str> = diff_lines
        .iter()
        .map(String::as_str)
        .filter(|l| l.starts_with("@@"))
        .collect();
    let sel_hdr = headers.get(selected_hunk.min(headers.len().saturating_sub(1)))?;
    let (sel_start, sel_count) = parse_hunk_new_range(sel_hdr)?;

    // 1. Exact (start, count) match
    if let Some(pos) = unstaged_hunks
        .iter()
        .position(|h| parse_hunk_new_range(&h.header) == Some((sel_start, sel_count)))
    {
        return Some(pos);
    }

    // 2. Overlapping working-tree range [start, start + count.max(1))
    let sel_end = sel_start.saturating_add(sel_count.max(1));
    unstaged_hunks.iter().position(|h| {
        if let Some((hs, hc)) = parse_hunk_new_range(&h.header) {
            let he = hs.saturating_add(hc.max(1));
            hs < sel_end && sel_start < he
        } else {
            false
        }
    })
}

/// Read unstaged hunks for `path` (`git diff -- <path>`).
pub fn file_unstaged_hunks(cwd: &Path, path: &str) -> Vec<DiffHunk> {
    let root = git_root_or_cwd(cwd);
    let Ok(out) = Command::new("git")
        .args(["diff", "--", path])
        .current_dir(&root)
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_unified_hunks(&String::from_utf8_lossy(&out.stdout))
}

/// Apply a single-hunk unified patch (`cached` = stage into index, `reverse` = revert in working tree).
pub fn apply_hunk_patch(cwd: &Path, patch: &str, cached: bool, reverse: bool) -> Result<()> {
    let root = git_root_or_cwd(cwd);
    let mut cmd = Command::new("git");
    cmd.arg("apply");
    if cached {
        cmd.arg("--cached");
    }
    if reverse {
        cmd.arg("-R");
    }
    cmd.args(["--unidiff-zero", "-"])
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().context("Failed to execute `git apply`")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(patch.as_bytes())
            .context("Failed to write patch to `git apply`")?;
    }
    let out = child
        .wait_with_output()
        .context("Failed while waiting for `git apply`")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!("git apply failed: {stderr}");
    }
    Ok(())
}

/// Stage all changes (`git add -A`).
pub fn stage_all(cwd: &Path) -> Result<()> {
    let root = git_root_or_cwd(cwd);
    let out = Command::new("git")
        .args(["add", "-A"])
        .current_dir(&root)
        .output()
        .context("Failed to execute `git add -A`")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!("git add -A failed: {stderr}");
    }
    Ok(())
}

/// Discard staged and unstaged changes for a single file (or delete if untracked).
pub fn discard_file_changes(cwd: &Path, path: &str, is_untracked: bool) -> Result<()> {
    let root = git_root_or_cwd(cwd);
    if is_untracked {
        let full = root.join(path);
        if let Ok(meta) = std::fs::symlink_metadata(&full) {
            if meta.file_type().is_symlink() || meta.is_file() {
                std::fs::remove_file(&full)
                    .with_context(|| format!("Failed to remove {}", full.display()))?;
            } else if meta.is_dir() {
                std::fs::remove_dir_all(&full)
                    .with_context(|| format!("Failed to remove {}", full.display()))?;
            }
        }
        return Ok(());
    }
    if git_has_head(&root) {
        let out = Command::new("git")
            .args(["checkout", "HEAD", "--", path])
            .current_dir(&root)
            .output()
            .context("Failed to execute `git checkout HEAD --`")?;
        if out.status.success() {
            return Ok(());
        }
    }
    // Newly staged file not present in HEAD: unstage and remove from working tree.
    let rm_out = Command::new("git")
        .args(["rm", "-f", "--", path])
        .current_dir(&root)
        .output()
        .context("Failed to execute `git rm -f --`")?;
    if !rm_out.status.success() {
        let stderr = String::from_utf8_lossy(&rm_out.stderr).trim().to_string();
        anyhow::bail!("discard failed: {stderr}");
    }
    Ok(())
}

/// Commit staged changes with `message`, returning the first line of git's summary output.
pub fn git_commit(cwd: &Path, message: &str) -> Result<String> {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        anyhow::bail!("Commit message cannot be empty");
    }
    let out = Command::new("git")
        .args(["commit", "-m", trimmed])
        .current_dir(cwd)
        .output()
        .context("Failed to execute `git commit`")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        anyhow::bail!("git commit failed: {detail}");
    }
    let summary = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("Committed")
        .trim()
        .to_string();
    Ok(summary)
}

/// Format an inline diff review comment cleanly so it can be inserted into the prompt composer.
pub fn format_diff_review_comment(file: &str, diff_line: Option<&str>, comment: &str) -> String {
    let c = comment.trim();
    match diff_line.map(str::trim).filter(|l| !l.is_empty()) {
        Some(line) => format!("[Review on @{file} | `{line}`]: {c}\n"),
        None => format!("[Review on @{file}]: {c}\n"),
    }
}

fn temp_checkpoint_index_path() -> PathBuf {
    let seq = CKPT_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "agent-tui-ckpt-idx-{}-{nanos}-{seq}",
        std::process::id()
    ))
}

struct TempFileGuard(PathBuf);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Snapshot current working tree + untracked non-ignored files into an isolated git tree object
/// without touching `.git/index`, branches, or git stash.
pub fn create_checkpoint(cwd: &Path) -> Result<String> {
    let root = git_repo_root(cwd).context("Not inside a git repository")?;
    let tmp_idx = temp_checkpoint_index_path();
    let _guard = TempFileGuard(tmp_idx.clone());

    if git_has_head(&root) {
        let rt = Command::new("git")
            .args(["read-tree", "HEAD"])
            .env("GIT_INDEX_FILE", &tmp_idx)
            .current_dir(&root)
            .output()
            .context("Failed to execute `git read-tree HEAD`")?;
        if !rt.status.success() {
            let stderr = String::from_utf8_lossy(&rt.stderr).trim().to_string();
            anyhow::bail!("git read-tree HEAD failed: {stderr}");
        }
    }

    let add = Command::new("git")
        .args(["add", "-A"])
        .env("GIT_INDEX_FILE", &tmp_idx)
        .current_dir(&root)
        .output()
        .context("Failed to execute `git add -A` for checkpoint")?;
    if !add.status.success() {
        let stderr = String::from_utf8_lossy(&add.stderr).trim().to_string();
        anyhow::bail!("git add -A failed: {stderr}");
    }

    let wt = Command::new("git")
        .args(["write-tree"])
        .env("GIT_INDEX_FILE", &tmp_idx)
        .current_dir(&root)
        .output()
        .context("Failed to execute `git write-tree`")?;
    if !wt.status.success() {
        let stderr = String::from_utf8_lossy(&wt.stderr).trim().to_string();
        anyhow::bail!("git write-tree failed: {stderr}");
    }
    let tree_oid = String::from_utf8_lossy(&wt.stdout).trim().to_string();
    if tree_oid.is_empty() {
        anyhow::bail!("git write-tree returned empty tree OID");
    }
    Ok(tree_oid)
}

/// Restore non-ignored working-tree files to the exact snapshot stored in `tree_oid`.
/// Never touches `.git/` or gitignored build directories (`target/`, `dist/`).
pub fn restore_checkpoint(cwd: &Path, tree_oid: &str) -> Result<()> {
    let root = git_repo_root(cwd).context("Not inside a git repository")?;
    let tree_out = Command::new("git")
        .args(["ls-tree", "-r", "--name-only", "-z", tree_oid])
        .current_dir(&root)
        .output()
        .context("Failed to execute `git ls-tree`")?;
    if !tree_out.status.success() {
        let stderr = String::from_utf8_lossy(&tree_out.stderr).trim().to_string();
        anyhow::bail!("git ls-tree failed: {stderr}");
    }
    let mut keep_paths: HashSet<String> = HashSet::new();
    for entry in tree_out.stdout.split(|&b| b == 0) {
        if !entry.is_empty() {
            keep_paths.insert(String::from_utf8_lossy(entry).into_owned());
        }
    }

    let cur_out = Command::new("git")
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .current_dir(&root)
        .output()
        .context("Failed to execute `git ls-files`")?;
    if !cur_out.status.success() {
        let stderr = String::from_utf8_lossy(&cur_out.stderr).trim().to_string();
        anyhow::bail!("git ls-files failed: {stderr}");
    }
    for entry in cur_out.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let rel = String::from_utf8_lossy(entry);
        if !keep_paths.contains(rel.as_ref()) {
            let full = root.join(rel.as_ref());
            if let Ok(meta) = std::fs::symlink_metadata(&full) {
                if meta.file_type().is_symlink() || meta.is_file() {
                    let _ = std::fs::remove_file(&full);
                }
            }
        }
    }

    let tmp_idx = temp_checkpoint_index_path();
    let _guard = TempFileGuard(tmp_idx.clone());
    let rt = Command::new("git")
        .args(["read-tree", tree_oid])
        .env("GIT_INDEX_FILE", &tmp_idx)
        .current_dir(&root)
        .output()
        .context("Failed to execute `git read-tree`")?;
    if !rt.status.success() {
        let stderr = String::from_utf8_lossy(&rt.stderr).trim().to_string();
        anyhow::bail!("git read-tree failed: {stderr}");
    }
    if !keep_paths.is_empty() {
        let co = Command::new("git")
            .args(["checkout-index", "-a", "-f"])
            .env("GIT_INDEX_FILE", &tmp_idx)
            .current_dir(&root)
            .output()
            .context("Failed to execute `git checkout-index`")?;
        if !co.status.success() {
            let stderr = String::from_utf8_lossy(&co.stderr).trim().to_string();
            anyhow::bail!("git checkout-index failed: {stderr}");
        }
    }
    Ok(())
}

pub fn collect_git_snapshot(cwd: &Path) -> GitSnapshot {
    let Some(root) = git_repo_root(cwd) else {
        return GitSnapshot::default();
    };
    let branch = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(&root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            // Brand-new repo with unborn HEAD
            Command::new("git")
                .args(["symbolic-ref", "--short", "HEAD"])
                .current_dir(&root)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        });

    let is_worktree = is_git_worktree(&root);

    // Use `-z` (NUL-delimited, unquoted) so spaces, quotes, non-ASCII, and renames parse cleanly.
    let status_bytes = Command::new("git")
        .args(["status", "--porcelain=v1", "-z", "-uall"])
        .current_dir(&root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout)
        .unwrap_or_default();

    let mut files = Vec::new();
    let mut total_added = 0usize;
    let mut total_removed = 0usize;

    let mut entries = status_bytes.split(|&b| b == 0).peekable();
    while let Some(raw) = entries.next() {
        if files.len() >= 60 {
            break;
        }
        if raw.len() < 4 {
            continue;
        }
        let x_ch = raw[0] as char;
        let y_ch = raw[1] as char;
        // For renames/copies (`R`/`C`), git emits a second NUL-terminated orig_path entry.
        if matches!(x_ch, 'R' | 'C') || matches!(y_ch, 'R' | 'C') {
            let _orig = entries.next();
        }
        let path = String::from_utf8_lossy(&raw[3..]).into_owned();
        if path.is_empty() {
            continue;
        }
        let xy = format!("{x_ch}{y_ch}");
        let is_unmerged = matches!(xy.as_str(), "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU");
        let staged = !is_unmerged && x_ch != ' ' && x_ch != '?';
        let unstaged = is_unmerged || y_ch != ' ' || xy == "??";
        let code = xy.trim().to_string();

        let raw_diff = if code == "??" {
            // Untracked file: bounded read so large logs/binaries never OOM.
            let full = root.join(&path);
            let mut buf = Vec::new();
            let read_ok = std::fs::File::open(&full)
                .and_then(|f| std::io::Read::take(f, 64 * 1024).read_to_end(&mut buf))
                .is_ok();
            if read_ok && !buf.iter().take(4096).any(|&b| b == 0) {
                let c = String::from_utf8_lossy(&buf);
                let mut out = vec![format!("+++ b/{path}")];
                for l in c.lines().take(120) {
                    out.push(format!("+{l}"));
                }
                out
            } else {
                vec![format!("(new file: {path})")]
            }
        } else {
            let out = Command::new("git")
                .args(["diff", "HEAD", "--", &path])
                .current_dir(&root)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            let chosen = if out.is_empty() {
                Command::new("git")
                    .args(["diff", "--cached", "--", &path])
                    .current_dir(&root)
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                    .unwrap_or_default()
            } else {
                out
            };
            chosen.lines().map(|s| s.to_string()).collect()
        };

        let mut added = 0usize;
        let mut removed = 0usize;
        for dl in &raw_diff {
            if dl.starts_with('+') && !dl.starts_with("+++") {
                added += 1;
            } else if dl.starts_with('-') && !dl.starts_with("---") {
                removed += 1;
            }
        }
        total_added += added;
        total_removed += removed;
        let diff_text: Vec<String> = raw_diff.into_iter().take(4000).collect();

        files.push(DiffFile {
            path,
            status: if code.is_empty() {
                "M".to_string()
            } else {
                code
            },
            staged,
            unstaged,
            added,
            removed,
            diff_lines: diff_text,
        });
    }

    GitSnapshot {
        branch,
        is_worktree,
        files,
        total_added,
        total_removed,
    }
}

/// Fast, bounded workspace file list for `@file` mentions and the Files inspector tab.
/// Reuses `rg --files` (from `shell-tools`) first, then `git ls-files`, then a bounded Rust walk.
pub fn scan_workspace_files(cwd: &Path, limit: usize) -> Vec<String> {
    if let Ok(out) = Command::new("rg")
        .args([
            "--files",
            "--hidden",
            "--glob",
            "!.git",
            "--glob",
            "!target",
            "--glob",
            "!dist",
            "--glob",
            "!node_modules",
        ])
        .current_dir(cwd)
        .output()
    {
        if out.status.success() {
            let mut files: Vec<String> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(limit)
                .map(|s| s.to_string())
                .collect();
            if !files.is_empty() {
                files.sort();
                return files;
            }
        }
    }

    // Fallback: `git ls-files` if inside a git repo
    if let Ok(out) = Command::new("git")
        .args(["ls-files", "--cached", "--others", "--exclude-standard"])
        .current_dir(cwd)
        .output()
    {
        if out.status.success() {
            let files: Vec<String> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(limit)
                .map(|s| s.to_string())
                .collect();
            if !files.is_empty() {
                return files;
            }
        }
    }

    // Fallback: shallow walk skipping heavy dirs
    let mut out = Vec::new();
    walk_dir(cwd, cwd, 0, 4, limit, &mut out);
    out.sort();
    out
}

fn walk_dir(
    root: &Path,
    dir: &Path,
    depth: usize,
    max_depth: usize,
    limit: usize,
    out: &mut Vec<String>,
) {
    if depth > max_depth || out.len() >= limit {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= limit {
            break;
        }
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if matches!(
            name_s.as_ref(),
            ".git" | "target" | "node_modules" | ".pixi" | "__pycache__" | ".venv"
        ) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            walk_dir(root, &path, depth + 1, max_depth, limit, out);
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.display().to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_repo(tag: &str, with_initial_commit: bool) -> (PathBuf, PathBuf) {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let sandbox = std::env::temp_dir().join(format!(
            "agent-tui-git-test-{}-{}-{}",
            std::process::id(),
            tag,
            seq
        ));
        let repo = sandbox.join("repo");
        fs::create_dir_all(&repo).unwrap();

        let run = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test User"]);
        if with_initial_commit {
            fs::write(repo.join("hello.txt"), "line 1\nline 2\n").unwrap();
            run(&["add", "hello.txt"]);
            run(&["commit", "-m", "initial commit"]);
        }
        (sandbox, repo)
    }

    #[test]
    fn worktree_lifecycle_isolates_parallel_sessions_without_polluting_main_repo() {
        let (sandbox, repo) = temp_repo("wt", true);
        assert!(git_repo_root(&repo).is_some());
        assert!(!is_git_worktree(&repo));

        // Create two parallel worktrees from main
        let wt1 = create_session_worktree(&repo, Some("main"), "agent-1").expect("wt1");
        let wt2 = create_session_worktree(&repo, Some("main"), "agent-2").expect("wt2");
        assert_ne!(wt1.path, wt2.path);
        assert_ne!(wt1.branch, wt2.branch);
        assert!(wt1.branch.starts_with("agent/"));
        assert!(is_git_worktree(&wt1.path));
        assert!(is_git_worktree(&wt2.path));

        // Edit file in wt1 only — main repo & wt2 must remain clean and unchanged!
        fs::write(wt1.path.join("hello.txt"), "modified in wt1\n").unwrap();
        let main_snap = collect_git_snapshot(&repo);
        assert!(!main_snap.is_worktree);
        assert!(
            main_snap.files.is_empty(),
            "main repo should not be polluted by worktrees"
        );

        let wt1_snap = collect_git_snapshot(&wt1.path);
        assert!(wt1_snap.is_worktree);
        assert_eq!(wt1_snap.files.len(), 1);
        assert_eq!(wt1_snap.files[0].path, "hello.txt");

        let wt2_snap = collect_git_snapshot(&wt2.path);
        assert!(wt2_snap.is_worktree);
        assert!(wt2_snap.files.is_empty());

        // List worktrees includes main + wt1 + wt2
        let all = list_worktrees(&repo);
        assert_eq!(all.len(), 3);

        // Clean worktree wt2 removes without force; dirty wt1 requires force
        remove_session_worktree(&repo, &wt2.path, false).expect("remove clean wt2");
        assert!(!wt2.path.exists());
        assert!(remove_session_worktree(&repo, &wt1.path, false).is_err());
        remove_session_worktree(&repo, &wt1.path, true).expect("force remove dirty wt1");
        assert!(!wt1.path.exists());
        assert_eq!(list_worktrees(&repo).len(), 1);

        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn stage_unstage_discard_and_commit_flow() {
        let (sandbox, repo) = temp_repo("diff-actions", true);

        // Modify tracked file + create untracked file
        fs::write(repo.join("hello.txt"), "line 1\nline 2 changed\nline 3\n").unwrap();
        fs::write(repo.join("new.txt"), "brand new\n").unwrap();

        let snap = collect_git_snapshot(&repo);
        assert_eq!(snap.files.len(), 2);
        let hello = snap.files.iter().find(|f| f.path == "hello.txt").unwrap();
        assert!(!hello.staged && hello.unstaged);
        assert_eq!(hello.state_badge(), "M");
        let newf = snap.files.iter().find(|f| f.path == "new.txt").unwrap();
        assert!(!newf.staged && newf.unstaged);
        assert_eq!(newf.state_badge(), "??");

        // Stage hello.txt -> staged only
        stage_file(&repo, "hello.txt").unwrap();
        let snap2 = collect_git_snapshot(&repo);
        let hello2 = snap2.files.iter().find(|f| f.path == "hello.txt").unwrap();
        assert!(hello2.staged && !hello2.unstaged);
        assert_eq!(hello2.state_badge(), "S ");

        // Further edit hello.txt -> both staged & unstaged ("SM")
        fs::write(
            repo.join("hello.txt"),
            "line 1\nline 2 changed\nline 3\nline 4\n",
        )
        .unwrap();
        let snap3 = collect_git_snapshot(&repo);
        let hello3 = snap3.files.iter().find(|f| f.path == "hello.txt").unwrap();
        assert!(hello3.staged && hello3.unstaged);
        assert_eq!(hello3.state_badge(), "SM");

        // Unstage hello.txt
        unstage_file(&repo, "hello.txt").unwrap();
        let snap4 = collect_git_snapshot(&repo);
        let hello4 = snap4.files.iter().find(|f| f.path == "hello.txt").unwrap();
        assert!(!hello4.staged && hello4.unstaged);

        // Discard untracked new.txt
        discard_file_changes(&repo, "new.txt", true).unwrap();
        assert!(!repo.join("new.txt").exists());

        // Empty commit message rejected; nothing staged rejected
        assert!(git_commit(&repo, "   ").is_err());
        assert!(git_commit(&repo, "should fail nothing staged").is_err());

        // Stage all & commit
        stage_all(&repo).unwrap();
        let summary = git_commit(&repo, "feat: update hello").unwrap();
        assert!(summary.contains("feat: update hello"));
        assert!(collect_git_snapshot(&repo).files.is_empty());

        // Modify and discard tracked file
        fs::write(repo.join("hello.txt"), "oops\n").unwrap();
        discard_file_changes(&repo, "hello.txt", false).unwrap();
        assert!(collect_git_snapshot(&repo).files.is_empty());

        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn unstage_works_on_unborn_head_and_formats_review_comments() {
        let (sandbox, repo) = temp_repo("unborn", false);
        fs::write(repo.join("first.rs"), "fn main() {}\n").unwrap();
        stage_file(&repo, "first.rs").unwrap();
        unstage_file(&repo, "first.rs").unwrap();

        let with_line =
            format_diff_review_comment("src/app.rs", Some("+let x = 2;"), "avoid magic number");
        assert_eq!(
            with_line,
            "[Review on @src/app.rs | `+let x = 2;`]: avoid magic number\n"
        );
        let without_line = format_diff_review_comment("src/app.rs", None, "looks good");
        assert_eq!(without_line, "[Review on @src/app.rs]: looks good\n");

        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn checkpoint_create_and_restore_preserves_index_and_reverts_files() {
        let (sandbox, repo) = temp_repo("ckpt", true);
        // Edit tracked file and create a pre-existing untracked file
        fs::write(repo.join("hello.txt"), "checkpoint tracked state\n").unwrap();
        fs::write(repo.join("keep_untracked.txt"), "keep me\n").unwrap();

        let tree_oid = create_checkpoint(&repo).expect("checkpoint tree created");
        assert!(!tree_oid.is_empty());

        // Real git index must remain clean (no staged changes leaked from checkpoint!)
        let idx_diff = Command::new("git")
            .args(["diff", "--cached", "--name-only"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&idx_diff.stdout).trim().is_empty(),
            "checkpoint must not pollute .git/index"
        );

        // Mutate tracked file, remove keep_untracked, and add a post-checkpoint file
        fs::write(repo.join("hello.txt"), "bad post-turn edit\n").unwrap();
        fs::remove_file(repo.join("keep_untracked.txt")).unwrap();
        fs::write(repo.join("post_turn.txt"), "should vanish\n").unwrap();

        restore_checkpoint(&repo, &tree_oid).expect("restore checkpoint");
        assert_eq!(
            fs::read_to_string(repo.join("hello.txt")).unwrap(),
            "checkpoint tracked state\n"
        );
        assert_eq!(
            fs::read_to_string(repo.join("keep_untracked.txt")).unwrap(),
            "keep me\n"
        );
        assert!(!repo.join("post_turn.txt").exists());

        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn parse_and_apply_hunk_patch_stages_and_discards_single_hunk() {
        let (sandbox, repo) = temp_repo("hunk-apply", true);
        let initial: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        fs::write(repo.join("multi.txt"), &initial).unwrap();
        stage_file(&repo, "multi.txt").unwrap();
        git_commit(&repo, "add multi").unwrap();

        // Create 2 distinct hunks (line 2 and line 28)
        let mut lines: Vec<String> = (1..=30).map(|i| format!("line {i}")).collect();
        lines[1] = "line 2 hunk-one".to_string();
        lines[27] = "line 28 hunk-two".to_string();
        fs::write(repo.join("multi.txt"), format!("{}\n", lines.join("\n"))).unwrap();

        let hunks = file_unstaged_hunks(&repo, "multi.txt");
        assert_eq!(hunks.len(), 2, "expected 2 separate hunks");

        // Stage only hunk 1
        apply_hunk_patch(&repo, &hunks[0].patch, true, false).expect("stage hunk 1");
        let cached = Command::new("git")
            .args(["diff", "--cached", "--", "multi.txt"])
            .current_dir(&repo)
            .output()
            .unwrap();
        let cached_str = String::from_utf8_lossy(&cached.stdout);
        assert!(cached_str.contains("hunk-one"));
        assert!(!cached_str.contains("hunk-two"));

        // Discard remaining unstaged hunk 2
        let remaining = file_unstaged_hunks(&repo, "multi.txt");
        assert_eq!(remaining.len(), 1);
        apply_hunk_patch(&repo, &remaining[0].patch, false, true).expect("discard hunk 2");

        let final_content = fs::read_to_string(repo.join("multi.txt")).unwrap();
        assert!(final_content.contains("line 2 hunk-one"));
        assert!(!final_content.contains("hunk-two"));
        assert!(final_content.contains("line 28\n"));

        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn select_unstaged_hunk_index_handles_partially_staged_files() {
        let diff_lines = vec![
            "@@ -1,3 +1,3 @@".to_string(),
            "-a".to_string(),
            "+a1".to_string(),
            "@@ -10,3 +10,3 @@".to_string(),
            "-b".to_string(),
            "+b1".to_string(),
            "@@ -20,3 +20,3 @@".to_string(),
            "-c".to_string(),
            "+c1".to_string(),
        ];
        let unstaged = vec![
            DiffHunk {
                header: "@@ -1,3 +1,3 @@".into(),
                patch: String::new(),
            },
            DiffHunk {
                header: "@@ -20,3 +20,3 @@".into(),
                patch: String::new(),
            },
        ];

        assert_eq!(
            select_unstaged_hunk_index(&diff_lines, 0, &unstaged, true),
            Some(0)
        );
        // Hunk 1 (line 10) is already staged: must return None, not Some(1)!
        assert_eq!(
            select_unstaged_hunk_index(&diff_lines, 1, &unstaged, true),
            None
        );
        // Hunk 2 (line 20) maps to unstaged[1]
        assert_eq!(
            select_unstaged_hunk_index(&diff_lines, 2, &unstaged, true),
            Some(1)
        );
    }

    #[test]
    fn collect_git_snapshot_counts_and_keeps_hunks_past_200_lines() {
        let (sandbox, repo) = temp_repo("large-diff", true);
        let initial: String = (1..=260).map(|i| format!("line {i}\n")).collect();
        fs::write(repo.join("big.txt"), &initial).unwrap();
        stage_file(&repo, "big.txt").unwrap();
        git_commit(&repo, "add big.txt").unwrap();

        let modified: String = (1..=260)
            .map(|i| {
                if i == 250 {
                    "line 250 modified\n".to_string()
                } else {
                    format!("line {i} changed\n")
                }
            })
            .collect();
        fs::write(repo.join("big.txt"), &modified).unwrap();

        let snap = collect_git_snapshot(&repo);
        let big = snap.files.iter().find(|f| f.path == "big.txt").unwrap();
        assert_eq!(big.added, 260);
        assert_eq!(big.removed, 260);
        assert!(big.diff_lines.len() > 200);
        assert!(big
            .diff_lines
            .iter()
            .any(|l| l.contains("line 250 modified")));

        let _ = fs::remove_dir_all(&sandbox);
    }
}
