use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command, Stdio};

use anyhow::{anyhow, bail, Context, Result};

use crate::diff::{compute_diff, ComputedDiff};

const MAX_DIFF_BYTES: usize = 2 * 1024 * 1024;
/// The longest list of changed files to keep. Longer ones happen when a folder with packages
/// is not ignored.
pub const MAX_CHANGES: usize = 10_000;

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
    /// How many files are missing from the two lists, because they got too long.
    pub more_staged: usize,
    pub more_unstaged: usize,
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

    fn command(&self, args: &[&str]) -> Command {
        let mut command = git_command();
        command
            .arg("-C")
            .arg(&self.root)
            // Keep `git status` from touching the index: the file watcher would
            // see that as a change and refresh forever.
            .arg("--no-optional-locks")
            .arg("-c")
            .arg("color.ui=false")
            .args(args);
        command
    }

    fn run_git(&self, args: &[&str]) -> Result<Vec<u8>> {
        let out = self
            .command(args)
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

    /// Hands the output to `read` while git is still writing it, for output that can get long.
    fn read_git<T>(&self, args: &[&str], read: fn(BufReader<ChildStdout>) -> T) -> Result<T> {
        let mut child = self
            .command(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("failed to execute git {args:?}"))?;
        let output = child.stdout.take().context("git has no output")?;
        let result = read(BufReader::new(output));
        if !child.wait()?.success() {
            bail!("git {args:?} failed");
        }
        Ok(result)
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

        let mut status = self.read_git(
            &["status", "--porcelain=v1", "-z", "-b", "-uall"],
            parse_porcelain_z,
        )?;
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

    /// The files a commit changed, up to [`MAX_CHANGES`] of them.
    pub fn commit_files(&self, hash: &str) -> Result<Vec<CommitFileChange>> {
        let args = [
            "diff-tree",
            "--no-commit-id",
            "--name-status",
            "-r",
            "-z",
            "--root",
            "-M",
            hash,
        ];
        let tokens: Vec<String> = self.read_git(&args, |output| {
            let mut entries = output.split(0).map_while(Result::ok);
            let first = entries.by_ref().take(3 * MAX_CHANGES).map(into_string);
            let first = first.filter(|s| !s.is_empty()).collect();
            // Git fails if nobody reads the rest.
            entries.for_each(drop);
            first
        })?;

        let mut changes = Vec::new();
        let mut i = 0;
        while i < tokens.len() && changes.len() < MAX_CHANGES {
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

    /// The text of a file in git, empty if git doesn't have it. `None` stands for binary files
    /// and for those that are too large to compare.
    fn read_version(&self, rev_spec: &str) -> Option<String> {
        let child = self
            .command(&["show", rev_spec])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else {
            return Some(String::new());
        };
        let text = child.stdout.take().map_or(Some(Vec::new()), read_text);
        if text.is_none() {
            // Nobody reads the rest.
            let _ = child.kill();
        }
        let found = child.wait().is_ok_and(|status| status.success());
        match text {
            Some(text) if found => Some(into_string(text)),
            Some(_) => Some(String::new()),
            None => None,
        }
    }

    fn read_worktree(&self, path: &str) -> Option<String> {
        let file = File::open(self.root.join(path));
        file.map_or(Some(Vec::new()), read_text).map(into_string)
    }

    pub fn diff_unstaged(&self, path: &str, old_path: Option<&str>) -> ComputedDiff {
        let old = self.read_version(&format!(":{}", old_path.unwrap_or(path)));
        let new = self.read_worktree(path);
        match (old, new) {
            (Some(old), Some(new)) => {
                compute_diff(path, "Index -> Working Tree (Unstaged)", old, new)
            }
            _ => ComputedDiff::binary(path, "Working Tree (Unstaged)"),
        }
    }

    pub fn diff_staged(&self, path: &str, old_path: Option<&str>) -> ComputedDiff {
        let old = self.read_version(&format!("HEAD:{}", old_path.unwrap_or(path)));
        let new = self.read_version(&format!(":{path}"));
        match (old, new) {
            (Some(old), Some(new)) => compute_diff(path, "HEAD -> Index (Staged)", old, new),
            _ => ComputedDiff::binary(path, "Staged (Index)"),
        }
    }

    pub fn diff_commit_file(
        &self,
        commit_hash: &str,
        path: &str,
        old_path: Option<&str>,
    ) -> ComputedDiff {
        // The first commit has no parent, and so no old version.
        let old_path = old_path.unwrap_or(path);
        let old = self.read_version(&format!("{commit_hash}^:{old_path}"));
        let new = self.read_version(&format!("{commit_hash}:{path}"));
        let short = &commit_hash[..commit_hash.len().min(7)];
        match (old, new) {
            (Some(old), Some(new)) => {
                let subtitle = format!("Commit {short} ({short}^ -> {short})");
                compute_diff(path, subtitle, old, new)
            }
            _ => ComputedDiff::binary(path, format!("Commit {short}")),
        }
    }

    pub fn read_head_file(&self, path: &str) -> Option<String> {
        self.run_git(&["cat-file", "-e", &format!("HEAD:{path}")]).ok()?;
        self.read_version(&format!("HEAD:{path}"))
    }
}

/// Reads a text to its end, unless it turns out to be binary or too large to compare.
fn read_text(from: impl Read) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let read = from.take(MAX_DIFF_BYTES as u64 + 1).read_to_end(&mut bytes);
    if read.is_err() {
        bytes.clear();
    }
    (bytes.len() <= MAX_DIFF_BYTES && !bytes.contains(&0)).then_some(bytes)
}

fn into_string(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
}

impl GitStatus {
    fn add_staged(&mut self, file: ChangedFile) {
        if self.staged.len() == MAX_CHANGES {
            self.more_staged += 1;
            return;
        }
        self.file_map.insert(file.path.clone(), file.status);
        self.staged.push(file);
    }

    fn add_unstaged(&mut self, file: ChangedFile) {
        if self.unstaged.len() == MAX_CHANGES {
            self.more_unstaged += 1;
            return;
        }
        // For a file that is in both lists, the staged change counts.
        self.file_map.entry(file.path.clone()).or_insert(file.status);
        self.unstaged.push(file);
    }
}

fn parse_porcelain_z(raw: impl BufRead) -> GitStatus {
    let mut status = GitStatus::default();
    let mut entries = raw.split(0).map_while(Result::ok);

    while let Some(entry) = entries.next() {
        if entry.is_empty() {
            continue;
        }
        let line = String::from_utf8_lossy(&entry);

        if let Some(rest) = line.strip_prefix("## ") {
            parse_branch_header(rest, &mut status);
            continue;
        }

        if line.len() < 4 {
            continue;
        }

        let bytes = line.as_bytes();
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        let path = line[3..].to_string();

        let has_orig_path = matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C');
        let old_path = has_orig_path
            .then(|| entries.next())
            .flatten()
            .map(into_string);

        // Untracked
        if x == '?' && y == '?' {
            status.add_unstaged(ChangedFile {
                path,
                old_path: None,
                status: GitFileStatus::Untracked,
                staged: false,
            });
            continue;
        }

        // Unmerged / Conflicted
        if is_conflict(x, y) {
            status.add_unstaged(ChangedFile {
                path,
                old_path,
                status: GitFileStatus::Conflicted,
                staged: false,
            });
            continue;
        }

        // Staged change (index X)
        if let Some(st) = char_to_status(x) {
            status.add_staged(ChangedFile {
                path: path.clone(),
                old_path: old_path.clone(),
                status: st,
                staged: true,
            });
        }

        // Unstaged change (worktree Y)
        if let Some(st) = char_to_status(y) {
            status.add_unstaged(ChangedFile {
                path,
                old_path,
                status: st,
                staged: false,
            });
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lists_of_changes_are_counted_but_not_kept() {
        let mut raw = b"## main\0MM both\0R  new\0old\0".to_vec();
        for i in 0..MAX_CHANGES + 6 {
            raw.extend(format!("?? file {i}\0").bytes());
        }
        let status = parse_porcelain_z(&raw[..]);
        assert_eq!(status.branch, "main");
        assert_eq!((status.staged.len(), status.more_staged), (2, 0));
        assert_eq!(status.staged[1].old_path.as_deref(), Some("old"));
        assert_eq!(status.unstaged.len(), MAX_CHANGES);
        assert_eq!(status.more_unstaged, 7);
        assert_eq!(status.unstaged[1].path, "file 0");
        assert_eq!(status.file_map["both"], GitFileStatus::Modified);
    }
}
