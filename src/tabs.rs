//! Open editor tabs. Each file tab owns its own text buffer, so switching
//! between files never throws away unsaved edits.

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::code_area::{AreaState, Selection};
use crate::code_view::{self, DiffView};
use crate::diff::ComputedDiff;
use crate::editor::History;
use crate::highlight::Coloring;
use crate::text::{without_cr, Fingerprint, Fingerprinter, Fingerprinting, Text};

const MAX_OPEN_BYTES: usize = 4 * 1024 * 1024;
/// Tabs in the background may keep this much in memory together. The ones that were not shown
/// for the longest time give way first.
const BACKGROUND_BYTES: usize = 2 * 1024 * 1024;
/// Undo steps kept for a text that is not in memory.
const PARKED_HISTORY: usize = 64 * 1024;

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
    /// Lines end with "\n" here, also when the file uses "\r\n". Empty while `parked`.
    text: Text,
    /// Holds the text while the tab is in the background and memory is short.
    parked: Option<File>,
    /// The text without unsaved edits.
    saved: Fingerprint,
    /// What is in the file. `None` if it was not read to the end.
    on_disk: Option<Fingerprint>,
    dirty: bool,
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
    pub area: AreaState,
    pub history: History,
    coloring: Coloring,
    /// Something to tell the user once.
    pub notice: Option<&'static str>,
}

impl FileTab {
    pub fn load(root: &Path, rel_path: &str) -> Self {
        let mut tab = Self {
            rel_path: rel_path.to_string(),
            full_path: root.join(rel_path),
            body: FileBody::Text,
            text: Text::default(),
            parked: None,
            saved: Fingerprint::of(b""),
            on_disk: None,
            dirty: false,
            crlf: false,
            read_only: false,
            missing: false,
            edit_mode: false,
            focus_editor: false,
            highlight_line: None,
            scroll_to_line: None,
            top_line: 1,
            area: AreaState::default(),
            history: History::default(),
            coloring: Coloring::default(),
            notice: None,
        };
        tab.reload();
        tab
    }

    /// Replaces the buffer with what is on disk, dropping unsaved edits.
    pub fn reload(&mut self) {
        self.parked = None;
        self.text = Text::default();
        self.on_disk = None;
        self.read_only = false;
        self.body = match read_file(&self.full_path) {
            Ok(None) => FileBody::Unsupported,
            Ok(Some(bytes)) => {
                self.on_disk = Some(Fingerprint::of(&bytes));
                self.set_from_bytes(bytes)
            }
            Err(err) => FileBody::Error(err.to_string()),
        };
        self.missing &= matches!(self.body, FileBody::Error(_));
        self.edit_mode &= self.can_edit();
        self.saved = Fingerprint::of(self.text.as_str().as_bytes());
        self.dirty = false;
        self.coloring = Coloring::default();
        self.history = History::default();
        // The same place in an editor, but nothing selected.
        let cursor = self.area.selection.filter(|_| self.edit_mode);
        self.area.selection = cursor.map(|s| Selection::at(self.text.nearest(s.head)));
    }

    fn set_from_bytes(&mut self, bytes: Vec<u8>) -> FileBody {
        if memchr::memchr(0, &bytes).is_some() {
            return FileBody::Unsupported;
        }
        let text = String::from_utf8(bytes).unwrap_or_else(|err| {
            self.read_only = true;
            String::from_utf8_lossy(err.as_bytes()).into_owned()
        });
        self.crlf = !self.read_only && only_crlf(&text);
        self.text = Text::new(if self.crlf { without_cr(text) } else { text });
        FileBody::Text
    }

    pub fn text(&self) -> &Text {
        &self.text
    }

    /// The text, and what it takes to color it.
    pub fn text_and_coloring(&mut self) -> (&Text, &mut Coloring) {
        (&self.text, &mut self.coloring)
    }

    /// Changes the text. False means it would get too long, and stays as it is.
    pub fn replace(&mut self, range: Range<usize>, with: &str) -> bool {
        let len = self.text.len() - range.len() + with.len();
        if len > MAX_OPEN_BYTES && with.len() > range.len() {
            self.notice = Some("Files larger than 4 MB can't be edited here");
            return false;
        }
        self.coloring.changed_from(self.text.line_at(range.start));
        self.text.replace(range, with);
        self.dirty = !self.saved.is_of(self.text.as_str().as_bytes());
        true
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Line and column of the cursor, counted from 1.
    pub fn cursor(&self) -> Option<(usize, usize)> {
        let in_memory = self.edit_mode && self.parked.is_none();
        let at = self.area.selection.filter(|_| in_memory)?.head;
        let before = &self.text.line(at.line)[..at.byte];
        Some((at.line + 1, before.chars().count() + 1))
    }

    /// Switches between reading and editing without losing the place.
    pub fn toggle_edit(&mut self) {
        self.edit_mode = !self.edit_mode && self.can_edit();
        self.focus_editor = self.edit_mode;
        self.area = AreaState::default();
        self.scroll_to_line = Some(self.top_line + code_view::JUMP_CONTEXT);
    }

    pub fn can_edit(&self) -> bool {
        self.body == FileBody::Text && !self.read_only
    }

    /// Writes the buffer to disk. Unless `overwrite` is set, this refuses when
    /// another program has changed the file since it was loaded.
    pub fn save(&mut self, overwrite: bool) -> io::Result<SaveOutcome> {
        if !self.can_edit() {
            return Err(io::Error::other("this file cannot be edited"));
        }
        self.bring_back()?;
        if !overwrite {
            match self.look_at_disk() {
                Ok(on_disk) if on_disk != self.on_disk => return Ok(SaveOutcome::ChangedOnDisk),
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
        let mut to = Fingerprinting {
            to: BufWriter::new(File::create(&self.full_path)?),
            sum: Fingerprinter::default(),
        };
        self.text.write_to(&mut to, self.crlf)?;
        to.flush()?;
        self.on_disk = Some(to.sum.finish());
        self.saved = Fingerprint::of(self.text.as_str().as_bytes());
        self.dirty = false;
        self.missing = false;
        Ok(SaveOutcome::Saved)
    }

    /// What is in the file now, without keeping it.
    fn look_at_disk(&self) -> io::Result<Option<Fingerprint>> {
        let file = File::open(&self.full_path)?;
        let len = file.metadata()?.len();
        if len > MAX_OPEN_BYTES as u64 && self.on_disk.map(|f| f.len()) != Some(len) {
            return Ok(None);
        }
        Fingerprint::read(file).map(Some)
    }

    /// Picks up outside changes, but only when there are no unsaved edits.
    fn sync_with_disk(&mut self) {
        if self.dirty {
            return;
        }
        match self.look_at_disk() {
            Ok(on_disk) => {
                self.missing = false;
                if on_disk != self.on_disk || matches!(self.body, FileBody::Error(_)) {
                    self.reload();
                }
            }
            Err(_) => self.missing = true,
        }
    }

    /// The bytes this tab takes in memory.
    fn memory(&self) -> usize {
        self.text.memory() + self.history.memory()
    }

    /// Moves the text out of memory, into a file that only this app can see and that is gone
    /// when the app is. If that fails, nothing changes.
    fn park(&mut self) {
        if self.parked.is_some() || self.text.is_empty() {
            return;
        }
        let written = tempfile::tempfile().and_then(|mut file| {
            self.text.write_to(&mut file, false)?;
            Ok(file)
        });
        if let Ok(file) = written {
            self.parked = Some(file);
            self.text = Text::default();
            self.coloring = Coloring::default();
            self.history.shrink(PARKED_HISTORY);
        }
    }

    /// Gets the text back into memory.
    pub fn bring_back(&mut self) -> io::Result<()> {
        if let Some(file) = &mut self.parked {
            let len = file.seek(io::SeekFrom::End(0))?;
            file.rewind()?;
            let mut text = String::with_capacity(len as usize);
            file.read_to_string(&mut text)?;
            self.text = Text::new(text);
            self.parked = None;
        }
        Ok(())
    }
}

/// Reads a file, unless it is too large to open.
fn read_file(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    if len > MAX_OPEN_BYTES as u64 {
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(len as usize + 1);
    file.take(MAX_OPEN_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() <= MAX_OPEN_BYTES).then_some(bytes))
}

/// Files that mix both kinds of line endings are left alone, so saving one
/// never rewrites lines nobody touched.
fn only_crlf(text: &str) -> bool {
    let lines = text.matches('\n').count();
    lines > 0 && text.matches("\r\n").count() == lines
}

pub struct DiffTab {
    pub target: DiffTarget,
    /// `None` until the diff has been computed.
    pub loaded: Option<ComputedDiff>,
    pub view: DiffView,
    /// Being computed right now.
    pub running: bool,
    /// The files may have changed since it was computed.
    pub outdated: bool,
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
    /// Tabs that were shown later have a higher number.
    shown: u64,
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
    last_shown: u64,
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
                let file = FileTab::load(root, rel_path);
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
                    view: DiffView::default(),
                    running: false,
                    outdated: true,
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
        let tab = Tab {
            id,
            kind,
            preview,
            shown: 0,
        };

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

    pub fn sync_files_with_disk(&mut self) {
        for file in self.tabs.iter_mut().filter_map(Tab::as_file_mut) {
            file.sync_with_disk();
        }
    }

    /// Gets the active tab ready to be shown, and moves others out of memory if they take too
    /// much of it. Edits are never lost by that.
    pub fn make_room(&mut self) -> io::Result<()> {
        let active = self.active;
        let last_shown = self.last_shown;
        let Some(tab) = self.active_mut() else {
            return Ok(());
        };
        if tab.shown != last_shown || last_shown == 0 {
            tab.shown = last_shown + 1;
            self.last_shown += 1;
        }

        let mut others: Vec<&mut Tab> = self.tabs.iter_mut().collect();
        others.retain(|tab| Some(tab.id) != active);
        others.sort_by_key(|tab| std::cmp::Reverse(tab.shown));
        let mut taken = 0;
        for tab in others {
            let memory = match &tab.kind {
                TabKind::File(file) => file.memory(),
                TabKind::Diff(diff) => diff.loaded.as_ref().map_or(0, ComputedDiff::memory),
            };
            if taken + memory <= BACKGROUND_BYTES {
                taken += memory;
                continue;
            }
            match &mut tab.kind {
                TabKind::File(file) => file.park(),
                TabKind::Diff(diff) => {
                    diff.loaded = None;
                    diff.view.forget_colors();
                }
            }
        }
        match self.active_mut().and_then(Tab::as_file_mut) {
            Some(file) => file.bring_back(),
            None => Ok(()),
        }
    }

    /// The diff to compute now. Those in the background wait until they are shown.
    pub fn next_diff(&mut self) -> Option<DiffTarget> {
        let TabKind::Diff(diff) = &mut self.active_mut()?.kind else {
            return None;
        };
        if diff.running || !(diff.outdated || diff.loaded.is_none()) {
            return None;
        }
        diff.running = true;
        diff.outdated = false;
        Some(diff.target.clone())
    }

    /// The work tree or the index changed. Commits always stay the same.
    pub fn outdate_diffs(&mut self) {
        for tab in &mut self.tabs {
            if let TabKind::Diff(diff) = &mut tab.kind {
                diff.outdated |= !matches!(diff.target, DiffTarget::CommitFile { .. });
            }
        }
    }

    pub fn set_diff(&mut self, target: &DiffTarget, diff: ComputedDiff) {
        for tab in &mut self.tabs {
            if let TabKind::Diff(d) = &mut tab.kind {
                if &d.target == target {
                    d.loaded = Some(diff);
                    d.view.forget_colors();
                    d.running = false;
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn project() -> TempDir {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("a.txt"), "alpha\n").unwrap();
        fs::write(dir.path().join("b.txt"), "beta\n").unwrap();
        fs::write(dir.path().join("c.txt"), "gamma\n").unwrap();
        dir
    }

    fn open(tabs: &mut TabSet, dir: &TempDir, name: &str) -> u64 {
        tabs.open_file(dir.path(), name, None, false)
    }

    fn edit(tabs: &mut TabSet, id: u64, text: &str) {
        let len = file(tabs, id).text().len();
        assert!(file(tabs, id).replace(0..len, text));
    }

    fn text(tabs: &mut TabSet, id: u64) -> &str {
        file(tabs, id).text().as_str()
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
        assert_eq!(text(&mut tabs, a), "edited");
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
        assert_eq!(text(&mut tabs, a), "edited");

        let saved = file(&mut tabs, a).save(false).unwrap();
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
            .map(|n| tabs.open_file(dir.path(), n, None, true))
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
        let a = tabs.open_file(dir.path(), "a.txt", None, true);
        let b = tabs.open_file(dir.path(), "b.txt", None, true);
        edit(&mut tabs, a, "mine");
        fs::write(dir.path().join("a.txt"), "theirs").unwrap();
        fs::write(dir.path().join("b.txt"), "theirs").unwrap();

        tabs.sync_files_with_disk();
        assert_eq!(text(&mut tabs, a), "mine");
        assert_eq!(text(&mut tabs, b), "theirs");

        // Saving must not silently replace the other program's version.
        let outcome = file(&mut tabs, a).save(false).unwrap();
        assert_eq!(outcome, SaveOutcome::ChangedOnDisk);
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "theirs"
        );
        file(&mut tabs, a).save(true).unwrap();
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
        tabs.sync_files_with_disk();
        assert!(file(&mut tabs, a).missing);
        assert_eq!(text(&mut tabs, a), "alpha\n");
    }

    #[test]
    fn files_that_are_not_utf8_cannot_be_edited() {
        let dir = project();
        fs::write(dir.path().join("latin.txt"), b"caf\xe9\n").unwrap();
        let mut tabs = TabSet::default();
        let id = open(&mut tabs, &dir, "latin.txt");
        assert!(!file(&mut tabs, id).can_edit());
        assert!(file(&mut tabs, id).save(true).is_err());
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
        assert_eq!(text(&mut tabs, id), "one\ntwo\n");
        assert!(!file(&mut tabs, id).is_dirty());

        // Same file on disk, so this must not ask about outside changes.
        edit(&mut tabs, id, "one\nnew\ntwo\n");
        let outcome = file(&mut tabs, id).save(false).unwrap();
        assert_eq!(outcome, SaveOutcome::Saved);
        assert_eq!(fs::read(&path).unwrap(), b"one\r\nnew\r\ntwo\r\n");
        assert!(!file(&mut tabs, id).is_dirty());

        // Another program switches the file to the other kind.
        fs::write(&path, "one\ntwo\n").unwrap();
        tabs.sync_files_with_disk();
        file(&mut tabs, id).save(false).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"one\ntwo\n");
    }

    #[test]
    fn mixed_line_endings_are_left_alone() {
        let dir = project();
        let path = dir.path().join("mixed.txt");
        fs::write(&path, "one\r\ntwo\n").unwrap();
        let mut tabs = TabSet::default();
        let id = open(&mut tabs, &dir, "mixed.txt");
        let end = file(&mut tabs, id).text().len();
        file(&mut tabs, id).replace(end..end, "three\n");
        file(&mut tabs, id).save(false).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"one\r\ntwo\nthree\n");
    }

    #[test]
    fn undoing_an_edit_makes_a_file_clean_again() {
        let dir = project();
        let mut tabs = TabSet::default();
        let a = open(&mut tabs, &dir, "a.txt");
        edit(&mut tabs, a, "alphq\n");
        assert!(file(&mut tabs, a).is_dirty());
        edit(&mut tabs, a, "alpha\n");
        assert!(!file(&mut tabs, a).is_dirty());
    }

    #[test]
    fn texts_in_the_background_leave_memory_and_come_back() {
        let dir = project();
        let line = "a line of text\r\n";
        let mut tabs = TabSet::default();
        let mut ids = Vec::new();
        for i in 0..6 {
            let name = format!("{i}.txt");
            fs::write(dir.path().join(&name), line.repeat(60_000)).unwrap();
            ids.push(tabs.open_file(dir.path(), &name, None, true));
            tabs.make_room().unwrap();
        }
        let whole = line.replace('\r', "").repeat(60_000);
        file(&mut tabs, ids[5]).replace(0..0, "edited ");
        tabs.activate(ids[1]);
        file(&mut tabs, ids[0]).bring_back().unwrap();
        file(&mut tabs, ids[0]).replace(0..0, "first ");
        tabs.make_room().unwrap();
        tabs.activate(ids[2]);
        tabs.make_room().unwrap();

        let in_memory = |tab: &Tab| match &tab.kind {
            TabKind::File(file) => file.memory(),
            _ => 0,
        };
        let taken: usize = tabs.iter().map(in_memory).sum();
        assert!(taken < 5_000_000, "{taken} bytes are still in memory");
        assert_eq!(tabs.dirty_ids().len(), 2);
        assert!(!tabs.close(ids[0]));

        // Gone from the disk, but not from the tab.
        fs::remove_file(dir.path().join("3.txt")).unwrap();
        tabs.sync_files_with_disk();
        for (i, start) in ["first ", "", "", "", "", "edited "].iter().enumerate() {
            tabs.activate(ids[i]);
            tabs.make_room().unwrap();
            assert!(text(&mut tabs, ids[i]) == format!("{start}{whole}"), "{i}");
        }

        // Saving works from the background too.
        file(&mut tabs, ids[0]).park();
        assert!(text(&mut tabs, ids[0]).is_empty());
        file(&mut tabs, ids[0]).save(false).unwrap();
        let saved = fs::read_to_string(dir.path().join("0.txt")).unwrap();
        assert!(saved == format!("first {}", line.repeat(60_000)));
    }

    #[test]
    fn large_files_are_neither_read_nor_edited() {
        let dir = project();
        let path = dir.path().join("a.txt");
        // Far more than fits into memory. Windows keeps room on the disk for all of it, the
        // others for nothing.
        let huge = if cfg!(windows) { 1 << 30 } else { 1 << 40 };
        File::create(&path).unwrap().set_len(huge).unwrap();
        let mut tabs = TabSet::default();
        let a = open(&mut tabs, &dir, "a.txt");
        assert_eq!(file(&mut tabs, a).body, FileBody::Unsupported);
        tabs.sync_files_with_disk();
        assert_eq!(file(&mut tabs, a).body, FileBody::Unsupported);

        // The limit itself still opens, one byte more does not.
        for (len, body) in [
            (MAX_OPEN_BYTES, FileBody::Text),
            (MAX_OPEN_BYTES + 1, FileBody::Unsupported),
        ] {
            fs::write(&path, "x".repeat(len)).unwrap();
            tabs.sync_files_with_disk();
            assert_eq!(file(&mut tabs, a).body, body, "{len} bytes");
        }

        fs::write(&path, "small").unwrap();
        tabs.sync_files_with_disk();
        assert_eq!(text(&mut tabs, a), "small");
        let much = "x".repeat(MAX_OPEN_BYTES);
        assert!(!file(&mut tabs, a).replace(0..0, &much));
        assert_eq!(text(&mut tabs, a), "small");
        assert!(file(&mut tabs, a).notice.is_some());
    }
}
