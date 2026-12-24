//! Open editor tabs. Each file tab owns its own text buffer, so switching
//! between files never throws away unsaved edits.

use std::borrow::Cow;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use eframe::egui::text::LayoutJob;

use crate::code_view::{self, DiffRender, DiffScroll};
use crate::diff::ComputedDiff;
use crate::highlight::SyntaxHighlighter;

const MAX_OPEN_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffTarget {
    Unstaged {
        path: String,
        old_path: Option<String>,
    },
    Staged {
        path: String,
        old_path: Option<String>,
    },
    CommitFile {
        commit_hash: String,
        path: String,
        old_path: Option<String>,
    },
}

impl DiffTarget {
    pub fn path(&self) -> &str {
        match self {
            Self::Unstaged { path, .. }
            | Self::Staged { path, .. }
            | Self::CommitFile { path, .. } => path,
        }
    }

    /// Short text shown next to the file name in the tab.
    pub fn label(&self) -> String {
        match self {
            Self::Unstaged { .. } => "Working Tree".to_string(),
            Self::Staged { .. } => "Staged".to_string(),
            Self::CommitFile { commit_hash, .. } => commit_hash.chars().take(7).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileBody {
    Text,
    /// Binary, or larger than we are willing to load.
    Unsupported,
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved,
    /// Something else changed the file since it was loaded. Nothing was written.
    ChangedOnDisk,
}

pub struct FileTab {
    pub rel_path: String,
    pub full_path: PathBuf,
    pub body: FileBody,
    /// Lines end with "\n" here, also when the file uses "\r\n".
    pub content: String,
    saved_content: String,
    /// Every line in the file ends with "\r\n", as is common on Windows.
    crlf: bool,
    /// The file is not valid UTF-8, so writing it back would corrupt it.
    pub read_only: bool,
    /// The file no longer exists on disk.
    pub missing: bool,
    pub edit_mode: bool,
    /// Put the cursor in the editor the next time it is shown.
    pub focus_editor: bool,
    pub highlight_line: Option<usize>,
    pub scroll_to_line: Option<usize>,
    /// First line on screen, so switching to edit mode keeps the place.
    pub top_line: usize,
    pub cursor: Option<(usize, usize)>,
    pub read_jobs: Vec<LayoutJob>,
    pub max_columns: usize,
    pub edit_job: Option<(u64, LayoutJob)>,
}

impl FileTab {
    pub fn load(root: &Path, rel_path: &str, highlighter: &SyntaxHighlighter) -> Self {
        let mut tab = Self {
            rel_path: rel_path.to_string(),
            full_path: root.join(rel_path),
            body: FileBody::Text,
            content: String::new(),
            saved_content: String::new(),
            crlf: false,
            read_only: false,
            missing: false,
            edit_mode: false,
            focus_editor: false,
            highlight_line: None,
            scroll_to_line: None,
            top_line: 1,
            cursor: None,
            read_jobs: Vec::new(),
            max_columns: 0,
            edit_job: None,
        };
        match fs::read(&tab.full_path) {
            Ok(bytes) => tab.set_from_bytes(bytes, highlighter),
            Err(err) => tab.body = FileBody::Error(err.to_string()),
        }
        tab
    }

    fn set_from_bytes(&mut self, bytes: Vec<u8>, highlighter: &SyntaxHighlighter) {
        self.missing = false;
        if bytes.len() > MAX_OPEN_BYTES || bytes.contains(&0) {
            self.body = FileBody::Unsupported;
            self.content.clear();
            self.edit_mode = false;
        } else {
            self.body = FileBody::Text;
            match String::from_utf8(bytes) {
                Ok(text) => {
                    self.read_only = false;
                    self.crlf = only_crlf(&text);
                    self.content = if self.crlf {
                        text.replace("\r\n", "\n")
                    } else {
                        text
                    };
                }
                Err(err) => {
                    self.read_only = true;
                    self.edit_mode = false;
                    self.content = String::from_utf8_lossy(err.as_bytes()).into_owned();
                }
            }
        }
        self.saved_content = self.content.clone();
        self.refresh_read_view(highlighter);
    }

    pub fn is_dirty(&self) -> bool {
        self.content != self.saved_content
    }

    /// `text` with the line endings the file uses.
    fn for_disk<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.crlf {
            text.replace('\n', "\r\n").into()
        } else {
            text.into()
        }
    }

    /// Switches between reading and editing without losing the place.
    pub fn toggle_edit(&mut self, highlighter: &SyntaxHighlighter) {
        self.edit_mode = !self.edit_mode && self.can_edit();
        self.focus_editor = self.edit_mode;
        self.cursor = None;
        self.scroll_to_line = Some(self.top_line + code_view::JUMP_CONTEXT);
        if !self.edit_mode {
            self.refresh_read_view(highlighter);
        }
    }

    pub fn can_edit(&self) -> bool {
        self.body == FileBody::Text && !self.read_only
    }

    /// Rebuilds the highlighted lines used when the tab is not in edit mode.
    pub fn refresh_read_view(&mut self, highlighter: &SyntaxHighlighter) {
        let lines: Vec<String> = self.content.lines().map(str::to_string).collect();
        self.max_columns = lines
            .iter()
            .map(|l| code_view::columns(l))
            .max()
            .unwrap_or(0);
        self.read_jobs = highlighter.highlight_lines_to_jobs(&self.rel_path, &lines);
    }

    /// Writes the buffer to disk. Unless `overwrite` is set, this refuses when
    /// another program has changed the file since it was loaded.
    pub fn save(
        &mut self,
        highlighter: &SyntaxHighlighter,
        overwrite: bool,
    ) -> io::Result<SaveOutcome> {
        if !self.can_edit() {
            return Err(io::Error::other("this file cannot be edited"));
        }
        if !overwrite {
            match fs::read(&self.full_path) {
                Ok(on_disk) if on_disk != self.for_disk(&self.saved_content).as_bytes() => {
                    return Ok(SaveOutcome::ChangedOnDisk);
                }
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
        fs::write(&self.full_path, self.for_disk(&self.content).as_bytes())?;
        self.saved_content = self.content.clone();
        self.missing = false;
        self.refresh_read_view(highlighter);
        Ok(SaveOutcome::Saved)
    }

    /// Replaces the buffer with what is on disk, dropping unsaved edits.
    pub fn reload(&mut self, highlighter: &SyntaxHighlighter) {
        match fs::read(&self.full_path) {
            Ok(bytes) => self.set_from_bytes(bytes, highlighter),
            Err(err) => {
                self.body = FileBody::Error(err.to_string());
                self.content.clear();
                self.saved_content.clear();
                self.edit_mode = false;
            }
        }
    }

    /// Picks up outside changes, but only when there are no unsaved edits.
    fn sync_with_disk(&mut self, highlighter: &SyntaxHighlighter) {
        if self.is_dirty() {
            return;
        }
        match fs::read(&self.full_path) {
            Ok(bytes) => {
                let unchanged = self.body == FileBody::Text
                    && !self.read_only
                    && bytes == self.for_disk(&self.saved_content).as_bytes();
                self.missing = false;
                if !unchanged {
                    self.set_from_bytes(bytes, highlighter);
                }
            }
            Err(_) => self.missing = true,
        }
    }
}

/// Files that mix both kinds of line endings are left alone, so saving one
/// never rewrites lines nobody touched.
fn only_crlf(text: &str) -> bool {
    let lines = text.matches('\n').count();
    lines > 0 && text.matches("\r\n").count() == lines
}

pub struct DiffTab {
    pub target: DiffTarget,
    /// `None` while the diff is still being computed.
    pub loaded: Option<(ComputedDiff, DiffRender)>,
    pub scroll: DiffScroll,
}

pub enum TabKind {
    File(FileTab),
    Diff(DiffTab),
}

pub struct Tab {
    pub id: u64,
    pub kind: TabKind,
    /// Opened with a single click: the next single click reuses this tab.
    pub preview: bool,
}

impl Tab {
    pub fn path(&self) -> &str {
        match &self.kind {
            TabKind::File(f) => &f.rel_path,
            TabKind::Diff(d) => d.target.path(),
        }
    }

    pub fn is_dirty(&self) -> bool {
        matches!(&self.kind, TabKind::File(f) if f.is_dirty())
    }

    pub fn as_file_mut(&mut self) -> Option<&mut FileTab> {
        match &mut self.kind {
            TabKind::File(f) => Some(f),
            TabKind::Diff(_) => None,
        }
    }
}

#[derive(Default)]
pub struct TabSet {
    tabs: Vec<Tab>,
    active: Option<u64>,
    next_id: u64,
}

impl TabSet {
    pub fn iter(&self) -> impl Iterator<Item = &Tab> {
        self.tabs.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn active_id(&self) -> Option<u64> {
        self.active
    }

    pub fn active(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| Some(t.id) == self.active)
    }

    pub fn active_mut(&mut self) -> Option<&mut Tab> {
        let id = self.active?;
        self.get_mut(id)
    }

    pub fn get(&self, id: u64) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn activate(&mut self, id: u64) {
        if self.get(id).is_some() {
            self.active = Some(id);
        }
    }

    pub fn pin(&mut self, id: u64) {
        if let Some(tab) = self.get_mut(id) {
            tab.preview = false;
        }
    }

    /// Shows a file. A file that is already open is brought to the front with
    /// its buffer untouched.
    pub fn open_file(
        &mut self,
        root: &Path,
        rel_path: &str,
        highlighter: &SyntaxHighlighter,
        line: Option<usize>,
        pin: bool,
    ) -> u64 {
        let existing = self
            .tabs
            .iter()
            .find(|t| matches!(&t.kind, TabKind::File(f) if f.rel_path == rel_path))
            .map(|t| t.id);
        let id = match existing {
            Some(id) => {
                if pin {
                    self.pin(id);
                }
                id
            }
            None => {
                let file = FileTab::load(root, rel_path, highlighter);
                self.insert(TabKind::File(file), !pin)
            }
        };
        self.active = Some(id);
        if let (Some(line), Some(file)) = (line, self.get_mut(id).and_then(Tab::as_file_mut)) {
            file.highlight_line = Some(line);
            file.scroll_to_line = Some(line);
        }
        id
    }

    pub fn open_diff(&mut self, target: DiffTarget, pin: bool) -> u64 {
        let existing = self
            .tabs
            .iter()
            .find(|t| matches!(&t.kind, TabKind::Diff(d) if d.target == target))
            .map(|t| t.id);
        let id = match existing {
            Some(id) => {
                if pin {
                    self.pin(id);
                }
                id
            }
            None => self.insert(
                TabKind::Diff(DiffTab {
                    target,
                    loaded: None,
                    scroll: DiffScroll::default(),
                }),
                !pin,
            ),
        };
        self.active = Some(id);
        id
    }

    fn insert(&mut self, kind: TabKind, preview: bool) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let tab = Tab { id, kind, preview };

        // A preview tab is only reused while it holds nothing worth keeping.
        let reusable = self.tabs.iter().position(|t| t.preview && !t.is_dirty());
        match reusable {
            Some(idx) if preview => self.tabs[idx] = tab,
            _ => {
                let after_active = self
                    .tabs
                    .iter()
                    .position(|t| Some(t.id) == self.active)
                    .map_or(self.tabs.len(), |i| i + 1);
                self.tabs.insert(after_active, tab);
            }
        }
        id
    }

    /// Closes a tab, unless it has unsaved edits. Returns whether it closed.
    pub fn close(&mut self, id: u64) -> bool {
        if self.get(id).is_some_and(Tab::is_dirty) {
            return false;
        }
        self.close_discarding(id);
        true
    }

    /// Closes a tab even if that drops unsaved edits.
    pub fn close_discarding(&mut self, id: u64) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        self.tabs.remove(idx);
        if self.active == Some(id) {
            self.active = self
                .tabs
                .get(idx)
                .or_else(|| self.tabs.last())
                .map(|t| t.id);
        }
    }

    pub fn clear(&mut self) {
        self.tabs.clear();
        self.active = None;
    }

    pub fn dirty_ids(&self) -> Vec<u64> {
        self.tabs
            .iter()
            .filter(|t| t.is_dirty())
            .map(|t| t.id)
            .collect()
    }

    pub fn sync_files_with_disk(&mut self, highlighter: &SyntaxHighlighter) {
        for file in self.tabs.iter_mut().filter_map(Tab::as_file_mut) {
            file.sync_with_disk(highlighter);
        }
    }

    /// Diffs that can go stale when the work tree or the index changes.
    pub fn live_diff_targets(&self) -> Vec<DiffTarget> {
        self.tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::Diff(d) if !matches!(d.target, DiffTarget::CommitFile { .. }) => {
                    Some(d.target.clone())
                }
                _ => None,
            })
            .collect()
    }

    pub fn set_diff(&mut self, target: &DiffTarget, diff: ComputedDiff, render: DiffRender) {
        for tab in &mut self.tabs {
            if let TabKind::Diff(d) = &mut tab.kind {
                if &d.target == target {
                    d.loaded = Some((diff, render));
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;
    use tempfile::TempDir;

    fn highlighter() -> &'static SyntaxHighlighter {
        static SHARED: OnceLock<SyntaxHighlighter> = OnceLock::new();
        SHARED.get_or_init(SyntaxHighlighter::default)
    }

    fn project() -> TempDir {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("a.txt"), "alpha\n").unwrap();
        fs::write(dir.path().join("b.txt"), "beta\n").unwrap();
        fs::write(dir.path().join("c.txt"), "gamma\n").unwrap();
        dir
    }

    fn open(tabs: &mut TabSet, dir: &TempDir, name: &str) -> u64 {
        tabs.open_file(dir.path(), name, highlighter(), None, false)
    }

    fn edit(tabs: &mut TabSet, id: u64, text: &str) {
        file(tabs, id).content = text.to_string();
    }

    fn file(tabs: &mut TabSet, id: u64) -> &mut FileTab {
        tabs.get_mut(id).and_then(Tab::as_file_mut).unwrap()
    }

    #[test]
    fn switching_files_keeps_unsaved_edits() {
        let dir = project();
        let mut tabs = TabSet::default();
        let a = open(&mut tabs, &dir, "a.txt");
        edit(&mut tabs, a, "edited");

        open(&mut tabs, &dir, "b.txt");
        open(&mut tabs, &dir, "c.txt");
        tabs.open_diff(
            DiffTarget::Unstaged {
                path: "b.txt".into(),
                old_path: None,
            },
            false,
        );

        assert_eq!(open(&mut tabs, &dir, "a.txt"), a);
        assert_eq!(file(&mut tabs, a).content, "edited");
        assert_eq!(tabs.dirty_ids(), [a]);
    }

    #[test]
    fn single_clicks_reuse_one_preview_tab() {
        let dir = project();
        let mut tabs = TabSet::default();
        open(&mut tabs, &dir, "a.txt");
        let b = open(&mut tabs, &dir, "b.txt");
        assert_eq!(tabs.iter().count(), 1);
        tabs.pin(b);
        open(&mut tabs, &dir, "c.txt");
        assert_eq!(tabs.iter().count(), 2);
    }

    #[test]
    fn closing_refuses_to_drop_unsaved_edits() {
        let dir = project();
        let mut tabs = TabSet::default();
        let a = open(&mut tabs, &dir, "a.txt");
        edit(&mut tabs, a, "edited");
        assert!(!tabs.close(a));
        assert_eq!(file(&mut tabs, a).content, "edited");

        let saved = file(&mut tabs, a).save(highlighter(), false).unwrap();
        assert_eq!(saved, SaveOutcome::Saved);
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "edited"
        );
        assert!(tabs.close(a));
        assert!(tabs.is_empty());
        assert_eq!(tabs.active_id(), None);
    }

    #[test]
    fn closing_the_active_tab_activates_a_neighbour() {
        let dir = project();
        let mut tabs = TabSet::default();
        let ids: Vec<u64> = ["a.txt", "b.txt", "c.txt"]
            .iter()
            .map(|n| tabs.open_file(dir.path(), n, highlighter(), None, true))
            .collect();
        tabs.activate(ids[1]);
        tabs.close(ids[1]);
        assert_eq!(tabs.active_id(), Some(ids[2]));
        tabs.close(ids[2]);
        assert_eq!(tabs.active_id(), Some(ids[0]));
    }

    #[test]
    fn outside_changes_reach_clean_tabs_but_never_edited_ones() {
        let dir = project();
        let mut tabs = TabSet::default();
        let a = tabs.open_file(dir.path(), "a.txt", highlighter(), None, true);
        let b = tabs.open_file(dir.path(), "b.txt", highlighter(), None, true);
        edit(&mut tabs, a, "mine");
        fs::write(dir.path().join("a.txt"), "theirs").unwrap();
        fs::write(dir.path().join("b.txt"), "theirs").unwrap();

        tabs.sync_files_with_disk(highlighter());
        assert_eq!(file(&mut tabs, a).content, "mine");
        assert_eq!(file(&mut tabs, b).content, "theirs");

        // Saving must not silently replace the other program's version.
        let outcome = file(&mut tabs, a).save(highlighter(), false).unwrap();
        assert_eq!(outcome, SaveOutcome::ChangedOnDisk);
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "theirs"
        );
        file(&mut tabs, a).save(highlighter(), true).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "mine"
        );
    }

    #[test]
    fn deleted_files_keep_their_text_and_are_marked() {
        let dir = project();
        let mut tabs = TabSet::default();
        let a = open(&mut tabs, &dir, "a.txt");
        fs::remove_file(dir.path().join("a.txt")).unwrap();
        tabs.sync_files_with_disk(highlighter());
        assert!(file(&mut tabs, a).missing);
        assert_eq!(file(&mut tabs, a).content, "alpha\n");
    }

    #[test]
    fn files_that_are_not_utf8_cannot_be_edited() {
        let dir = project();
        fs::write(dir.path().join("latin.txt"), b"caf\xe9\n").unwrap();
        let mut tabs = TabSet::default();
        let id = open(&mut tabs, &dir, "latin.txt");
        assert!(!file(&mut tabs, id).can_edit());
        assert!(file(&mut tabs, id).save(highlighter(), true).is_err());
        assert_eq!(
            fs::read(dir.path().join("latin.txt")).unwrap(),
            b"caf\xe9\n"
        );
    }

    #[test]
    fn windows_line_endings_survive_editing() {
        let dir = project();
        let path = dir.path().join("win.txt");
        fs::write(&path, "one\r\ntwo\r\n").unwrap();
        let mut tabs = TabSet::default();
        let id = open(&mut tabs, &dir, "win.txt");
        assert_eq!(file(&mut tabs, id).content, "one\ntwo\n");
        assert!(!file(&mut tabs, id).is_dirty());

        // Same file on disk, so this must not ask about outside changes.
        edit(&mut tabs, id, "one\nnew\ntwo\n");
        let outcome = file(&mut tabs, id).save(highlighter(), false).unwrap();
        assert_eq!(outcome, SaveOutcome::Saved);
        assert_eq!(fs::read(&path).unwrap(), b"one\r\nnew\r\ntwo\r\n");
        assert!(!file(&mut tabs, id).is_dirty());

        // Another program switches the file to the other kind.
        fs::write(&path, "one\ntwo\n").unwrap();
        tabs.sync_files_with_disk(highlighter());
        file(&mut tabs, id).save(highlighter(), false).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"one\ntwo\n");
    }

    #[test]
    fn mixed_line_endings_are_left_alone() {
        let dir = project();
        let path = dir.path().join("mixed.txt");
        fs::write(&path, "one\r\ntwo\n").unwrap();
        let mut tabs = TabSet::default();
        let id = open(&mut tabs, &dir, "mixed.txt");
        file(&mut tabs, id).content.push_str("three\n");
        file(&mut tabs, id).save(highlighter(), false).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"one\r\ntwo\nthree\n");
    }
}
