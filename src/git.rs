use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, bail, Context, Result};

use crate::diff::{compute_diff, ComputedDiff};

const MAX_DIFF_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitFileStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    Conflicted,
    Untracked,
}

impl GitFileStatus {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Copied => "C",
            Self::Conflicted => "U",
            Self::Untracked => "?",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    pub old_path: Option<String>,
    pub status: GitFileStatus,
    pub staged: bool,
}

#[derive(Debug, Clone, Default)]
pub struct GitStatus {
    pub is_repo: bool,
    pub branch: String,
    pub head_hash: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub staged: Vec<ChangedFile>,
    pub unstaged: Vec<ChangedFile>,
    pub file_map: HashMap<String, GitFileStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    pub hash: String,
    pub short_hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub relative_date: String,
    pub date: String,
    pub subject: String,
    pub body: String,
    pub refs: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitFileChange {
    pub status: GitFileStatus,
    pub path: String,
    pub old_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoMode {
    Soft,
    Mixed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoRecord {
    pub undone_hash: String,
    pub parent_hash: Option<String>,
    pub subject: String,
    pub mode: UndoMode,
}

fn git_command() -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new("git");
    // Each run of git would flash a console window on Windows.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[derive(Debug, Clone)]
pub struct GitRepo {
    pub root: PathBuf,
}

impl GitRepo {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn discover(path: &Path) -> Self {
        if let Ok(out) = git_command()
            .arg("-C")
            .arg(path)
            .args(["rev-parse", "--show-toplevel"])
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return Self {
                        root: PathBuf::from(s),
                    };
                }
            }
        }
        Self {
            root: path.to_path_buf(),
        }
    }

    fn run_git(&self, args: &[&str]) -> Result<Vec<u8>> {
        let out = git_command()
            .arg("-C")
            .arg(&self.root)
            // Keep `git status` from touching the index: the file watcher would
            // see that as a change and refresh forever.
            .arg("--no-optional-locks")
            .arg("-c")
            .arg("color.ui=false")
            .args(args)
            .output()
            .with_context(|| format!("failed to execute git {:?}", args))?;

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let msg = if !stderr.is_empty() { stderr } else { stdout };
            bail!("git {:?} failed: {}", args, msg);
        }
        Ok(out.stdout)
    }

    fn run_git_lossy(&self, args: &[&str]) -> Result<String> {
        let bytes = self.run_git(args)?;
        Ok(String::from_utf8_lossy(&bytes).to_string())
    }

    pub fn is_git_repo(&self) -> bool {
        git_command()
            .arg("-C")
            .arg(&self.root)
            .args(["rev-parse", "--is-inside-work-tree"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    pub fn status(&self) -> Result<GitStatus> {
        if !self.is_git_repo() {
            return Ok(GitStatus::default());
        }

        let head_hash = self
            .run_git_lossy(&["rev-parse", "--verify", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let raw = self.run_git(&["status", "--porcelain=v1", "-z", "-b", "-uall"])?;
        let mut status = parse_porcelain_z(&raw);
        status.is_repo = true;
        status.head_hash = head_hash;
        Ok(status)
    }

    pub fn commits(&self, limit: usize) -> Result<Vec<CommitInfo>> {
        if !self.is_git_repo() {
            return Ok(Vec::new());
        }
        let has_head = self.run_git(&["rev-parse", "--verify", "HEAD"]).is_ok();
        if !has_head {
            return Ok(Vec::new());
        }

        let limit_str = limit.to_string();
        let raw = self.run_git(&[
            "log",
            "-n",
            &limit_str,
            "-z",
            "--date=short",
            "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ar%x1f%ad%x1f%s%x1f%b%x1f%D",
        ])?;

        let mut commits = Vec::new();
        for rec in raw.split(|&b| b == 0) {
            if rec.is_empty() {
                continue;
            }
            let text = String::from_utf8_lossy(rec);
            let fields: Vec<&str> = text.split('\x1f').collect();
            if fields.len() < 9 {
                continue;
            }
            let parents = fields[2]
                .split_whitespace()
                .map(|s| s.to_string())
                .collect();
            commits.push(CommitInfo {
                hash: fields[0].to_string(),
                short_hash: fields[1].to_string(),
                parents,
                author: fields[3].to_string(),
                relative_date: fields[4].to_string(),
                date: fields[5].to_string(),
                subject: fields[6].to_string(),
                body: fields[7].trim().to_string(),
                refs: fields[8].trim().to_string(),
            });
        }
        Ok(commits)
    }

    pub fn commit_files(&self, hash: &str) -> Result<Vec<CommitFileChange>> {
        let raw = self.run_git(&[
            "diff-tree",
            "--no-commit-id",
            "--name-status",
            "-r",
            "-z",
            "--root",
            "-M",
            hash,
        ])?;

        let tokens: Vec<String> = raw
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).to_string())
            .collect();

        let mut changes = Vec::new();
        let mut i = 0;
        while i < tokens.len() {
            let code = &tokens[i];
            let first = code.chars().next().unwrap_or('M');
            match first {
                'R' | 'C' => {
                    if i + 2 >= tokens.len() {
                        break;
                    }
                    let old_path = tokens[i + 1].clone();
                    let new_path = tokens[i + 2].clone();
                    let status = if first == 'R' {
                        GitFileStatus::Renamed
                    } else {
                        GitFileStatus::Copied
                    };
                    changes.push(CommitFileChange {
                        status,
                        path: new_path,
                        old_path: Some(old_path),
                    });
                    i += 3;
                }
                _ => {
                    if i + 1 >= tokens.len() {
                        break;
                    }
                    let path = tokens[i + 1].clone();
                    let status = match first {
                        'A' => GitFileStatus::Added,
                        'D' => GitFileStatus::Deleted,
                        'M' | 'T' => GitFileStatus::Modified,
                        'U' => GitFileStatus::Conflicted,
                        _ => GitFileStatus::Modified,
                    };
                    changes.push(CommitFileChange {
                        status,
                        path,
                        old_path: None,
                    });
                    i += 2;
                }
            }
        }

        Ok(changes)
    }

    pub fn stage_file(&self, path: &str) -> Result<()> {
        self.run_git(&["add", "-A", "--", path])?;
        Ok(())
    }

    pub fn stage_all(&self) -> Result<()> {
        self.run_git(&["add", "-A"])?;
        Ok(())
    }

    pub fn unstage_file(&self, path: &str) -> Result<()> {
        let has_head = self.run_git(&["rev-parse", "--verify", "HEAD"]).is_ok();
        if has_head {
            self.run_git(&["reset", "-q", "HEAD", "--", path])?;
        } else {
            self.run_git(&["rm", "--cached", "-q", "--", path])?;
        }
        Ok(())
    }

    pub fn unstage_all(&self) -> Result<()> {
        let has_head = self.run_git(&["rev-parse", "--verify", "HEAD"]).is_ok();
        if has_head {
            self.run_git(&["reset", "-q", "HEAD"])?;
        } else {
            self.run_git(&["rm", "-r", "--cached", "-q", "."])?;
        }
        Ok(())
    }

    pub fn discard_file(&self, path: &str, status: GitFileStatus) -> Result<()> {
        if status == GitFileStatus::Untracked {
            let full = self.root.join(path);
            if full.is_dir() {
                fs::remove_dir_all(&full)
                    .with_context(|| format!("failed to remove untracked dir {}", path))?;
            } else if full.exists() {
                fs::remove_file(&full)
                    .with_context(|| format!("failed to remove untracked file {}", path))?;
            }
        } else {
            self.run_git(&["checkout", "--", path])?;
        }
        Ok(())
    }

    pub fn commit(&self, message: &str, amend: bool) -> Result<String> {
        let msg = message.trim();
        if msg.is_empty() && !amend {
            bail!("Commit message cannot be empty");
        }

        let mut args = vec!["commit"];
        if amend {
            args.push("--amend");
            if msg.is_empty() {
                args.push("--no-edit");
            } else {
                args.push("-m");
                args.push(msg);
            }
        } else {
            args.push("-m");
            args.push(msg);
        }

        let out = self.run_git_lossy(&args)?;
        Ok(out.trim().to_string())
    }

    /// Undoes HEAD by resetting to HEAD~1 (or clearing unborn HEAD if root commit),
    /// recording the undone commit in `redo_stack`.
    pub fn undo_last_commit(
        &self,
        mode: UndoMode,
        redo_stack: &mut Vec<UndoRecord>,
    ) -> Result<String> {
        let head_hash = self
            .run_git_lossy(&["rev-parse", "--verify", "HEAD"])
            .map_err(|_| anyhow!("No commit at HEAD to undo"))?
            .trim()
            .to_string();

        let subject = self
            .run_git_lossy(&["log", "-1", "--format=%s", "HEAD"])
            .unwrap_or_default()
            .trim()
            .to_string();

        let parent_hash = self
            .run_git_lossy(&["rev-parse", "--verify", "HEAD~1"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        match (&parent_hash, mode) {
            (Some(_), UndoMode::Soft) => {
                self.run_git(&["reset", "--soft", "HEAD~1"])?;
            }
            (Some(_), UndoMode::Mixed) => {
                self.run_git(&["reset", "--mixed", "HEAD~1"])?;
            }
            (None, UndoMode::Soft) => {
                self.run_git(&["update-ref", "-d", "HEAD"])?;
            }
            (None, UndoMode::Mixed) => {
                self.run_git(&["update-ref", "-d", "HEAD"])?;
                let _ = self.run_git(&["rm", "-r", "--cached", "-q", "."]);
            }
        }

        redo_stack.push(UndoRecord {
            undone_hash: head_hash.clone(),
            parent_hash,
            subject: subject.clone(),
            mode,
        });

        let mode_label = match mode {
            UndoMode::Soft => "soft reset (changes kept staged)",
            UndoMode::Mixed => "mixed reset (changes unstaged)",
        };
        Ok(format!(
            "Undid commit {} ({}): {}",
            &head_hash[..head_hash.len().min(7)],
            subject,
            mode_label
        ))
    }

    /// Redoes the most recently undone commit from `redo_stack`.
    pub fn redo_last_undone(&self, redo_stack: &mut Vec<UndoRecord>) -> Result<String> {
        let record = redo_stack
            .pop()
            .ok_or_else(|| anyhow!("Nothing to redo"))?;

        let current_head = self
            .run_git_lossy(&["rev-parse", "--verify", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        if current_head == record.parent_hash {
            // HEAD is still right at the parent commit where we undid from.
            // `git reset --mixed <undone_hash>` moves HEAD and index back to the commit
            // while preserving any newer worktree edits safely.
            self.run_git(&["reset", "--mixed", &record.undone_hash])?;
            Ok(format!(
                "Redid commit {} ({})",
                &record.undone_hash[..record.undone_hash.len().min(7)],
                record.subject
            ))
        } else {
            // Another commit was created after undoing; re-apply via cherry-pick.
            if let Err(err) = self.run_git(&["cherry-pick", &record.undone_hash]) {
                let _ = self.run_git(&["cherry-pick", "--abort"]);
                redo_stack.push(record);
                return Err(anyhow!("Redo cherry-pick failed (aborted): {}", err));
            }
            Ok(format!(
                "Redid commit via cherry-pick ({})",
                record.subject
            ))
        }
    }

    /// Creates a new inverse commit (safe for pushed history).
    pub fn revert_commit(&self, hash: &str) -> Result<String> {
        let parents_out = self.run_git_lossy(&["rev-list", "--parents", "-n", "1", hash])?;
        let parent_count = parents_out.split_whitespace().count().saturating_sub(1);

        let res = if parent_count > 1 {
            self.run_git_lossy(&["revert", "--no-edit", "-m", "1", hash])
        } else {
            self.run_git_lossy(&["revert", "--no-edit", hash])
        };

        match res {
            Ok(_) => Ok(format!(
                "Reverted commit {}",
                &hash[..hash.len().min(7)]
            )),
            Err(err) => {
                let _ = self.run_git(&["revert", "--abort"]);
                Err(anyhow!("Revert failed (aborted): {}", err))
            }
        }
    }

    fn read_git_object(&self, rev_spec: &str) -> Option<String> {
        let bytes = self.run_git(&["show", rev_spec]).ok()?;
        if bytes.len() > MAX_DIFF_BYTES || bytes.contains(&0) {
            return None;
        }
        Some(String::from_utf8_lossy(&bytes).to_string())
    }

    fn read_git_object_checked(&self, rev_spec: &str) -> (Option<String>, bool) {
        match self.run_git(&["show", rev_spec]) {
            Ok(bytes) => {
                if bytes.len() > MAX_DIFF_BYTES || bytes.contains(&0) {
                    (None, true)
                } else {
                    (Some(String::from_utf8_lossy(&bytes).to_string()), false)
                }
            }
            Err(_) => (Some(String::new()), false),
        }
    }

    pub fn diff_unstaged(&self, path: &str, old_path: Option<&str>) -> ComputedDiff {
        let index_spec = format!(":{}", old_path.unwrap_or(path));
        let (old_opt, old_bin) = self.read_git_object_checked(&index_spec);

        let worktree_path = self.root.join(path);
        let (new_opt, new_bin) = match fs::read(&worktree_path) {
            Ok(bytes) => {
                if bytes.len() > MAX_DIFF_BYTES || bytes.contains(&0) {
                    (None, true)
                } else {
                    (Some(String::from_utf8_lossy(&bytes).to_string()), false)
                }
            }
            Err(_) => (Some(String::new()), false),
        };

        if old_bin || new_bin {
            return ComputedDiff::binary(path, "Working Tree (Unstaged)");
        }

        compute_diff(
            path,
            "Index -> Working Tree (Unstaged)",
            &old_opt.unwrap_or_default(),
            &new_opt.unwrap_or_default(),
        )
    }

    pub fn diff_staged(&self, path: &str, old_path: Option<&str>) -> ComputedDiff {
        let head_spec = format!("HEAD:{}", old_path.unwrap_or(path));
        let (old_opt, old_bin) = self.read_git_object_checked(&head_spec);

        let index_spec = format!(":{}", path);
        let (new_opt, new_bin) = self.read_git_object_checked(&index_spec);

        if old_bin || new_bin {
            return ComputedDiff::binary(path, "Staged (Index)");
        }

        compute_diff(
            path,
            "HEAD -> Index (Staged)",
            &old_opt.unwrap_or_default(),
            &new_opt.unwrap_or_default(),
        )
    }

    pub fn diff_commit_file(
        &self,
        commit_hash: &str,
        path: &str,
        old_path: Option<&str>,
    ) -> ComputedDiff {
        let has_parent = self
            .run_git(&["rev-parse", "--verify", &format!("{}^", commit_hash)])
            .is_ok();

        let (old_opt, old_bin) = if has_parent {
            let spec = format!("{}^:{}", commit_hash, old_path.unwrap_or(path));
            self.read_git_object_checked(&spec)
        } else {
            (Some(String::new()), false)
        };

        let new_spec = format!("{}:{}", commit_hash, path);
        let (new_opt, new_bin) = self.read_git_object_checked(&new_spec);

        let short = &commit_hash[..commit_hash.len().min(7)];
        if old_bin || new_bin {
            return ComputedDiff::binary(path, format!("Commit {}", short));
        }

        compute_diff(
            path,
            format!("Commit {} ({}^ -> {})", short, short, short),
            &old_opt.unwrap_or_default(),
            &new_opt.unwrap_or_default(),
        )
    }

    pub fn read_head_file(&self, path: &str) -> Option<String> {
        self.read_git_object(&format!("HEAD:{}", path))
    }
}

fn parse_porcelain_z(raw: &[u8]) -> GitStatus {
    let mut status = GitStatus::default();
    let entries: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
    let mut idx = 0;

    while idx < entries.len() {
        let entry = entries[idx];
        if entry.is_empty() {
            idx += 1;
            continue;
        }
        let line = String::from_utf8_lossy(entry);

        if let Some(rest) = line.strip_prefix("## ") {
            parse_branch_header(rest, &mut status);
            idx += 1;
            continue;
        }

        if line.len() < 4 {
            idx += 1;
            continue;
        }

        let bytes = line.as_bytes();
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        let path = line[3..].to_string();

        let has_orig_path = matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C');
        let old_path = if has_orig_path && idx + 1 < entries.len() {
            idx += 1;
            Some(String::from_utf8_lossy(entries[idx]).to_string())
        } else {
            None
        };

        // Untracked
        if x == '?' && y == '?' {
            status.file_map.insert(path.clone(), GitFileStatus::Untracked);
            status.unstaged.push(ChangedFile {
                path,
                old_path: None,
                status: GitFileStatus::Untracked,
                staged: false,
            });
            idx += 1;
            continue;
        }

        // Unmerged / Conflicted
        if is_conflict(x, y) {
            status.file_map.insert(path.clone(), GitFileStatus::Conflicted);
            status.unstaged.push(ChangedFile {
                path,
                old_path,
                status: GitFileStatus::Conflicted,
                staged: false,
            });
            idx += 1;
            continue;
        }

        // Staged change (index X)
        if let Some(st) = char_to_status(x) {
            status.file_map.insert(path.clone(), st);
            status.staged.push(ChangedFile {
                path: path.clone(),
                old_path: old_path.clone(),
                status: st,
                staged: true,
            });
        }

        // Unstaged change (worktree Y)
        if let Some(st) = char_to_status(y) {
            status.file_map.entry(path.clone()).or_insert(st);
            status.unstaged.push(ChangedFile {
                path,
                old_path,
                status: st,
                staged: false,
            });
        }

        idx += 1;
    }

    status
}

fn parse_branch_header(header: &str, status: &mut GitStatus) {
    if let Some(branch) = header.strip_prefix("No commits yet on ") {
        status.branch = branch.trim().to_string();
        return;
    }
    if let Some(branch) = header.strip_prefix("Initial commit on ") {
        status.branch = branch.trim().to_string();
        return;
    }

    let (main_part, tracking_info) = match header.find(" [") {
        Some(pos) => (&header[..pos], Some(&header[pos + 2..header.len().saturating_sub(1)])),
        None => (header, None),
    };

    let branch = main_part
        .split("...")
        .next()
        .unwrap_or(main_part)
        .trim();
    status.branch = if branch == "HEAD (no branch)" {
        "HEAD (detached)".to_string()
    } else {
        branch.to_string()
    };

    if let Some(info) = tracking_info {
        for part in info.split(',') {
            let part = part.trim();
            if let Some(n) = part.strip_prefix("ahead ") {
                status.ahead = n.trim().parse().unwrap_or(0);
            } else if let Some(n) = part.strip_prefix("behind ") {
                status.behind = n.trim().parse().unwrap_or(0);
            }
        }
    }
}

fn is_conflict(x: char, y: char) -> bool {
    matches!(
        (x, y),
        ('D', 'D')
            | ('A', 'U')
            | ('U', 'D')
            | ('U', 'A')
            | ('D', 'U')
            | ('A', 'A')
            | ('U', 'U')
    )
}

fn char_to_status(c: char) -> Option<GitFileStatus> {
    match c {
        'M' | 'T' => Some(GitFileStatus::Modified),
        'A' => Some(GitFileStatus::Added),
        'D' => Some(GitFileStatus::Deleted),
        'R' => Some(GitFileStatus::Renamed),
        'C' => Some(GitFileStatus::Copied),
        'U' => Some(GitFileStatus::Conflicted),
        _ => None,
    }
}
