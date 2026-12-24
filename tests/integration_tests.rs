use std::fs;
use std::path::Path;
use std::process::Command;

use twigbird::diff::{compute_diff, LineKind};
use twigbird::explorer::FileExplorer;
use twigbird::git::{GitFileStatus, GitRepo, UndoMode, UndoRecord};
use twigbird::search::{collect_project_files, fuzzy_match_files, search_text, SearchParams};
use tempfile::TempDir;

fn init_test_repo() -> (TempDir, GitRepo) {
    let dir = TempDir::new().expect("create tempdir");
    let p = dir.path();

    run_git(p, &["init", "-b", "main"]);
    run_git(p, &["config", "user.name", "Test User"]);
    run_git(p, &["config", "user.email", "test@example.com"]);

    fs::write(p.join("README.md"), "# Twigbird Test\nline 2\n").unwrap();
    fs::create_dir_all(p.join("src")).unwrap();
    fs::write(p.join("src/lib.rs"), "pub fn hello() -> &'static str {\n    \"hello\"\n}\n").unwrap();

    run_git(p, &["add", "."]);
    run_git(p, &["commit", "-m", "initial commit"]);

    let repo = GitRepo::new(p.to_path_buf());
    (dir, repo)
}

fn run_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git command");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn test_git_status_staged_unstaged_untracked_and_diffs() {
    let (dir, repo) = init_test_repo();
    let root = dir.path();

    // Modify tracked file and stage it, then modify again in worktree
    fs::write(
        root.join("src/lib.rs"),
        "pub fn hello() -> &'static str {\n    \"hi\"\n}\n",
    )
    .unwrap();
    repo.stage_file("src/lib.rs").unwrap();

    fs::write(
        root.join("src/lib.rs"),
        "pub fn hello() -> &'static str {\n    \"hey world\"\n}\n",
    )
    .unwrap();

    // Add untracked file
    fs::write(root.join("notes.txt"), "todo item\n").unwrap();

    let status = repo.status().unwrap();
    assert!(status.is_repo);
    assert_eq!(status.branch, "main");
    assert_eq!(status.staged.len(), 1);
    assert_eq!(status.staged[0].path, "src/lib.rs");
    assert_eq!(status.staged[0].status, GitFileStatus::Modified);

    assert_eq!(status.unstaged.len(), 2);
    assert!(status
        .unstaged
        .iter()
        .any(|f| f.path == "src/lib.rs" && f.status == GitFileStatus::Modified));
    assert!(status
        .unstaged
        .iter()
        .any(|f| f.path == "notes.txt" && f.status == GitFileStatus::Untracked));

    let staged_diff = repo.diff_staged("src/lib.rs", None);
    assert_eq!(staged_diff.additions, 1);
    assert_eq!(staged_diff.deletions, 1);

    let unstaged_diff = repo.diff_unstaged("src/lib.rs", None);
    assert_eq!(unstaged_diff.additions, 1);
    assert_eq!(unstaged_diff.deletions, 1);
}

#[test]
fn test_undo_soft_mixed_redo_and_revert_commits() {
    let (dir, repo) = init_test_repo();
    let root = dir.path();

    // Make commit #2
    fs::write(root.join("feature.txt"), "v1\n").unwrap();
    repo.stage_file("feature.txt").unwrap();
    repo.commit("add feature", false).unwrap();

    let commits = repo.commits(10).unwrap();
    assert_eq!(commits.len(), 2);
    assert_eq!(commits[0].subject, "add feature");

    // Undo Soft -> commit removed from HEAD, feature.txt remains staged
    let mut redo_stack: Vec<UndoRecord> = Vec::new();
    repo.undo_last_commit(UndoMode::Soft, &mut redo_stack)
        .unwrap();
    assert_eq!(repo.commits(10).unwrap().len(), 1);
    let st_after_soft = repo.status().unwrap();
    assert_eq!(st_after_soft.staged.len(), 1);
    assert_eq!(st_after_soft.staged[0].path, "feature.txt");

    // Redo -> restores commit #2 cleanly
    repo.redo_last_undone(&mut redo_stack).unwrap();
    let commits_after_redo = repo.commits(10).unwrap();
    assert_eq!(commits_after_redo.len(), 2);
    assert_eq!(commits_after_redo[0].subject, "add feature");
    assert!(repo.status().unwrap().staged.is_empty());

    // Undo Mixed -> commit removed from HEAD, feature.txt becomes untracked/unstaged
    repo.undo_last_commit(UndoMode::Mixed, &mut redo_stack)
        .unwrap();
    assert_eq!(repo.commits(10).unwrap().len(), 1);
    let st_after_mixed = repo.status().unwrap();
    assert!(st_after_mixed.staged.is_empty());
    assert_eq!(st_after_mixed.unstaged.len(), 1);

    // Redo again
    repo.redo_last_undone(&mut redo_stack).unwrap();
    let commits_after_second_redo = repo.commits(10).unwrap();
    assert_eq!(commits_after_second_redo.len(), 2);

    // Revert commit #2 -> creates a 3rd inverse commit
    let target_hash = commits_after_second_redo[0].hash.clone();
    repo.revert_commit(&target_hash).unwrap();
    let commits_after_revert = repo.commits(10).unwrap();
    assert_eq!(commits_after_revert.len(), 3);
    assert!(commits_after_revert[0].subject.starts_with("Revert"));
    assert!(!root.join("feature.txt").exists());
}

/// Git for Windows stores "\n" but writes "\r\n" to disk by default.
#[test]
fn test_windows_line_endings_do_not_mark_the_whole_file() {
    let (dir, repo) = init_test_repo();
    run_git(dir.path(), &["config", "core.autocrlf", "true"]);
    let file = dir.path().join("win.txt");
    fs::write(&file, "one\r\ntwo\r\nthree\r\n").unwrap();
    run_git(dir.path(), &["add", "win.txt"]);
    run_git(dir.path(), &["commit", "-m", "windows file"]);

    fs::write(&file, "one\r\nTWO\r\nthree\r\n").unwrap();
    let diff = repo.diff_unstaged("win.txt", None);
    assert_eq!((diff.additions, diff.deletions), (1, 1));
}

#[test]
fn test_diff_side_by_side_and_word_emphasis() {
    let old = "let alpha = 10;\nlet beta = 20;\n";
    let new = "let alpha = 10;\nlet beta = 99;\nlet gamma = 30;\n";
    let diff = compute_diff("test.rs", "unit", old, new);

    assert_eq!(diff.additions, 2);
    assert_eq!(diff.deletions, 1);
    assert_eq!(diff.side_by_side.len(), 3);

    // Row 1 is the modified line with word-level emphasis on 20 vs 99
    let row1_left = diff.side_by_side[1].left.as_ref().unwrap();
    let row1_right = diff.side_by_side[1].right.as_ref().unwrap();
    assert_eq!(row1_left.kind, LineKind::Removed);
    assert_eq!(row1_right.kind, LineKind::Added);
    assert!(row1_left.segments.iter().any(|s| s.emphasized && s.text.contains("20")));
    assert!(row1_right.segments.iter().any(|s| s.emphasized && s.text.contains("99")));
}

#[test]
fn test_explorer_and_search() {
    let (dir, _repo) = init_test_repo();
    let root = dir.path();

    fs::write(root.join(".gitignore"), "ignored_dir/\n").unwrap();
    fs::create_dir_all(root.join("ignored_dir")).unwrap();
    fs::write(root.join("ignored_dir/secret.txt"), "hello secret\n").unwrap();

    let mut explorer = FileExplorer::new(root.to_path_buf());
    let flat_initial = explorer.flatten("");
    assert!(flat_initial.iter().any(|r| r.name == "src" && r.is_dir));
    assert!(!flat_initial.iter().any(|r| r.name == "lib.rs"));

    explorer.toggle_dir("src");
    let flat_expanded = explorer.flatten("");
    assert!(flat_expanded.iter().any(|r| r.rel_path == "src/lib.rs"));

    let files = collect_project_files(root, 1000);
    assert!(files.contains(&"src/lib.rs".to_string()));
    assert!(!files.contains(&"ignored_dir/secret.txt".to_string()));

    let fuzzy = fuzzy_match_files("slrs", &files, 10);
    assert!(!fuzzy.is_empty());
    assert_eq!(fuzzy[0].rel_path, "src/lib.rs");

    let results = search_text(
        root,
        &SearchParams {
            query: "hello".to_string(),
            case_sensitive: false,
            use_regex: false,
            include_glob: ".rs".to_string(),
        },
    )
    .unwrap();
    assert_eq!(results.total_matches, 2);
    assert_eq!(results.groups.len(), 1);
    assert_eq!(results.groups[0].rel_path, "src/lib.rs");
}
