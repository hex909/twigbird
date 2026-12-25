use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, pos2, text::LayoutJob, vec2, Align, Align2, Color32, Frame, Id, Key, KeyboardShortcut,
    Layout, Margin, Modifiers, Rect, RichText, Rounding, ScrollArea, Sense, TextEdit, TextFormat,
    Ui, UiBuilder, Vec2, ViewportCommand,
};
use egui_phosphor::regular as icon;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

use crate::brand;
use crate::code_view;
use crate::diff::{ComputedDiff, DiffViewMode};
use crate::explorer::FileExplorer;
use crate::git::{MAX_CHANGES, 
    ChangedFile, CommitFileChange, CommitInfo, GitFileStatus, GitRepo, GitStatus, UndoMode,
    UndoRecord,
};
use crate::highlight::SyntaxHighlighter;
use crate::quit_guard;
use crate::search::{
    collect_project_files, fuzzy_match_files, search_text, FuzzyFileMatch, SearchParams,
    SearchResults, TextMatch,
};
use crate::tabs::{DiffTarget, FileBody, SaveOutcome, TabKind, TabSet};
use crate::theme;
use crate::widgets::{self as w, Text, PAD};

const FS_SETTLE: Duration = Duration::from_millis(450);
const TITLE_BAR_HEIGHT: f32 = 38.0;
/// Only macOS lets the app draw its own title bar around the window buttons.
/// Elsewhere the system's title bar shows the name, and ours is a toolbar.
const OWN_TITLE_BAR: bool = cfg!(target_os = "macos");

const CMD_SHIFT: Modifiers = Modifiers {
    alt: false,
    ctrl: false,
    shift: true,
    mac_cmd: false,
    command: true,
};
const KEY_QUICK_OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::P);
const KEY_SAVE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::S);
const KEY_OPEN_FOLDER: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
const KEY_CLOSE_TAB: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::W);
const KEY_EXPLORER: KeyboardShortcut = KeyboardShortcut::new(CMD_SHIFT, Key::E);
const KEY_SEARCH: KeyboardShortcut = KeyboardShortcut::new(CMD_SHIFT, Key::F);
const KEY_GIT: KeyboardShortcut = KeyboardShortcut::new(CMD_SHIFT, Key::G);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Explorer,
    Search,
    Git,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Section {
    Staged,
    Changes,
    Commits,
}

enum BgMessage {
    GitRefreshed {
        status: GitStatus,
        commits: Vec<CommitInfo>,
    },
    SearchDone(Result<SearchResults, String>),
    ProjectFiles(Vec<String>),
    CommitFilesLoaded {
        hash: String,
        files: Vec<CommitFileChange>,
    },
    DiffComputed {
        target: DiffTarget,
        diff: ComputedDiff,
    },
    FsChanged,
}

/// A question that has to be answered before anything is lost or rewritten.
#[derive(Debug, Clone)]
enum Confirm {
    DiscardFile { path: String, status: GitFileStatus },
    RevertCommit { hash: String, subject: String },
    CloseTab(u64),
    ReloadTab(u64),
    OverwriteFile(u64),
    OpenWorkspace(PathBuf),
    Quit,
}

/// What the user asked for while the window was being drawn. Collected first
/// and applied afterwards, so drawing never changes state half-way through.
#[derive(Debug, Clone)]
enum Action {
    ShowSidebar(SidebarTab),
    ShowQuickOpen,
    PickFolder,
    RefreshExplorer,
    RefreshGit,
    ToggleHidden,
    ToggleDir(String),
    OpenFile {
        path: String,
        line: Option<usize>,
        pin: bool,
    },
    OpenDiff {
        target: DiffTarget,
        pin: bool,
    },
    ViewWorkingDiff(String),
    RunSearch,
    ToggleSearchGroup(String),
    ToggleSection(Section),
    Stage(String),
    Unstage(String),
    StageAll,
    UnstageAll,
    Commit,
    UndoCommit(UndoMode),
    RedoCommit,
    ToggleCommit(String),
    ActivateTab(u64),
    PinTab(u64),
    CloseTab(u64),
    SaveTab(u64),
    ReloadTab(u64),
    ToggleEdit(u64),
    SetDiffMode(DiffViewMode),
    Ask(Confirm),
}

struct Toast {
    text: String,
    is_error: bool,
    shown_at: Instant,
}

/// The folder to open at start: the one given on the command line, else the
/// one the app was started from. A double-click in Finder starts the app at the
/// top of the disk, and Windows uses one of `system_folders`. Nobody means to
/// open those, so they count as no folder.
pub fn start_folder(
    given: Option<PathBuf>,
    current: Option<PathBuf>,
    system_folders: &[PathBuf],
) -> Option<PathBuf> {
    let same = |a: &Path, b: &Path| {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    };
    given.or_else(|| {
        current.filter(|dir| {
            dir.parent().is_some() && !system_folders.iter().any(|other| same(dir, other))
        })
    })
}

/// Where Windows starts the app after a double-click or from the Start menu:
/// next to the program, or in its system folder. Empty on other systems, where
/// running the app from the folder it was built in is a normal thing to do.
pub fn system_start_folders() -> Vec<PathBuf> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let program = std::env::current_exe().ok();
    let program_folder = program.and_then(|exe| exe.parent().map(Path::to_path_buf));
    let windows = std::env::var_os("SystemRoot").map(PathBuf::from);
    program_folder
        .into_iter()
        .chain(windows.map(|dir| dir.join("System32")))
        .collect()
}

/// Linux also reports files that were only opened. Every refresh opens files, so
/// reacting to those would refresh forever.
fn needs_refresh(event: &Event) -> bool {
    !event.kind.is_access() && !event.paths.iter().all(|path| is_git_noise(path))
}

/// Changes inside `.git` that never affect what the app shows.
fn is_git_noise(path: &Path) -> bool {
    let path = path.to_string_lossy().replace('\\', "/");
    path.contains("/.git/objects")
        || path.contains("/.git/logs")
        || (path.contains("/.git/") && path.ends_with(".lock"))
}

pub struct TwigbirdApp {
    /// `None` until a folder is open.
    root: Option<PathBuf>,
    logo: egui::TextureHandle,
    repo: GitRepo,
    explorer: FileExplorer,
    highlighter: Arc<SyntaxHighlighter>,

    sidebar_tab: SidebarTab,
    explorer_filter: String,

    git_status: GitStatus,
    commits: Vec<CommitInfo>,
    selected_commit: Option<String>,
    selected_commit_files: Option<Vec<CommitFileChange>>,
    commit_message: String,
    amend_commit: bool,
    redo_stack: Vec<UndoRecord>,
    closed_sections: HashSet<Section>,

    search_params: SearchParams,
    search_results: SearchResults,
    searched: bool,
    searching: bool,
    closed_groups: HashSet<String>,
    focus_search: bool,

    quick_open_visible: bool,
    quick_open_query: String,
    quick_open_selected: usize,
    project_files: Vec<String>,
    quick_open_matches: Vec<FuzzyFileMatch>,

    diff_mode: DiffViewMode,
    tabs: TabSet,
    last_active_tab: Option<u64>,

    confirm: Option<Confirm>,
    quit_confirmed: bool,
    toast: Option<Toast>,

    bg_tx: Sender<BgMessage>,
    bg_rx: Receiver<BgMessage>,
    _watcher: Option<RecommendedWatcher>,
    last_fs_event: Option<Instant>,
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
impl eframe::App for TwigbirdApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.show(ctx);
    }
}

impl TwigbirdApp {
    pub fn new(ctx: &egui::Context, folder: Option<PathBuf>) -> Self {
        theme::apply(ctx);
        if !OWN_TITLE_BAR {
            // Otherwise a light system puts a white title bar on the dark window.
            let dark = ViewportCommand::SetTheme(egui::SystemTheme::Dark);
            ctx.send_viewport_cmd(dark);
        }
        quit_guard::install(ctx);

        let (bg_tx, bg_rx) = mpsc::channel();

        let mut app = Self {
            explorer: FileExplorer::new(PathBuf::new()),
            root: None,
            logo: brand::load_logo(ctx),
            repo: GitRepo::new(PathBuf::new()),
            highlighter: Arc::new(SyntaxHighlighter::default()),
            sidebar_tab: SidebarTab::Explorer,
            explorer_filter: String::new(),
            git_status: GitStatus::default(),
            commits: Vec::new(),
            selected_commit: None,
            selected_commit_files: None,
            commit_message: String::new(),
            amend_commit: false,
            redo_stack: Vec::new(),
            closed_sections: HashSet::new(),
            search_params: SearchParams::default(),
            search_results: SearchResults::default(),
            searched: false,
            searching: false,
            closed_groups: HashSet::new(),
            focus_search: false,
            quick_open_visible: false,
            quick_open_query: String::new(),
            quick_open_selected: 0,
            project_files: Vec::new(),
            quick_open_matches: Vec::new(),
            diff_mode: DiffViewMode::SideBySide,
            tabs: TabSet::default(),
            last_active_tab: None,
            confirm: None,
            quit_confirmed: false,
            toast: None,
            bg_tx,
            bg_rx,
            _watcher: None,
            last_fs_event: None,
        };

        if let Some(dir) = folder {
            app.open_workspace(ctx, dir);
        }
        app
    }

    // ---- Background work ------------------------------------------------

    fn setup_watcher(&mut self, ctx: &egui::Context) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let tx = self.bg_tx.clone();
        let ctx = ctx.clone();
        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else { return };
            if needs_refresh(&event) {
                let _ = tx.send(BgMessage::FsChanged);
                ctx.request_repaint();
            }
        });

        self._watcher = watcher.ok().map(|mut watcher| {
            let _ = watcher.watch(&root, RecursiveMode::Recursive);
            watcher
        });
    }

    fn spawn(&self, ctx: &egui::Context, work: impl FnOnce() -> BgMessage + Send + 'static) {
        let tx = self.bg_tx.clone();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
    }

    fn trigger_git_refresh(&self, ctx: &egui::Context) {
        if self.root.is_none() {
            return;
        }
        let repo = self.repo.clone();
        self.spawn(ctx, move || BgMessage::GitRefreshed {
            status: repo.status().unwrap_or_default(),
            commits: repo.commits(150).unwrap_or_default(),
        });
    }

    fn trigger_index_files(&self, ctx: &egui::Context) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.spawn(ctx, move || {
            BgMessage::ProjectFiles(collect_project_files(&root, 20_000))
        });
    }

    fn trigger_search(&mut self, ctx: &egui::Context) {
        if self.search_params.query.trim().is_empty() {
            self.search_results = SearchResults::default();
            self.searching = false;
            self.searched = false;
            return;
        }
        let Some(root) = self.root.clone() else {
            return;
        };
        self.searching = true;
        let params = self.search_params.clone();
        self.spawn(ctx, move || {
            BgMessage::SearchDone(search_text(&root, &params).map_err(|e| e.to_string()))
        });
    }

    fn trigger_commit_files(&mut self, ctx: &egui::Context, hash: String) {
        self.selected_commit = Some(hash.clone());
        self.selected_commit_files = None;
        let repo = self.repo.clone();
        self.spawn(ctx, move || BgMessage::CommitFilesLoaded {
            files: repo.commit_files(&hash).unwrap_or_default(),
            hash,
        });
    }

    fn trigger_diff(&self, ctx: &egui::Context, target: DiffTarget) {
        let repo = self.repo.clone();
        self.spawn(ctx, move || {
            let diff = match &target {
                DiffTarget::Unstaged { path, old_path } => {
                    repo.diff_unstaged(path, old_path.as_deref())
                }
                DiffTarget::Staged { path, old_path } => {
                    repo.diff_staged(path, old_path.as_deref())
                }
                DiffTarget::CommitFile {
                    commit_hash,
                    path,
                    old_path,
                } => repo.diff_commit_file(commit_hash, path, old_path.as_deref()),
            };
            BgMessage::DiffComputed { target, diff }
        });
    }

    fn process_bg_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.bg_rx.try_recv() {
            match msg {
                BgMessage::GitRefreshed { status, commits } => {
                    self.git_status = status;
                    self.commits = commits;
                    if let Some(sel) = &self.selected_commit {
                        if !self.commits.iter().any(|c| &c.hash == sel) {
                            self.selected_commit = None;
                            self.selected_commit_files = None;
                        }
                    }
                    self.tabs.outdate_diffs();
                }
                BgMessage::SearchDone(res) => {
                    self.searching = false;
                    match res {
                        Ok(r) => {
                            self.search_results = r;
                            self.searched = true;
                            self.closed_groups.clear();
                        }
                        Err(err) => self.show_error(format!("Search error: {err}")),
                    }
                }
                BgMessage::ProjectFiles(files) => {
                    self.project_files = files;
                    if self.quick_open_visible {
                        self.update_quick_open();
                    }
                }
                BgMessage::CommitFilesLoaded { hash, files } => {
                    if self.selected_commit.as_deref() == Some(&hash) {
                        self.selected_commit_files = Some(files);
                    }
                }
                BgMessage::DiffComputed { target, diff } => self.tabs.set_diff(&target, diff),
                BgMessage::FsChanged => self.last_fs_event = Some(Instant::now()),
            }
        }

        // Wait for a burst of file events to settle before refreshing.
        if let Some(at) = self.last_fs_event {
            let elapsed = at.elapsed();
            if elapsed >= FS_SETTLE {
                self.last_fs_event = None;
                self.explorer.refresh();
                self.tabs.sync_files_with_disk();
                self.trigger_git_refresh(ctx);
                self.trigger_index_files(ctx);
            } else {
                ctx.request_repaint_after(FS_SETTLE - elapsed);
            }
        }
    }

    // ---- Actions --------------------------------------------------------

    fn show_info(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast {
            text: text.into(),
            is_error: false,
            shown_at: Instant::now(),
        });
    }

    fn show_error(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast {
            text: text.into(),
            is_error: true,
            shown_at: Instant::now(),
        });
    }

    fn open_workspace(&mut self, ctx: &egui::Context, dir: PathBuf) {
        self.repo = GitRepo::discover(&dir);
        self.root = Some(self.repo.root.clone());
        self.explorer = FileExplorer::new(self.repo.root.clone());
        self.explorer_filter.clear();
        self.selected_commit = None;
        self.selected_commit_files = None;
        self.redo_stack.clear();
        self.search_results = SearchResults::default();
        self.searched = false;
        self.tabs.clear();
        self.setup_watcher(ctx);
        self.trigger_git_refresh(ctx);
        self.trigger_index_files(ctx);
    }

    fn update_quick_open(&mut self) {
        self.quick_open_matches =
            fuzzy_match_files(&self.quick_open_query, &self.project_files, 40);
        self.quick_open_selected = 0;
    }

    /// Returns true if the tab ended up saved.
    fn save_tab(&mut self, ctx: &egui::Context, id: u64, overwrite: bool) -> bool {
        let Some(file) = self.tabs.get_mut(id).and_then(|t| t.as_file_mut()) else {
            return true;
        };
        if !file.can_edit() || (!file.is_dirty() && !overwrite) {
            return true;
        }
        let name = file.rel_path.clone();
        match file.save(overwrite) {
            Ok(SaveOutcome::Saved) => {
                self.tabs.pin(id);
                self.show_info(format!("Saved {name}"));
                self.trigger_git_refresh(ctx);
                true
            }
            Ok(SaveOutcome::ChangedOnDisk) => {
                self.confirm = Some(Confirm::OverwriteFile(id));
                false
            }
            Err(err) => {
                self.show_error(format!("Could not save {name}: {err}"));
                false
            }
        }
    }

    fn save_all(&mut self, ctx: &egui::Context) -> bool {
        let dirty = self.tabs.dirty_ids();
        dirty.into_iter().all(|id| {
            let saved = self.save_tab(ctx, id, false);
            if !saved {
                self.tabs.activate(id);
            }
            saved
        })
    }

    /// Runs a git command and refreshes, or reports why it failed.
    fn git_op(&mut self, ctx: &egui::Context, result: anyhow::Result<Option<String>>) {
        match result {
            Ok(message) => {
                if let Some(message) = message {
                    self.show_info(message);
                }
                self.trigger_git_refresh(ctx);
            }
            Err(err) => self.show_error(err.to_string()),
        }
    }

    fn can_commit(&self) -> bool {
        self.amend_commit
            || (!self.git_status.staged.is_empty() && !self.commit_message.trim().is_empty())
    }

    fn apply(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::ShowSidebar(tab) => {
                self.sidebar_tab = tab;
                self.focus_search = tab == SidebarTab::Search;
            }
            Action::ShowQuickOpen if self.root.is_none() => {}
            Action::ShowQuickOpen => {
                self.quick_open_visible = true;
                self.quick_open_query.clear();
                self.update_quick_open();
            }
            Action::PickFolder => {
                let mut dialog = rfd::FileDialog::new();
                if let Some(root) = &self.root {
                    dialog = dialog.set_directory(root);
                }
                if let Some(dir) = dialog.pick_folder() {
                    if self.tabs.dirty_ids().is_empty() {
                        self.open_workspace(ctx, dir);
                    } else {
                        self.confirm = Some(Confirm::OpenWorkspace(dir));
                    }
                }
            }
            Action::RefreshExplorer => {
                self.explorer.refresh();
                self.tabs.sync_files_with_disk();
                self.trigger_git_refresh(ctx);
            }
            Action::RefreshGit => self.trigger_git_refresh(ctx),
            Action::ToggleHidden => {
                self.explorer.show_hidden = !self.explorer.show_hidden;
                self.explorer.refresh();
            }
            Action::ToggleDir(path) => self.explorer.toggle_dir(&path),
            Action::OpenFile { path, line, pin } => {
                if let Some(root) = &self.root {
                    self.tabs.open_file(root, &path, line, pin);
                }
            }
            Action::OpenDiff { target, pin } => {
                self.tabs.open_diff(target, pin);
            }
            Action::ViewWorkingDiff(path) => {
                let find = |files: &[ChangedFile]| files.iter().find(|f| f.path == path).cloned();
                let target = if let Some(f) = find(&self.git_status.unstaged) {
                    Some(DiffTarget::Unstaged {
                        path: f.path,
                        old_path: f.old_path,
                    })
                } else {
                    find(&self.git_status.staged).map(|f| DiffTarget::Staged {
                        path: f.path,
                        old_path: f.old_path,
                    })
                };
                if let Some(target) = target {
                    self.apply(ctx, Action::OpenDiff { target, pin: false });
                }
            }
            Action::RunSearch => self.trigger_search(ctx),
            Action::ToggleSearchGroup(path) => {
                if !self.closed_groups.remove(&path) {
                    self.closed_groups.insert(path);
                }
            }
            Action::ToggleSection(section) => {
                if !self.closed_sections.remove(&section) {
                    self.closed_sections.insert(section);
                }
            }
            Action::Stage(path) => {
                let r = self.repo.stage_file(&path);
                self.git_op(ctx, r.map(|_| None));
            }
            Action::Unstage(path) => {
                let r = self.repo.unstage_file(&path);
                self.git_op(ctx, r.map(|_| None));
            }
            Action::StageAll => {
                let r = self.repo.stage_all();
                self.git_op(ctx, r.map(|_| None));
            }
            Action::UnstageAll => {
                let r = self.repo.unstage_all();
                self.git_op(ctx, r.map(|_| None));
            }
            Action::Commit => {
                if !self.can_commit() {
                    return;
                }
                let r = self.repo.commit(&self.commit_message, self.amend_commit);
                if r.is_ok() {
                    self.commit_message.clear();
                    self.amend_commit = false;
                    self.redo_stack.clear();
                }
                self.git_op(ctx, r.map(|_| Some("Committed".to_string())));
            }
            Action::UndoCommit(mode) => {
                let r = self.repo.undo_last_commit(mode, &mut self.redo_stack);
                self.git_op(ctx, r.map(Some));
            }
            Action::RedoCommit => {
                let r = self.repo.redo_last_undone(&mut self.redo_stack);
                self.git_op(ctx, r.map(Some));
            }
            Action::ToggleCommit(hash) => {
                if self.selected_commit.as_ref() == Some(&hash) {
                    self.selected_commit = None;
                    self.selected_commit_files = None;
                } else {
                    self.trigger_commit_files(ctx, hash);
                }
            }
            Action::ActivateTab(id) => self.tabs.activate(id),
            Action::PinTab(id) => self.tabs.pin(id),
            Action::CloseTab(id) => {
                if !self.tabs.close(id) {
                    self.tabs.activate(id);
                    self.confirm = Some(Confirm::CloseTab(id));
                }
            }
            Action::SaveTab(id) => {
                self.save_tab(ctx, id, false);
            }
            Action::ReloadTab(id) => {
                let dirty = self.tabs.get(id).is_some_and(|t| t.is_dirty());
                if dirty {
                    self.confirm = Some(Confirm::ReloadTab(id));
                } else {
                    self.reload_tab(id);
                }
            }
            Action::ToggleEdit(id) => {
                self.tabs.pin(id);
                if let Some(file) = self.tabs.get_mut(id).and_then(|t| t.as_file_mut()) {
                    file.toggle_edit();
                }
            }
            Action::SetDiffMode(mode) => {
                self.diff_mode = mode;
                if let Some(TabKind::Diff(d)) = self.tabs.active_mut().map(|t| &mut t.kind) {
                    d.view.jump_to_change = true;
                }
            }
            Action::Ask(confirm) => self.confirm = Some(confirm),
        }
    }

    fn reload_tab(&mut self, id: u64) {
        if let Some(file) = self.tabs.get_mut(id).and_then(|t| t.as_file_mut()) {
            file.reload();
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if self.confirm.is_some() {
            return;
        }
        let pressed = |s: &KeyboardShortcut| ctx.input_mut(|i| i.consume_shortcut(s));

        // Longer shortcuts first, so ⇧⌘F is not mistaken for ⌘F.
        for (key, tab) in [
            (KEY_EXPLORER, SidebarTab::Explorer),
            (KEY_SEARCH, SidebarTab::Search),
            (KEY_GIT, SidebarTab::Git),
        ] {
            if pressed(&key) {
                actions.push(Action::ShowSidebar(tab));
            }
        }
        if pressed(&KEY_QUICK_OPEN) {
            actions.push(Action::ShowQuickOpen);
        }
        if pressed(&KEY_OPEN_FOLDER) {
            actions.push(Action::PickFolder);
        }
        if let Some(id) = self.tabs.active_id() {
            if pressed(&KEY_SAVE) {
                actions.push(Action::SaveTab(id));
            }
            if pressed(&KEY_CLOSE_TAB) {
                actions.push(Action::CloseTab(id));
            }
        }
        if self.quick_open_visible && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.quick_open_visible = false;
        }
    }

    /// Closing the window or quitting must not throw away unsaved edits either.
    fn guard_quit(&mut self, ctx: &egui::Context) {
        let unsaved = !self.quit_confirmed && !self.tabs.dirty_ids().is_empty();
        quit_guard::set_unsaved(unsaved);

        let closing = ctx.input(|i| i.viewport().close_requested());
        if closing && unsaved {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
        if (closing || quit_guard::take_quit_request()) && unsaved {
            self.confirm = Some(Confirm::Quit);
        }
    }

    // ---- Window frame ---------------------------------------------------

    fn draw_title_bar(&self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if self.root.is_none() && !OWN_TITLE_BAR {
            return;
        }
        egui::TopBottomPanel::top("title_bar")
            .exact_height(TITLE_BAR_HEIGHT)
            .frame(Frame::none().fill(theme::BG_SHELL))
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                if OWN_TITLE_BAR {
                    let bar = ui.interact(rect, Id::new("title_drag"), Sense::click_and_drag());
                    if bar.double_clicked() {
                        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                        ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                    } else if bar.drag_started_by(egui::PointerButton::Primary) {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                }

                if self.root.is_none() {
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        brand::NAME,
                        theme::ui_font(12.5),
                        theme::TEXT,
                    );
                    return;
                }

                let width = (rect.width() * 0.4).clamp(200.0, 460.0);
                let pill = Rect::from_center_size(rect.center(), vec2(width, 24.0));
                let resp = ui
                    .interact(pill, Id::new("title_quick_open"), Sense::click())
                    .on_hover_text(format!(
                        "Go to file ({})",
                        ctx.format_shortcut(&KEY_QUICK_OPEN)
                    ));
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Go to file")
                });
                let fill = if resp.hovered() {
                    theme::BG_HOVER
                } else {
                    theme::BG_EDITOR
                };
                ui.painter()
                    .rect(pill, 6.0, fill, theme::stroke(1.0, theme::BORDER_INPUT));
                let font = theme::ui_font(12.5);
                let galley =
                    ui.painter()
                        .layout_no_wrap(self.explorer.root_name.clone(), font, theme::TEXT);
                let left = pill.center().x - (galley.size().x + 20.0) / 2.0;
                let painter = ui.painter().with_clip_rect(pill);
                w::paint_icon(
                    &painter,
                    pos2(left + 6.0, pill.center().y),
                    icon::MAGNIFYING_GLASS,
                    13.0,
                    theme::TEXT_MUTED,
                );
                painter.galley(
                    pos2(left + 20.0, pill.center().y - galley.size().y / 2.0),
                    galley,
                    theme::TEXT,
                );
                if resp.clicked() {
                    actions.push(Action::ShowQuickOpen);
                }
            });
    }

    fn draw_activity_bar(&self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        egui::SidePanel::left("activity_bar")
            .exact_width(48.0)
            .resizable(false)
            .frame(Frame::none().fill(theme::BG_SHELL))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let git = &self.git_status;
                let changes = git.staged.len() + git.more_staged;
                let changes = changes + git.unstaged.len() + git.more_unstaged;
                let items = [
                    (
                        SidebarTab::Explorer,
                        icon::FILES,
                        "Explorer",
                        KEY_EXPLORER,
                        0,
                    ),
                    (
                        SidebarTab::Search,
                        icon::MAGNIFYING_GLASS,
                        "Search",
                        KEY_SEARCH,
                        0,
                    ),
                    (
                        SidebarTab::Git,
                        icon::GIT_BRANCH,
                        "Source Control",
                        KEY_GIT,
                        changes,
                    ),
                ];
                for (tab, glyph, name, key, count) in items {
                    let active = self.sidebar_tab == tab;
                    let tip = format!("{name} ({})", ctx.format_shortcut(&key));
                    if activity_button(ui, glyph, &tip, active, count) {
                        actions.push(Action::ShowSidebar(tab));
                    }
                }
                ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
                    let tip = format!("Open Folder ({})", ctx.format_shortcut(&KEY_OPEN_FOLDER));
                    if activity_button(ui, icon::FOLDER_OPEN, &tip, false, 0) {
                        actions.push(Action::PickFolder);
                    }
                });
            });
    }

    fn draw_status_bar(&self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        egui::TopBottomPanel::bottom("status_bar")
            .exact_height(24.0)
            .frame(Frame::none().fill(theme::BG_SHELL))
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                let y = rect.center().y;
                let painter = ui.painter().clone();
                let half = rect.center().x;
                let Some(root) = &self.root else {
                    let text = Text::new("No folder open", 12.0, theme::TEXT_MUTED);
                    w::paint_text(&painter, pos2(rect.left() + 16.0, y), half, text);
                    return;
                };

                let mut x = rect.left() + 16.0;
                w::paint_icon(
                    &painter,
                    pos2(x + 4.0, y),
                    icon::GIT_BRANCH,
                    13.0,
                    theme::TEXT,
                );
                x += 16.0;
                let branch = if self.git_status.is_repo {
                    self.git_status.branch.as_str()
                } else {
                    "No Git repository"
                };
                let start = rect.left();
                x = w::paint_text(
                    &painter,
                    pos2(x, y),
                    half,
                    Text::new(branch, 12.0, theme::TEXT),
                );
                for (glyph, count) in [
                    (icon::ARROW_DOWN, self.git_status.behind),
                    (icon::ARROW_UP, self.git_status.ahead),
                ] {
                    if count > 0 {
                        w::paint_icon(&painter, pos2(x + 14.0, y), glyph, 12.0, theme::TEXT);
                        x = w::paint_text(
                            &painter,
                            pos2(x + 21.0, y),
                            half,
                            Text::new(&count.to_string(), 12.0, theme::TEXT),
                        );
                    }
                }
                let area =
                    Rect::from_min_max(pos2(start, rect.top()), pos2(x + 8.0, rect.bottom()));
                let resp = ui
                    .interact(area, Id::new("status_branch"), Sense::click())
                    .on_hover_text(root.display().to_string());
                if resp.clicked() {
                    actions.push(Action::ShowSidebar(SidebarTab::Git));
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(14.0);
                    ui.spacing_mut().item_spacing.x = 18.0;
                    let mut item = |text: String| {
                        ui.add(
                            egui::Label::new(RichText::new(text).size(12.0).color(theme::TEXT))
                                .selectable(false),
                        );
                    };
                    if let Some(TabKind::File(file)) = self.tabs.active().map(|t| &t.kind) {
                        if file.body == FileBody::Text {
                            item(self.highlighter.language_name(&file.rel_path).to_string());
                            match file.cursor() {
                                Some((line, col)) => item(format!("Ln {line}, Col {col}")),
                                None => item(format!("{} lines", file.text().written_lines())),
                            }
                            if file.read_only {
                                item("Read-only (not UTF-8)".to_string());
                            }
                        }
                    }
                });
            });
    }

    // ---- Sidebar --------------------------------------------------------

    fn draw_sidebar(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        egui::SidePanel::left("sidebar")
            .default_width(300.0)
            .width_range(220.0..=560.0)
            .frame(Frame::none().fill(theme::BG_SHELL))
            .show(ctx, |ui| {
                ui.set_min_width(ui.available_width());
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                if self.root.is_none() {
                    let (title, text) = match self.sidebar_tab {
                        SidebarTab::Explorer => ("EXPLORER", "Open a folder to see its files."),
                        SidebarTab::Search => ("SEARCH", "Open a folder to search in it."),
                        SidebarTab::Git => ("SOURCE CONTROL", "Open a folder to see its changes."),
                    };
                    w::panel_header(ui, title, |_| {});
                    hint(ui, text);
                    return;
                }
                match self.sidebar_tab {
                    SidebarTab::Explorer => self.draw_explorer(ui, actions),
                    SidebarTab::Search => self.draw_search(ui, actions),
                    SidebarTab::Git => self.draw_git(ui, actions),
                }
            });
    }

    fn draw_explorer(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let title = format!("EXPLORER: {}", self.explorer.root_name.to_uppercase());
        w::panel_header(ui, &title, |ui| {
            if w::icon_button(ui, icon::ARROW_CLOCKWISE, "Refresh").clicked() {
                actions.push(Action::RefreshExplorer);
            }
            let (glyph, tip) = if self.explorer.show_hidden {
                (icon::EYE, "Hide dotfiles")
            } else {
                (icon::EYE_SLASH, "Show dotfiles")
            };
            if w::icon_button(ui, glyph, tip).clicked() {
                actions.push(Action::ToggleHidden);
            }
        });
        w::text_input(
            ui,
            Id::new("explorer_filter"),
            &mut self.explorer_filter,
            "Filter visible files",
            0.0,
        );
        ui.add_space(8.0);

        let rows = self.explorer.flatten(&self.explorer_filter);
        if rows.is_empty() {
            let text = if self.explorer_filter.trim().is_empty() {
                "This folder is empty."
            } else {
                "No visible file matches the filter."
            };
            hint(ui, text);
            return;
        }

        let active_path = match self.tabs.active().map(|t| &t.kind) {
            Some(TabKind::File(f)) => Some(f.rel_path.as_str()),
            _ => None,
        };

        ScrollArea::vertical()
            .id_salt("explorer_scroll")
            .auto_shrink([false, false])
            .show_rows(ui, theme::LIST_ROW, rows.len(), |ui, range| {
                for row in &rows[range] {
                    if row.rel_path.is_empty() {
                        hint(ui, row.name);
                        continue;
                    }
                    let status = if row.is_dir {
                        FileExplorer::folder_status(row.rel_path, &self.git_status.file_map)
                    } else {
                        self.git_status.file_map.get(row.rel_path).copied()
                    };
                    let selected = !row.is_dir && active_path == Some(row.rel_path);
                    let resp = w::list_row(ui, theme::LIST_ROW, selected, row.name);
                    let rect = resp.rect;
                    let y = rect.center().y;
                    let painter = ui.painter();

                    for level in 0..row.depth {
                        let x = rect.left() + PAD + 6.0 + level as f32 * 14.0;
                        painter.vline(x, rect.y_range(), theme::stroke(1.0, theme::INDENT_GUIDE));
                    }

                    let mut x = rect.left() + PAD + row.depth as f32 * 14.0;
                    if row.is_dir {
                        let caret = if row.expanded {
                            icon::CARET_DOWN
                        } else {
                            icon::CARET_RIGHT
                        };
                        w::paint_icon(painter, pos2(x + 6.0, y), caret, 11.0, theme::TEXT_MUTED);
                    }
                    x += 16.0;
                    let (glyph, glyph_color) = if row.is_dir {
                        let glyph = if row.expanded {
                            icon::FOLDER_OPEN
                        } else {
                            icon::FOLDER
                        };
                        (glyph, theme::TEXT_MUTED)
                    } else {
                        w::file_icon(row.name)
                    };
                    w::paint_icon(painter, pos2(x + 8.0, y), glyph, 16.0, glyph_color);
                    x += 22.0;

                    let color = status.map_or(theme::TEXT, theme::status_color);
                    w::paint_text(
                        painter,
                        pos2(x, y),
                        rect.right() - 28.0,
                        Text::new(row.name, 13.0, color),
                    );
                    if let Some(st) = status {
                        let center = pos2(rect.right() - 16.0, y);
                        if row.is_dir {
                            painter.circle_filled(center, 3.0, color.gamma_multiply(0.8));
                        } else {
                            painter.text(
                                center,
                                Align2::CENTER_CENTER,
                                st.short_label(),
                                theme::ui_font(12.0),
                                color,
                            );
                        }
                    }

                    if row.is_dir {
                        if resp.clicked() {
                            actions.push(Action::ToggleDir(row.rel_path.to_owned()));
                        }
                    } else if resp.clicked() || resp.double_clicked() {
                        actions.push(Action::OpenFile {
                            path: row.rel_path.to_owned(),
                            line: None,
                            pin: resp.double_clicked(),
                        });
                    }
                }
            });
    }

    fn draw_search(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        w::panel_header(ui, "SEARCH", |ui| {
            if w::icon_button(ui, icon::ARROW_CLOCKWISE, "Search again").clicked() {
                actions.push(Action::RunSearch);
            }
        });

        let id = Id::new("search_query");
        let (query, field) = w::text_input(
            ui,
            id,
            &mut self.search_params.query,
            "Search (Enter)",
            52.0,
        );
        if std::mem::take(&mut self.focus_search) {
            query.request_focus();
        }
        let mut run = query.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));

        let mut toggles = ui.new_child(
            UiBuilder::new()
                .max_rect(field.shrink2(vec2(4.0, 0.0)))
                .layout(Layout::right_to_left(Align::Center)),
        );
        toggles.spacing_mut().item_spacing.x = 2.0;
        for (glyph, tip, value) in [
            (
                icon::ASTERISK,
                "Use regular expression",
                &mut self.search_params.use_regex,
            ),
            (
                icon::TEXT_AA,
                "Match case",
                &mut self.search_params.case_sensitive,
            ),
        ] {
            if w::icon_toggle(&mut toggles, glyph, tip, *value).clicked() {
                *value = !*value;
                run = true;
            }
        }

        ui.add_space(6.0);
        let (include, _) = w::text_input(
            ui,
            Id::new("search_include"),
            &mut self.search_params.include_glob,
            "Files to include (e.g. .rs, src/)",
            0.0,
        );
        run |= include.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if run {
            actions.push(Action::RunSearch);
        }

        let results = &self.search_results;
        let summary = if self.searching {
            "Searching…".to_string()
        } else if !self.searched {
            String::new()
        } else if results.total_matches == 0 {
            format!("No results in {} files", results.files_searched)
        } else {
            let more = if results.truncated { "+" } else { "" };
            format!(
                "{}{more} {} in {} {}",
                results.total_matches,
                plural(results.total_matches, "result"),
                results.groups.len(),
                plural(results.groups.len(), "file"),
            )
        };
        if summary.is_empty() {
            return;
        }
        ui.add_space(4.0);
        hint(ui, &summary);

        // One flat list, so only the visible rows are drawn.
        let mut rows: Vec<(usize, Option<usize>)> = Vec::new();
        for (g, group) in results.groups.iter().enumerate() {
            rows.push((g, None));
            if !self.closed_groups.contains(&group.rel_path) {
                rows.extend((0..group.matches.len()).map(|m| (g, Some(m))));
            }
        }
        ScrollArea::vertical()
            .id_salt("search_scroll")
            .auto_shrink([false, false])
            .show_rows(ui, theme::LIST_ROW, rows.len(), |ui, range| {
                for &(g, m) in &rows[range] {
                    let group = &results.groups[g];
                    match m.map(|m| &group.matches[m]) {
                        None => {
                            let closed = self.closed_groups.contains(&group.rel_path);
                            let resp =
                                file_row(ui, &group.rel_path, Some(!closed), 0.0, |ui, row| {
                                    let rect = row.rect;
                                    w::count_badge(
                                        ui.painter(),
                                        rect.right() - 8.0,
                                        rect.center().y,
                                        group.matches.len(),
                                    ) - 6.0
                                });
                            if resp.on_hover_text(&group.rel_path).clicked() {
                                actions.push(Action::ToggleSearchGroup(group.rel_path.clone()));
                            }
                        }
                        Some(found) => {
                            let resp =
                                w::list_row(ui, theme::LIST_ROW, false, found.line_text.trim());
                            let rect = resp.rect;
                            w::paint_job(
                                ui.painter(),
                                pos2(rect.left() + PAD + 28.0, rect.center().y),
                                rect.right() - 8.0,
                                match_preview(found),
                            );
                            let resp = resp.on_hover_text(format!("Line {}", found.line_number));
                            if resp.clicked() || resp.double_clicked() {
                                actions.push(Action::OpenFile {
                                    path: group.rel_path.clone(),
                                    line: Some(found.line_number),
                                    pin: resp.double_clicked(),
                                });
                            }
                        }
                    }
                }
            });
    }

    fn draw_git(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let is_repo = self.git_status.is_repo;
        w::panel_header(ui, "SOURCE CONTROL", |ui| {
            if is_repo {
                self.draw_git_menu(ui, actions);
            }
            if w::icon_button(ui, icon::ARROW_CLOCKWISE, "Refresh").clicked() {
                actions.push(Action::RefreshGit);
            }
        });
        if !is_repo {
            hint(ui, "This folder is not a Git repository.");
            return;
        }

        self.draw_commit_box(ui, actions);
        ui.add_space(10.0);

        ScrollArea::vertical()
            .id_salt("git_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if !self.git_status.staged.is_empty() {
                    self.draw_changes(ui, Section::Staged, actions);
                }
                self.draw_changes(ui, Section::Changes, actions);
                ui.add_space(6.0);
                self.draw_commits(ui, actions);
                ui.add_space(12.0);
            });
    }

    /// Less common commit actions, behind the "…" button.
    fn draw_git_menu(&self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let button = w::icon_button(ui, icon::DOTS_THREE, "More actions");
        let id = Id::new("git_menu");
        if button.clicked() {
            ui.memory_mut(|m| m.toggle_popup(id));
        }
        popup_menu(ui, id, button.rect, 250.0, |ui| {
            let has_commits = !self.commits.is_empty();
            let undo = [
                (
                    "Undo Last Commit (Keep Staged)",
                    UndoMode::Soft,
                    "git reset --soft HEAD~1",
                ),
                (
                    "Undo Last Commit (Unstage)",
                    UndoMode::Mixed,
                    "git reset --mixed HEAD~1",
                ),
            ];
            for (label, mode, tip) in undo {
                if menu_item(ui, has_commits, icon::ARROW_U_UP_LEFT, label, tip) {
                    actions.push(Action::UndoCommit(mode));
                }
            }
            let (label, tip) = match self.redo_stack.last() {
                Some(r) => (
                    format!("Redo Undone Commit ({})", self.redo_stack.len()),
                    r.subject.clone(),
                ),
                None => ("Redo Undone Commit".to_string(), String::new()),
            };
            let can_redo = !self.redo_stack.is_empty();
            if menu_item(ui, can_redo, icon::ARROW_U_UP_RIGHT, &label, &tip) {
                actions.push(Action::RedoCommit);
            }
        });
    }

    fn draw_commit_box(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let id = Id::new("commit_message");
        let commit_key = KeyboardShortcut::new(Modifiers::COMMAND, Key::Enter);
        let focused = ui.memory(|m| m.has_focus(id));
        if focused && ui.input_mut(|i| i.consume_shortcut(&commit_key)) {
            actions.push(Action::Commit);
        }

        let lines = self.commit_message.split('\n').count().clamp(2, 8) as f32;
        let (row, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), lines * 17.0 + 14.0),
            Sense::hover(),
        );
        let rect = row.shrink2(vec2(PAD, 0.0));
        w::paint_input_frame(ui, rect, id);
        let mut field = ui.new_child(UiBuilder::new().max_rect(rect.shrink2(vec2(8.0, 6.0))));
        let hint_text = format!(
            "Message ({} to commit on \"{}\")",
            ui.ctx().format_shortcut(&commit_key),
            self.git_status.branch
        );
        ScrollArea::vertical()
            .id_salt("commit_message_scroll")
            .auto_shrink([false, false])
            .show(&mut field, |ui| {
                ui.add(
                    TextEdit::multiline(&mut self.commit_message)
                        .id(id)
                        .frame(false)
                        .margin(Margin::ZERO)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .hint_text(RichText::new(hint_text).color(theme::TEXT_DISABLED)),
                );
            });
        ui.add_space(8.0);

        // Commit button, with the amend switch in the small part on the right.
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
        let rect = row.shrink2(vec2(PAD, 0.0));
        let split = rect.right() - 28.0;
        let main = Rect::from_min_max(rect.min, pos2(split, rect.bottom()));
        let more = Rect::from_min_max(pos2(split, rect.top()), rect.max);

        let enabled = self.can_commit();
        let main_resp = ui.interact(main, Id::new("commit_button"), Sense::click());
        let more_resp = ui.interact(more, Id::new("commit_more"), Sense::click());
        main_resp
            .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, "Commit"));
        more_resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Commit options")
        });

        let base = if enabled {
            theme::ACCENT
        } else {
            theme::ACCENT.gamma_multiply(0.35)
        };
        let left_round = Rounding {
            nw: 4.0,
            sw: 4.0,
            ne: 0.0,
            se: 0.0,
        };
        let right_round = Rounding {
            nw: 0.0,
            sw: 0.0,
            ne: 4.0,
            se: 4.0,
        };
        let main_fill = if enabled && main_resp.hovered() {
            theme::ACCENT_HOVER
        } else {
            base
        };
        let more_fill = if more_resp.hovered() {
            theme::ACCENT_HOVER
        } else {
            base
        };
        let text_color = if enabled {
            Color32::WHITE
        } else {
            theme::TEXT_MUTED
        };
        let painter = ui.painter();
        painter.rect_filled(main, left_round, main_fill);
        painter.rect_filled(more, right_round, more_fill);
        painter.vline(
            split,
            rect.shrink(6.0).y_range(),
            theme::stroke(1.0, Color32::from_white_alpha(50)),
        );
        let label = if self.amend_commit {
            "Amend Last Commit"
        } else {
            "Commit"
        };
        let galley = painter.layout_no_wrap(label.to_string(), theme::ui_font(13.0), text_color);
        let start = main.center().x - (galley.size().x + 20.0) / 2.0;
        w::paint_icon(
            painter,
            pos2(start + 6.0, main.center().y),
            icon::CHECK,
            14.0,
            text_color,
        );
        painter.galley(
            pos2(start + 20.0, main.center().y - galley.size().y / 2.0),
            galley,
            text_color,
        );
        w::paint_icon(painter, more.center(), icon::CARET_DOWN, 12.0, text_color);

        let main_resp = if enabled {
            main_resp
        } else if self.git_status.staged.is_empty() {
            main_resp.on_hover_text("Stage a file first")
        } else {
            main_resp.on_hover_text("Write a commit message first")
        };
        if enabled && main_resp.clicked() {
            actions.push(Action::Commit);
        }

        let menu = Id::new("commit_menu");
        if more_resp.clicked() {
            ui.memory_mut(|m| m.toggle_popup(menu));
        }
        let amend = &mut self.amend_commit;
        popup_menu(ui, menu, rect, rect.width(), |ui| {
            let glyph = if *amend { icon::CHECK } else { "" };
            if menu_item(ui, true, glyph, "Amend last commit", "git commit --amend") {
                *amend = !*amend;
            }
        });
    }

    fn draw_changes(&self, ui: &mut Ui, section: Section, actions: &mut Vec<Action>) {
        let staged = section == Section::Staged;
        let git = &self.git_status;
        let (title, files, more) = if staged {
            ("Staged Changes", &git.staged, git.more_staged)
        } else {
            ("Changes", &git.unstaged, git.more_unstaged)
        };
        let open = !self.closed_sections.contains(&section);

        let header = w::section_header(ui, title, open);
        let rect = header.rect;
        let y = rect.center().y;
        let left = w::count_badge(ui.painter(), rect.right() - 8.0, y, files.len() + more);
        let all_id = header.id.with("all");
        if w::shows_buttons(ui, &header, &[all_id]) && !files.is_empty() {
            let (glyph, tip, action) = if staged {
                (icon::MINUS, "Unstage all", Action::UnstageAll)
            } else {
                (icon::PLUS, "Stage all", Action::StageAll)
            };
            let center = pos2(left - 16.0, y);
            if w::icon_button_at(ui, center, all_id, glyph, tip).clicked() {
                actions.push(action);
            }
        }
        if header.clicked() {
            actions.push(Action::ToggleSection(section));
        }
        if !open {
            return;
        }
        if files.is_empty() {
            hint(ui, "No changes.");
        }

        let list = visible_rows(ui, files.len());
        for file in &files[list.shown.clone()] {
            let resp = file_row(ui, &file.path, None, 0.0, |ui, row| {
                let rect = row.rect;
                let y = rect.center().y;
                let mut x = rect.right() - 16.0;
                ui.painter().text(
                    pos2(x, y),
                    Align2::CENTER_CENTER,
                    file.status.short_label(),
                    theme::ui_font(12.0),
                    theme::status_color(file.status),
                );
                let id = Id::new(("change", staged, &file.path));
                if w::shows_buttons(ui, row, &[id.with("-"), id.with("+"), id.with("x")]) {
                    x -= 22.0;
                    if staged {
                        let b =
                            w::icon_button_at(ui, pos2(x, y), id.with("-"), icon::MINUS, "Unstage");
                        if b.clicked() {
                            actions.push(Action::Unstage(file.path.clone()));
                        }
                    } else {
                        let b =
                            w::icon_button_at(ui, pos2(x, y), id.with("+"), icon::PLUS, "Stage");
                        if b.clicked() {
                            actions.push(Action::Stage(file.path.clone()));
                        }
                        x -= 23.0;
                        let b = w::icon_button_at(
                            ui,
                            pos2(x, y),
                            id.with("x"),
                            icon::ARROW_COUNTER_CLOCKWISE,
                            "Discard changes",
                        );
                        if b.clicked() {
                            actions.push(Action::Ask(Confirm::DiscardFile {
                                path: file.path.clone(),
                                status: file.status,
                            }));
                        }
                    }
                    x -= 6.0;
                }
                x - 10.0
            });
            let resp = resp.on_hover_text(&file.path);
            if resp.clicked() || resp.double_clicked() {
                let path = file.path.clone();
                let old_path = file.old_path.clone();
                actions.push(Action::OpenDiff {
                    target: if staged {
                        DiffTarget::Staged { path, old_path }
                    } else {
                        DiffTarget::Unstaged { path, old_path }
                    },
                    pin: resp.double_clicked(),
                });
            }
        }
        list.end(ui);
        if more > 0 {
            hint(ui, &format!("{more} more are not shown."));
        }
    }

    fn draw_commits(&self, ui: &mut Ui, actions: &mut Vec<Action>) {
        const ROW: f32 = 42.0;
        let open = !self.closed_sections.contains(&Section::Commits);
        let header = w::section_header(ui, "Commits", open);
        w::count_badge(
            ui.painter(),
            header.rect.right() - 8.0,
            header.rect.center().y,
            self.commits.len(),
        );
        if header.clicked() {
            actions.push(Action::ToggleSection(Section::Commits));
        }
        if !open {
            return;
        }
        if self.commits.is_empty() {
            hint(ui, "No commits yet.");
        }

        let last = self.commits.len().saturating_sub(1);
        for (idx, commit) in self.commits.iter().enumerate() {
            let selected = self.selected_commit.as_deref() == Some(&commit.hash);
            let resp = w::list_row(ui, ROW, selected, &commit.subject);
            let rect = resp.rect;
            let rail = rect.left() + PAD + 6.0;
            let is_head = self.git_status.head_hash.as_deref() == Some(&commit.hash);

            if ui.is_rect_visible(rect) {
                let painter = ui.painter();
                let line = theme::stroke(1.5, theme::TEXT_DISABLED);
                let dot = pos2(rail, rect.top() + 14.0);
                if idx > 0 {
                    painter.vline(rail, rect.top()..=dot.y, line);
                }
                if idx < last {
                    painter.vline(rail, dot.y..=rect.bottom(), line);
                }
                let dot_color = if is_head {
                    theme::ACCENT
                } else {
                    theme::TEXT_MUTED
                };
                painter.circle_filled(dot, 4.0, dot_color);

                let revert_id = Id::new(("revert", &commit.hash));
                let show_revert = w::shows_buttons(ui, &resp, &[revert_id]);
                let x = rail + 14.0;
                let right = rect.right() - if show_revert { 38.0 } else { 10.0 };
                w::paint_text(
                    painter,
                    pos2(x, rect.top() + 14.0),
                    right,
                    Text::new(&commit.subject, 13.0, theme::TEXT),
                );
                let mut at = x;
                let y = rect.top() + 30.0;
                for name in ref_names(&commit.refs).into_iter().take(2) {
                    at = ref_pill(painter, pos2(at, y), right, &name) + 5.0;
                }
                let meta = format!("{} · {}", commit.author, commit.relative_date);
                w::paint_text(
                    painter,
                    pos2(at, y),
                    right,
                    Text::new(&meta, 11.5, theme::TEXT_MUTED),
                );

                if show_revert {
                    let b = w::icon_button_at(
                        ui,
                        pos2(rect.right() - 20.0, rect.center().y),
                        revert_id,
                        icon::ARROW_U_UP_LEFT,
                        "Revert this commit",
                    );
                    if b.clicked() {
                        actions.push(Action::Ask(Confirm::RevertCommit {
                            hash: commit.hash.clone(),
                            subject: commit.subject.clone(),
                        }));
                    }
                }
            }
            let tip = format!("{}  {}\n{}", commit.short_hash, commit.date, commit.subject);
            if resp.on_hover_text(tip).clicked() {
                actions.push(Action::ToggleCommit(commit.hash.clone()));
            }

            if !selected {
                continue;
            }
            let top = ui.cursor().top();
            match &self.selected_commit_files {
                None => hint_at(ui, 24.0, "Loading…"),
                Some(files) if files.is_empty() => hint_at(ui, 24.0, "No file changes."),
                Some(files) => {
                    let list = visible_rows(ui, files.len());
                    for file in &files[list.shown.clone()] {
                        let resp = file_row(ui, &file.path, None, 20.0, |ui, row| {
                            let rect = row.rect;
                            ui.painter().text(
                                pos2(rect.right() - 16.0, rect.center().y),
                                Align2::CENTER_CENTER,
                                file.status.short_label(),
                                theme::ui_font(12.0),
                                theme::status_color(file.status),
                            );
                            rect.right() - 28.0
                        });
                        let resp = resp.on_hover_text(&file.path);
                        if resp.clicked() || resp.double_clicked() {
                            actions.push(Action::OpenDiff {
                                target: DiffTarget::CommitFile {
                                    commit_hash: commit.hash.clone(),
                                    path: file.path.clone(),
                                    old_path: file.old_path.clone(),
                                },
                                pin: resp.double_clicked(),
                            });
                        }
                    }
                    list.end(ui);
                    if files.len() == MAX_CHANGES {
                        hint_at(ui, 24.0, "More files are not shown.");
                    }
                }
            }
            if idx < last {
                let bottom = ui.cursor().top();
                ui.painter()
                    .vline(rail, top..=bottom, theme::stroke(1.5, theme::TEXT_DISABLED));
            }
        }
    }

    // ---- Editor area ----------------------------------------------------

    /// `ready` says whether the text of the active tab is there.
    fn draw_editor_area(
        &mut self,
        ctx: &egui::Context,
        ready: std::io::Result<()>,
        actions: &mut Vec<Action>,
    ) {
        egui::CentralPanel::default()
            .frame(Frame::none().fill(theme::BG_EDITOR))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                if self.root.is_none() {
                    if draw_open_folder(ui, &self.logo) {
                        actions.push(Action::PickFolder);
                    }
                    return;
                }
                if self.tabs.is_empty() {
                    draw_welcome(ui, &self.logo);
                    return;
                }
                self.draw_tab_bar(ui, actions);
                self.draw_tab_toolbar(ui, actions);

                let mode = self.diff_mode;
                let highlighter = self.highlighter.clone();
                let Some(tab) = self.tabs.active_mut() else {
                    return;
                };
                if let Err(err) = ready {
                    let detail = err.to_string();
                    draw_notice(ui, icon::WARNING, "This file could not be opened", &detail);
                    return;
                }
                let id = tab.id;
                match &mut tab.kind {
                    TabKind::File(file) => match &file.body {
                        FileBody::Error(err) => {
                            let detail = err.clone();
                            draw_notice(
                                ui,
                                icon::WARNING,
                                "This file could not be opened",
                                &detail,
                            );
                        }
                        FileBody::Unsupported => draw_notice(
                            ui,
                            icon::FILE,
                            "This file is not shown",
                            "It is binary or larger than 4 MB.",
                        ),
                        FileBody::Text if file.edit_mode => {
                            if code_view::show_editor(ui, id, file, &highlighter) {
                                tab.preview = false;
                            }
                            if let Some(notice) = file.notice.take() {
                                self.show_error(notice);
                            }
                        }
                        FileBody::Text => code_view::show_reader(ui, id, file, &highlighter),
                    },
                    TabKind::Diff(diff) => match &diff.loaded {
                        None => {
                            ui.centered_and_justified(|ui| ui.spinner());
                        }
                        Some(computed) if computed.is_binary => draw_notice(
                            ui,
                            icon::FILE,
                            "No text diff",
                            "This file is binary or too large to compare.",
                        ),
                        Some(computed) if computed.additions + computed.deletions == 0 => {
                            draw_notice(
                                ui,
                                icon::CHECK_CIRCLE,
                                "No changes",
                                "Both versions have the same text.",
                            )
                        }
                        Some(computed) => {
                            ui.push_id(id, |ui| {
                                code_view::show_diff(ui, computed, &highlighter, mode, &mut diff.view);
                            });
                        }
                    },
                }
            });
    }

    fn draw_tab_bar(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        const HEIGHT: f32 = 36.0;
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::hover());
        ui.painter().rect_filled(bar, 0.0, theme::BG_SHELL);
        let line = theme::stroke(1.0, theme::BORDER);
        ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, line);

        let active = self.tabs.active_id();
        let reveal = active != self.last_active_tab;
        self.last_active_tab = active;

        let mut strip = ui.new_child(
            UiBuilder::new()
                .max_rect(bar)
                .layout(Layout::left_to_right(Align::Center)),
        );
        ScrollArea::horizontal()
            .id_salt("tab_strip")
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(&mut strip, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                for tab in self.tabs.iter() {
                    let is_active = Some(tab.id) == active;
                    let (name, dir) = w::split_path(tab.path());
                    let missing = matches!(&tab.kind, TabKind::File(f) if f.missing);

                    // Tell apart open files that share a name, e.g. two `mod.rs`.
                    let detail = match &tab.kind {
                        TabKind::Diff(d) => d.target.label(),
                        TabKind::File(_) => {
                            let twin = self.tabs.iter().any(|t| {
                                t.id != tab.id
                                    && matches!(t.kind, TabKind::File(_))
                                    && w::split_path(t.path()).0 == name
                            });
                            if twin {
                                dir.to_string()
                            } else {
                                String::new()
                            }
                        }
                    };

                    let mut job = LayoutJob::default();
                    let mut format = theme::ui_format(
                        13.0,
                        if is_active {
                            theme::TEXT_STRONG
                        } else {
                            theme::TEXT_MUTED
                        },
                    );
                    format.italics = tab.preview;
                    if missing {
                        format.strikethrough = theme::stroke(1.0, theme::TEXT_MUTED);
                    }
                    job.append(name, 0.0, format);
                    if !detail.is_empty() {
                        let format = theme::ui_format(11.5, theme::TEXT_MUTED);
                        job.append(&detail, 7.0, format);
                    }
                    let galley = ui.painter().layout_job(job);

                    let width = 34.0 + galley.size().x + 34.0;
                    let (rect, resp) = ui.allocate_exact_size(vec2(width, HEIGHT), Sense::click());
                    resp.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::WidgetType::SelectableLabel,
                            true,
                            is_active,
                            name,
                        )
                    });
                    let hovered = ui.rect_contains_pointer(rect);
                    let y = rect.center().y;
                    let painter = ui.painter();
                    if is_active {
                        painter.rect_filled(rect, 0.0, theme::BG_EDITOR);
                        painter.hline(
                            rect.x_range(),
                            rect.top() + 0.5,
                            theme::stroke(1.5, theme::ACCENT),
                        );
                    } else if hovered {
                        let fill = rect.with_max_y(rect.bottom() - 1.0);
                        painter.rect_filled(fill, 0.0, theme::BG_HOVER.gamma_multiply(0.6));
                    }
                    painter.vline(rect.right() - 0.5, rect.y_range(), line);

                    let (glyph, color) = match &tab.kind {
                        TabKind::Diff(_) => (icon::GIT_DIFF, theme::GIT_MODIFIED),
                        TabKind::File(_) => w::file_icon(name),
                    };
                    w::paint_icon(painter, pos2(rect.left() + 20.0, y), glyph, 15.0, color);
                    let text_pos = pos2(rect.left() + 34.0, y - galley.size().y / 2.0);
                    painter.galley(text_pos, galley, theme::TEXT);

                    let close = pos2(rect.right() - 18.0, y);
                    if hovered {
                        let id = Id::new(("close_tab", tab.id));
                        if w::icon_button_at(ui, close, id, icon::X, "Close").clicked() {
                            actions.push(Action::CloseTab(tab.id));
                        }
                    } else if tab.is_dirty() {
                        painter.circle_filled(close, 4.0, theme::TEXT);
                    } else if is_active {
                        w::paint_icon(painter, close, icon::X, 13.0, theme::TEXT_MUTED);
                    }

                    if is_active && reveal {
                        resp.scroll_to_me(None);
                    }
                    if resp.double_clicked() {
                        actions.push(Action::PinTab(tab.id));
                    } else if resp.middle_clicked() {
                        actions.push(Action::CloseTab(tab.id));
                    } else if resp.clicked() {
                        actions.push(Action::ActivateTab(tab.id));
                    }
                    resp.on_hover_text(tab.path());
                }
            });
    }

    /// Path of the open file on the left, what you can do with it on the right.
    fn draw_tab_toolbar(&self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let Some(tab) = self.tabs.active() else {
            return;
        };
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());

        let mut right = ui.new_child(
            UiBuilder::new()
                .max_rect(rect.shrink2(vec2(10.0, 0.0)))
                .layout(Layout::right_to_left(Align::Center)),
        );
        right.spacing_mut().item_spacing.x = 4.0;
        let save_key = ui.ctx().format_shortcut(&KEY_SAVE);
        match &tab.kind {
            TabKind::File(file) => {
                if w::icon_button(&mut right, icon::ARROW_CLOCKWISE, "Reload from disk").clicked() {
                    actions.push(Action::ReloadTab(tab.id));
                }
                if file.can_edit() {
                    let (glyph, tip) = if file.edit_mode {
                        (icon::BOOK_OPEN, "Back to reading")
                    } else {
                        (icon::PENCIL_SIMPLE, "Edit this file")
                    };
                    if w::icon_button(&mut right, glyph, tip).clicked() {
                        actions.push(Action::ToggleEdit(tab.id));
                    }
                    if file.is_dirty() {
                        let tip = format!("Save ({save_key})");
                        if w::icon_button(&mut right, icon::FLOPPY_DISK, &tip).clicked() {
                            actions.push(Action::SaveTab(tab.id));
                        }
                    }
                }
                if self.git_status.file_map.contains_key(&file.rel_path)
                    && w::icon_button(&mut right, icon::GIT_DIFF, "View changes").clicked()
                {
                    actions.push(Action::ViewWorkingDiff(file.rel_path.clone()));
                }
            }
            TabKind::Diff(diff) => {
                if w::icon_button(&mut right, icon::FILE_TEXT, "Open file").clicked() {
                    actions.push(Action::OpenFile {
                        path: diff.target.path().to_string(),
                        line: None,
                        pin: false,
                    });
                }
                for (mode, glyph, tip) in [
                    (DiffViewMode::Inline, icon::ROWS, "Inline"),
                    (DiffViewMode::SideBySide, icon::COLUMNS, "Side by side"),
                ] {
                    let on = self.diff_mode == mode;
                    if w::icon_toggle(&mut right, glyph, tip, on).clicked() && !on {
                        actions.push(Action::SetDiffMode(mode));
                    }
                }
                if let Some(computed) = &diff.loaded {
                    right.add_space(8.0);
                    for (text, color) in [
                        (format!("−{}", computed.deletions), theme::GIT_DELETED),
                        (format!("+{}", computed.additions), theme::GIT_ADDED),
                    ] {
                        right.label(RichText::new(text).size(12.0).color(color));
                    }
                }
            }
        }
        let max_x = right.min_rect().left() - 12.0;

        // Breadcrumb
        let y = rect.center().y;
        let mut x = rect.left() + 16.0;
        let parts: Vec<&str> = tab.path().split('/').collect();
        for (i, part) in parts.iter().enumerate() {
            if x >= max_x - 20.0 {
                break;
            }
            let color = if i + 1 == parts.len() {
                theme::TEXT
            } else {
                theme::TEXT_MUTED
            };
            x = w::paint_text(
                ui.painter(),
                pos2(x, y),
                max_x,
                Text::new(part, 12.0, color),
            );
            if i + 1 < parts.len() {
                let caret = pos2(x + 9.0, y);
                w::paint_icon(
                    ui.painter(),
                    caret,
                    icon::CARET_RIGHT,
                    9.0,
                    theme::TEXT_MUTED,
                );
                x += 18.0;
            }
        }
    }

    // ---- Overlays -------------------------------------------------------

    fn draw_quick_open(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if !self.quick_open_visible {
            return;
        }
        const ROW: f32 = 26.0;
        const WIDTH: f32 = 600.0;
        let mut chosen: Option<String> = None;

        let (up, down, enter) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.key_pressed(Key::Enter),
            )
        });
        let count = self.quick_open_matches.len();
        let mut moved = false;
        if count > 0 && (up || down) {
            let step = if down { 1 } else { count - 1 };
            self.quick_open_selected = (self.quick_open_selected + step) % count;
            moved = true;
        }

        let area = egui::Area::new(Id::new("quick_open"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_TOP, vec2(0.0, 6.0))
            .show(ctx, |ui| {
                Frame::none()
                    .fill(theme::BG_POPUP)
                    .stroke(theme::stroke(1.0, theme::BORDER_INPUT))
                    .rounding(8.0)
                    .shadow(ui.visuals().popup_shadow)
                    .inner_margin(Margin::symmetric(0.0, 8.0))
                    .show(ui, |ui| {
                        ui.set_width(WIDTH.min(ctx.screen_rect().width() - 40.0));
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        let (field, _) = w::text_input(
                            ui,
                            Id::new("quick_open_query"),
                            &mut self.quick_open_query,
                            "Go to file by name or path",
                            0.0,
                        );
                        field.request_focus();
                        if field.changed() {
                            self.update_quick_open();
                        }
                        ui.add_space(6.0);
                        if self.quick_open_matches.is_empty() {
                            hint(ui, "No matching files.");
                        }
                        ScrollArea::vertical()
                            .id_salt("quick_open_scroll")
                            .max_height(ROW * 13.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for (idx, m) in self.quick_open_matches.iter().enumerate() {
                                    let selected = idx == self.quick_open_selected;
                                    let resp = w::list_row(ui, ROW, selected, &m.rel_path);
                                    let rect = resp.rect;
                                    let y = rect.center().y;
                                    let (name, dir) = w::split_path(&m.rel_path);
                                    let (glyph, color) = w::file_icon(name);
                                    let painter = ui.painter();
                                    w::paint_icon(
                                        painter,
                                        pos2(rect.left() + 22.0, y),
                                        glyph,
                                        15.0,
                                        color,
                                    );
                                    let end = w::paint_text(
                                        painter,
                                        pos2(rect.left() + 38.0, y),
                                        rect.right() - PAD,
                                        Text::new(name, 13.0, theme::TEXT_STRONG),
                                    );
                                    w::paint_text(
                                        painter,
                                        pos2(end + 8.0, y),
                                        rect.right() - PAD,
                                        Text::new(dir, 12.0, theme::TEXT_MUTED),
                                    );
                                    if selected && moved {
                                        ui.scroll_to_rect(rect, None);
                                    }
                                    if resp.clicked() {
                                        chosen = Some(m.rel_path.clone());
                                    }
                                }
                            });
                    });
            });

        if enter {
            chosen = self
                .quick_open_matches
                .get(self.quick_open_selected)
                .map(|m| m.rel_path.clone());
        }
        let clicked_outside = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !area.response.rect.contains(p))
        });
        if let Some(path) = chosen {
            self.quick_open_visible = false;
            actions.push(Action::OpenFile {
                path,
                line: None,
                pin: true,
            });
        } else if clicked_outside {
            self.quick_open_visible = false;
        }
    }

    fn draw_confirm(&mut self, ctx: &egui::Context) {
        let Some(confirm) = self.confirm.clone() else {
            return;
        };
        let tab_name = |id: &u64| {
            self.tabs
                .get(*id)
                .map(|t| w::split_path(t.path()).0.to_string())
                .unwrap_or_default()
        };
        let dirty = self.tabs.dirty_ids().len();
        let files = if dirty == 1 { "file has" } else { "files have" };

        // `safe` keeps the user's work; `danger` drops or rewrites something.
        let (title, body, safe, danger) = match &confirm {
            Confirm::DiscardFile { path, status } => (
                format!("Discard changes to {}?", w::split_path(path).0),
                if *status == GitFileStatus::Untracked {
                    "This new file will be deleted. This cannot be undone.".to_string()
                } else {
                    "Your changes will be lost. This cannot be undone.".to_string()
                },
                None,
                "Discard",
            ),
            Confirm::RevertCommit { hash, subject } => (
                "Revert this commit?".to_string(),
                format!(
                    "This makes a new commit that undoes {} ({subject}).",
                    hash.chars().take(7).collect::<String>()
                ),
                Some("Revert"),
                "",
            ),
            Confirm::CloseTab(id) => (
                format!("Save changes to {}?", tab_name(id)),
                "Your edits will be lost if you don't save them.".to_string(),
                Some("Save"),
                "Don't Save",
            ),
            Confirm::ReloadTab(id) => (
                format!("Reload {} from disk?", tab_name(id)),
                "Your unsaved edits will be lost.".to_string(),
                None,
                "Reload",
            ),
            Confirm::OverwriteFile(id) => (
                format!("{} changed on disk", tab_name(id)),
                "Another program changed this file after you opened it. Saving replaces that version with yours."
                    .to_string(),
                None,
                "Overwrite",
            ),
            Confirm::OpenWorkspace(_) => (
                "Save changes before opening another folder?".to_string(),
                format!("{dirty} {files} unsaved edits."),
                Some("Save All"),
                "Don't Save",
            ),
            Confirm::Quit => (
                "Save changes before quitting?".to_string(),
                format!("{dirty} {files} unsaved edits."),
                Some("Save All"),
                "Don't Save",
            ),
        };

        let mut cancel = ctx.input(|i| i.key_pressed(Key::Escape));
        let mut pick: Option<bool> = None;
        egui::Modal::new(Id::new("confirm"))
            .frame(
                Frame::popup(&ctx.style())
                    .rounding(10.0)
                    .inner_margin(Margin::same(20.0)),
            )
            .show(ctx, |ui| {
                ui.set_width(400.0);
                ui.label(RichText::new(title).size(16.0).color(theme::TEXT_STRONG));
                ui.add_space(8.0);
                ui.label(RichText::new(body).color(theme::TEXT));
                ui.add_space(20.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if let Some(label) = safe {
                        if w::filled_button(ui, label, theme::ACCENT, theme::ACCENT_HOVER).clicked()
                        {
                            pick = Some(true);
                        }
                    }
                    if !danger.is_empty() {
                        let clicked = if safe.is_some() {
                            w::plain_button(ui, danger).clicked()
                        } else {
                            w::filled_button(ui, danger, theme::DANGER, theme::DANGER_HOVER)
                                .clicked()
                        };
                        if clicked {
                            pick = Some(false);
                        }
                    }
                    cancel |= w::plain_button(ui, "Cancel").clicked();
                });
            });

        if cancel {
            self.confirm = None;
            return;
        }
        let Some(save_first) = pick else { return };
        self.confirm = None;
        match confirm {
            Confirm::DiscardFile { path, status } => {
                let r = self.repo.discard_file(&path, status);
                self.git_op(ctx, r.map(|_| Some(format!("Discarded changes to {path}"))));
                self.explorer.refresh();
                self.tabs.sync_files_with_disk();
            }
            Confirm::RevertCommit { hash, .. } => {
                let r = self.repo.revert_commit(&hash);
                self.git_op(ctx, r.map(Some));
            }
            Confirm::CloseTab(id) => {
                if !save_first || self.save_tab(ctx, id, false) {
                    self.tabs.close_discarding(id);
                }
            }
            Confirm::ReloadTab(id) => self.reload_tab(id),
            Confirm::OverwriteFile(id) => {
                self.save_tab(ctx, id, true);
            }
            Confirm::OpenWorkspace(dir) => {
                if !save_first || self.save_all(ctx) {
                    self.open_workspace(ctx, dir);
                }
            }
            Confirm::Quit => {
                if !save_first || self.save_all(ctx) {
                    self.quit_confirmed = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
    }

    fn draw_toast(&mut self, ctx: &egui::Context) {
        let Some(toast) = &self.toast else { return };
        let life = Duration::from_secs(if toast.is_error { 10 } else { 4 });
        let age = toast.shown_at.elapsed();
        if age >= life {
            self.toast = None;
            return;
        }
        ctx.request_repaint_after(life - age);

        let (glyph, color) = if toast.is_error {
            (icon::WARNING_CIRCLE, theme::GIT_DELETED)
        } else {
            (icon::CHECK_CIRCLE, theme::GIT_ADDED)
        };
        let mut dismiss = false;
        egui::Area::new(Id::new("toast"))
            .order(egui::Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, vec2(-14.0, -36.0))
            .show(ctx, |ui| {
                Frame::none()
                    .fill(theme::BG_POPUP)
                    .stroke(theme::stroke(1.0, theme::BORDER_INPUT))
                    .rounding(8.0)
                    .shadow(ui.visuals().popup_shadow)
                    .inner_margin(Margin::symmetric(12.0, 8.0))
                    .show(ui, |ui| {
                        ui.set_max_width(420.0);
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(16.0, 22.0), Sense::hover());
                            w::paint_icon(ui.painter(), r.center(), glyph, 17.0, color);
                            ui.add_space(4.0);
                            let text = RichText::new(&toast.text).color(theme::TEXT);
                            ui.add(egui::Label::new(text).wrap());
                            if w::icon_button(ui, icon::X, "Dismiss").clicked() {
                                dismiss = true;
                            }
                        });
                    });
            });
        if dismiss {
            self.toast = None;
        }
    }
}

impl TwigbirdApp {
    /// Draws the window and does what the user asked for.
    pub fn show(&mut self, ctx: &egui::Context) {
        self.process_bg_messages(ctx);
        // Before anything is drawn: the status bar also shows something about the text.
        let ready = self.tabs.make_room();
        if let Some(target) = self.tabs.next_diff() {
            self.trigger_diff(ctx, target);
        }
        if let Some(tab) = self.tabs.active() {
            Arc::make_mut(&mut self.highlighter).switch_to(tab.path());
        }

        let mut actions = Vec::new();
        self.handle_shortcuts(ctx, &mut actions);
        self.draw_title_bar(ctx, &mut actions);
        self.draw_status_bar(ctx, &mut actions);
        self.draw_activity_bar(ctx, &mut actions);
        self.draw_sidebar(ctx, &mut actions);
        self.draw_editor_area(ctx, ready, &mut actions);
        self.draw_quick_open(ctx, &mut actions);
        self.draw_confirm(ctx);
        self.draw_toast(ctx);

        for action in actions {
            self.apply(ctx, action);
            ctx.request_repaint();
        }
        self.guard_quit(ctx);
    }
}

// ---- Helpers ------------------------------------------------------------

fn activity_button(ui: &mut Ui, glyph: &str, tip: &str, active: bool, count: usize) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(48.0, 46.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, active, tip));
    let painter = ui.painter();
    let color = if active || resp.hovered() {
        theme::TEXT_STRONG
    } else {
        theme::TEXT_MUTED
    };
    if active {
        let bar = Rect::from_min_size(rect.min, vec2(2.0, rect.height()));
        painter.rect_filled(bar, 0.0, theme::ACCENT);
    }
    w::paint_icon(painter, rect.center(), glyph, 23.0, color);
    if count > 0 {
        let text = if count > 99 {
            "99+".to_string()
        } else {
            count.to_string()
        };
        let galley = painter.layout_no_wrap(text, theme::ui_font(9.5), Color32::WHITE);
        let size = vec2((galley.size().x + 7.0).max(15.0), 15.0);
        let pill = Rect::from_center_size(rect.center() + vec2(10.0, 9.0), size);
        painter.rect(
            pill,
            7.5,
            theme::ACCENT,
            theme::stroke(1.5, theme::BG_SHELL),
        );
        painter.galley(pill.center() - galley.size() / 2.0, galley, Color32::WHITE);
    }
    resp.on_hover_text(tip).clicked()
}

/// The part of a long list that is in sight.
struct VisibleRows {
    shown: std::ops::Range<usize>,
    count: usize,
}

/// Leaves room for the rows above the ones in sight. Those should be drawn next.
fn visible_rows(ui: &mut Ui, count: usize) -> VisibleRows {
    let (top, clip) = (ui.cursor().top(), ui.clip_rect());
    let row = |y: f32| ((y - top) / theme::LIST_ROW).max(0.0);
    let first = (row(clip.top()).floor() as usize).min(count);
    let end = (row(clip.bottom()).ceil() as usize).clamp(first, count);
    ui.add_space(first as f32 * theme::LIST_ROW);
    ui.skip_ahead_auto_ids(first);
    VisibleRows {
        shown: first..end,
        count,
    }
}

impl VisibleRows {
    /// Leaves room for the rows below.
    fn end(self, ui: &mut Ui) {
        let rest = self.count - self.shown.end;
        ui.add_space(rest as f32 * theme::LIST_ROW);
        ui.skip_ahead_auto_ids(rest);
    }
}

/// Row with a file icon, its name and its folder. `right` paints the right side
/// and returns where the text has to stop.
fn file_row(
    ui: &mut Ui,
    path: &str,
    caret: Option<bool>,
    indent: f32,
    right: impl FnOnce(&Ui, &egui::Response) -> f32,
) -> egui::Response {
    let resp = w::list_row(ui, theme::LIST_ROW, false, path);
    let rect = resp.rect;
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let max_x = right(ui, &resp);
    let y = rect.center().y;
    let painter = ui.painter();
    let (name, dir) = w::split_path(path);

    let mut x = rect.left() + PAD + indent;
    if let Some(open) = caret {
        let glyph = if open {
            icon::CARET_DOWN
        } else {
            icon::CARET_RIGHT
        };
        w::paint_icon(painter, pos2(x, y), glyph, 11.0, theme::TEXT);
        x += 6.0;
    }
    let (glyph, color) = w::file_icon(name);
    w::paint_icon(painter, pos2(x + 9.0, y), glyph, 16.0, color);
    let end = w::paint_text(
        painter,
        pos2(x + 24.0, y),
        max_x,
        Text::new(name, 13.0, theme::TEXT),
    );
    w::paint_text(
        painter,
        pos2(end + 7.0, y),
        max_x,
        Text::new(dir, 11.5, theme::TEXT_MUTED),
    );
    resp
}

fn plural(count: usize, word: &str) -> String {
    if count == 1 {
        word.to_string()
    } else {
        format!("{word}s")
    }
}

fn hint(ui: &mut Ui, text: &str) {
    hint_at(ui, 0.0, text);
}

fn hint_at(ui: &mut Ui, indent: f32, text: &str) {
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), theme::LIST_ROW), Sense::hover());
    w::paint_text(
        ui.painter(),
        pos2(rect.left() + PAD + indent, rect.center().y),
        rect.right() - 8.0,
        Text::new(text, 12.0, theme::TEXT_MUTED),
    );
}

/// A menu under `anchor`, right-aligned with it.
fn popup_menu(ui: &Ui, id: Id, anchor: Rect, width: f32, add: impl FnOnce(&mut Ui)) {
    if !ui.memory(|m| m.is_popup_open(id)) {
        return;
    }
    let area = egui::Area::new(id)
        .order(egui::Order::Foreground)
        .fixed_pos(pos2(anchor.right(), anchor.bottom() + 4.0))
        .pivot(Align2::RIGHT_TOP)
        .constrain(true)
        .show(ui.ctx(), |ui| {
            Frame::none()
                .fill(theme::BG_POPUP)
                .stroke(theme::stroke(1.0, theme::BORDER_INPUT))
                .rounding(6.0)
                .shadow(ui.visuals().popup_shadow)
                .inner_margin(Margin::same(4.0))
                .show(ui, |ui| {
                    ui.set_width(width - 8.0);
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    add(ui);
                });
        });
    let (escape, clicked, pos) = ui.input(|i| {
        (
            i.key_pressed(Key::Escape),
            i.pointer.any_click(),
            i.pointer.interact_pos(),
        )
    });
    let on_anchor = pos.is_some_and(|p| anchor.contains(p) && !area.response.rect.contains(p));
    if escape || (clicked && !on_anchor) {
        ui.memory_mut(|m| m.close_popup());
    }
}

fn menu_item(ui: &mut Ui, enabled: bool, glyph: &str, label: &str, tip: &str) -> bool {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), sense);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    if enabled && (resp.hovered() || resp.has_focus()) {
        ui.painter().rect_filled(rect, 4.0, theme::BG_SELECTED);
    }
    let color = if enabled {
        theme::TEXT
    } else {
        theme::TEXT_DISABLED
    };
    let y = rect.center().y;
    w::paint_icon(
        ui.painter(),
        pos2(rect.left() + 14.0, y),
        glyph,
        14.0,
        color,
    );
    w::paint_text(
        ui.painter(),
        pos2(rect.left() + 28.0, y),
        rect.right() - 6.0,
        Text::new(label, 13.0, color),
    );
    let resp = if tip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tip)
    };
    enabled && resp.clicked()
}

/// The matching line with the match itself highlighted. Long prefixes are cut
/// so the match stays visible.
fn match_preview(found: &TextMatch) -> LayoutJob {
    let plain = theme::ui_format(12.5, theme::TEXT_MUTED);
    let marked = TextFormat {
        background: theme::MATCH_MARK,
        color: theme::TEXT_STRONG,
        ..plain.clone()
    };
    let line = found.line_text.as_str();
    let (start, end) = (found.match_start, found.match_end);
    let mut job = LayoutJob::default();
    let (Some(before), Some(hit), Some(after)) =
        (line.get(..start), line.get(start..end), line.get(end..))
    else {
        // The match is in the part of a very long line that was cut off.
        job.append(line.trim(), 0.0, plain);
        return job;
    };
    let before = before.trim_start();
    let skip = before.chars().count().saturating_sub(24);
    if skip > 0 {
        job.append("…", 0.0, plain.clone());
    }
    let tail: String = before.chars().skip(skip).collect();
    job.append(&tail, 0.0, plain.clone());
    job.append(hit, 0.0, marked);
    job.append(after.trim_end(), 0.0, plain);
    job
}

/// `HEAD -> main, tag: v1, origin/main` becomes `main`, `v1`, `origin/main`.
fn ref_names(refs: &str) -> Vec<String> {
    refs.split(',')
        .map(str::trim)
        .map(|r| r.strip_prefix("HEAD -> ").unwrap_or(r))
        .map(|r| r.strip_prefix("tag: ").unwrap_or(r))
        .filter(|r| !r.is_empty())
        .map(str::to_string)
        .collect()
}

fn ref_pill(painter: &egui::Painter, left_center: egui::Pos2, max_x: f32, name: &str) -> f32 {
    let galley = painter.layout_no_wrap(name.to_string(), theme::ui_font(10.5), Color32::WHITE);
    let rect = Rect::from_min_size(
        left_center - vec2(0.0, 7.5),
        vec2(galley.size().x + 12.0, 15.0),
    );
    if rect.right() > max_x {
        return left_center.x - 5.0;
    }
    painter.rect_filled(rect, 7.5, theme::ACCENT.gamma_multiply(0.75));
    painter.galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
    rect.right()
}

/// Shown instead of the editor while no folder is open. Returns true if the
/// button was clicked.
fn draw_open_folder(ui: &mut Ui, logo: &egui::TextureHandle) -> bool {
    let center = ui.max_rect().center();
    paint_logo(ui, logo, center - vec2(0.0, 70.0));
    paint_message(
        ui,
        center,
        "No folder is open",
        "Open a project folder to see its files and Git changes.",
    );
    let button = Rect::from_center_size(center + vec2(0.0, 66.0), vec2(150.0, 32.0));
    let builder = egui::UiBuilder::new()
        .max_rect(button)
        .layout(Layout::centered_and_justified(egui::Direction::TopDown));
    let clicked = ui
        .allocate_new_ui(builder, |ui| {
            w::filled_button(ui, "Open Folder", theme::ACCENT, theme::ACCENT_HOVER).clicked()
        })
        .inner;
    ui.painter().text(
        center + vec2(0.0, 100.0),
        Align2::CENTER_CENTER,
        ui.ctx().format_shortcut(&KEY_OPEN_FOLDER),
        theme::ui_font(12.0),
        theme::TEXT_MUTED,
    );
    clicked
}

fn paint_logo(ui: &Ui, logo: &egui::TextureHandle, center: egui::Pos2) {
    let rect = Rect::from_center_size(center, Vec2::splat(88.0));
    let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    ui.painter().image(logo.id(), rect, whole, Color32::WHITE);
}

fn draw_welcome(ui: &mut Ui, logo: &egui::TextureHandle) {
    let center = ui.max_rect().center();
    paint_logo(ui, logo, center - vec2(0.0, 104.0));
    let painter = ui.painter();

    let rows = [
        ("Go to File", KEY_QUICK_OPEN),
        ("Search in Files", KEY_SEARCH),
        ("Source Control", KEY_GIT),
        ("Open Folder", KEY_OPEN_FOLDER),
    ];
    for (i, (label, key)) in rows.iter().enumerate() {
        let y = center.y - 20.0 + i as f32 * 30.0;
        painter.text(
            pos2(center.x - 10.0, y),
            Align2::RIGHT_CENTER,
            label,
            theme::ui_font(13.0),
            theme::TEXT_MUTED,
        );
        let keys = painter.layout_no_wrap(
            ui.ctx().format_shortcut(key),
            theme::ui_font(12.0),
            theme::TEXT,
        );
        let cap = Rect::from_min_size(
            pos2(center.x + 10.0, y - 10.0),
            vec2(keys.size().x + 14.0, 20.0),
        );
        painter.rect(
            cap,
            4.0,
            theme::BG_INPUT,
            theme::stroke(1.0, theme::BORDER_INPUT),
        );
        painter.galley(cap.center() - keys.size() / 2.0, keys, theme::TEXT);
    }
}

fn draw_notice(ui: &mut Ui, glyph: &str, title: &str, detail: &str) {
    let center = ui.available_rect_before_wrap().center();
    w::paint_icon(
        ui.painter(),
        center - vec2(0.0, 44.0),
        glyph,
        40.0,
        theme::TEXT_DISABLED,
    );
    paint_message(ui, center, title, detail);
}

fn paint_message(ui: &Ui, center: egui::Pos2, title: &str, detail: &str) {
    let painter = ui.painter();
    painter.text(
        center,
        Align2::CENTER_CENTER,
        title,
        theme::ui_font(15.0),
        theme::TEXT,
    );
    painter.text(
        center + vec2(0.0, 24.0),
        Align2::CENTER_CENTER,
        detail,
        theme::ui_font(12.5),
        theme::TEXT_MUTED,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starting_at_the_top_of_the_disk_opens_no_folder() {
        let dir = |s: &str| Some(PathBuf::from(s));
        // Double-click in Finder.
        assert_eq!(start_folder(None, dir("/"), &[]), None);
        assert_eq!(start_folder(None, None, &[]), None);
        // Started from a terminal inside a project.
        assert_eq!(
            start_folder(None, dir("/a/project"), &[]),
            dir("/a/project")
        );
        // A folder that was asked for always wins, even the whole disk.
        assert_eq!(start_folder(dir("/a/repo"), dir("/"), &[]), dir("/a/repo"));
        assert_eq!(start_folder(dir("/"), dir("/a/project"), &[]), dir("/"));
    }

    #[test]
    fn starting_in_a_windows_system_folder_opens_no_folder() {
        let dir = |p: &str| Some(PathBuf::from(p));
        let system = [PathBuf::from("/Apps/Twigbird")];
        assert_eq!(start_folder(None, dir("/apps/twigbird"), &system), None);
        // Anything else still opens, and so does a folder that was asked for.
        let inside = dir("/Apps/Twigbird/project");
        assert_eq!(start_folder(None, inside.clone(), &system), inside);
        let asked = dir("/Apps/Twigbird");
        assert_eq!(start_folder(asked.clone(), None, &system), asked);
    }

    #[test]
    fn reading_files_does_not_refresh_the_app() {
        use notify::event::{AccessKind, AccessMode, EventKind, ModifyKind};
        let event = |kind| Event::new(kind).add_path("/repo/src/main.rs".into());
        let opened = EventKind::Access(AccessKind::Open(AccessMode::Any));
        assert!(!needs_refresh(&event(opened)));
        assert!(needs_refresh(&event(EventKind::Modify(ModifyKind::Any))));
    }

    #[test]
    fn git_housekeeping_does_not_refresh_the_app() {
        for noise in [
            "/repo/.git/index.lock",
            "/repo/.git/objects/ab/12",
            r"C:\repo\.git\index.lock",
            r"C:/repo\.git\objects\ab\12",
            r"C:\repo\.git\logs\HEAD",
        ] {
            assert!(is_git_noise(Path::new(noise)), "{noise}");
        }
        for change in [
            "/repo/.git/HEAD",
            r"C:\repo\.git\index",
            r"C:\repo\src\main.rs",
            r"C:\repo\Cargo.lock",
        ] {
            assert!(!is_git_noise(Path::new(change)), "{change}");
        }
    }

    #[test]
    fn ref_names_are_cleaned_up() {
        assert_eq!(
            ref_names("HEAD -> main, tag: v1.0, origin/main"),
            ["main", "v1.0", "origin/main"]
        );
        assert!(ref_names("").is_empty());
    }

    #[test]
    fn match_preview_survives_cut_off_and_non_ascii_lines() {
        let found = |line: &str, start, end| TextMatch {
            line_number: 1,
            line_text: line.to_string(),
            match_start: start,
            match_end: end,
        };
        assert_eq!(
            match_preview(&found("   let x = 1;", 7, 8)).text,
            "let x = 1;"
        );
        assert_eq!(match_preview(&found("short...", 300, 310)).text, "short...");
        // Offsets inside a multi-byte character must not panic.
        assert_eq!(match_preview(&found("é é", 1, 2)).text, "é é");
    }

    /// Clicks and types around for a while in large files, which come and go from memory.
    #[test]
    fn nothing_gets_lost_while_switching_between_large_files() {
        use std::process::Command;
        let dir = tempfile::TempDir::new().unwrap();
        let names = ["a.rs", "b.rs", "c.txt", "d.md", "small.rs"];
        for (i, name) in names.iter().enumerate() {
            let lines = if i == 4 { 5 } else { 30_000 };
            let text = "let größe = 1; // some code\n".repeat(lines);
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let git = |args: &[&str]| {
            let git = Command::new("git").arg("-C").arg(dir.path()).args(args).output();
            assert!(git.unwrap().status.success());
        };
        git(&["init", "-q"]);
        git(&["add", "a.rs", "small.rs"]);
        std::fs::write(dir.path().join("a.rs"), "new\n".repeat(30_000)).unwrap();

        let ctx = egui::Context::default();
        let mut app = TwigbirdApp::new(&ctx, Some(dir.path().to_path_buf()));
        let mut seed = 3u32;
        let mut random = |below: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as usize % below
        };
        let mut texts: std::collections::HashMap<u64, String> = Default::default();
        for step in 0..400 {
            let modifiers = [Modifiers::NONE, Modifiers::COMMAND, Modifiers::SHIFT][random(3)];
            let key = [Key::Backspace, Key::Enter, Key::A, Key::Z, Key::ArrowUp, Key::End];
            let mut events = Vec::new();
            match random(4) {
                0 => events.push(egui::Event::Text("ö".into())),
                1 => events.push(egui::Event::Key {
                    key: key[random(key.len())],
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }),
                2 => events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Page,
                    delta: vec2(0.0, random(9) as f32 - 4.0),
                    modifiers: Modifiers::NONE,
                }),
                _ => events.push(egui::Event::PointerMoved(pos2(700.0, 300.0))),
            }
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 700.0))),
                time: Some(step as f64 * 0.02),
                modifiers,
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.show(ctx));

            if let Some(tab) = app.tabs.active_mut() {
                let id = tab.id;
                if let Some(file) = tab.as_file_mut() {
                    file.bring_back().unwrap();
                    texts.insert(id, file.text().as_str().to_owned());
                }
            }
            if step % 4 == 0 {
                let path = names[random(names.len())].to_owned();
                let target = DiffTarget::Unstaged { path: path.clone(), old_path: None };
                let (line, pin) = (Some(random(30_000)), true);
                let action = match (random(6), app.tabs.active_id()) {
                    (0, _) => Action::OpenDiff { target, pin },
                    (1 | 2, Some(id)) => Action::ToggleEdit(id),
                    (3, _) => Action::SetDiffMode(DiffViewMode::Inline),
                    _ => Action::OpenFile { path, line, pin },
                };
                app.apply(&ctx, action);
            }
            for (id, text) in &texts {
                if let Some(file) = app.tabs.get_mut(*id).and_then(|tab| tab.as_file_mut()) {
                    if random(20) == 0 {
                        file.bring_back().unwrap();
                        assert!(file.text().as_str() == text, "{} in step {step}", file.rel_path);
                    }
                }
            }
        }
        assert!(app.tabs.dirty_ids().len() > 1, "the test edited too little");
    }
}
