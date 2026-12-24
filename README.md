<img src="assets/icon.svg" width="96" alt="">

# Twigbird

A lightweight, native Rust desktop application built with `eframe`/`egui` combining a VS Code-style file explorer, fast `.gitignore`-aware search, quick-edit viewer, and Git workbench.

## Install

On a Mac or on Linux, with [Homebrew](https://brew.sh):

```bash
brew install hex909/tap/twigbird
```

Then open a project with `twigbird /path/to/your/repo`, or just `twigbird` inside its folder.

On Windows, download the `windows-x64` file from [Releases](https://github.com/hex909/twigbird/releases/latest), unpack it and start `twigbird.exe`. Windows may warn that it does not know the publisher, because the app is not signed.

Twigbird uses [Git](https://git-scm.com), which has to be installed too.

## Features

- **File Explorer**: Lazy-loaded virtualized directory tree with `.gitignore`-friendly display, file icons, Git status colors/badges (`M`, `A`, `D`, `?`, `U`, a dot on folders), hidden-file toggle, and live filesystem watching.
- **Tabs**: Every open file keeps its own unsaved edits. A single click opens a preview tab (italic title); editing or double-clicking keeps it open. Closing a tab or quitting with unsaved edits asks first.
- **Fast Search**:
  - **Quick Open (`⌘P`)**: Fuzzy file finder powered by `nucleo-matcher`.
  - **Project Search (`⇧⌘F`)**: Case-sensitive/insensitive & regex text search across files respecting `.gitignore`, with click-to-jump.
- **Read & Quick-Edit Viewer**: Syntax-highlighted (`syntect`) virtualized file viewer with one-click toggle to Quick Edit mode and `⌘S` save. If the file changed on disk after you opened it, saving asks before it overwrites.
- **Full Git Workbench (`⇧⌘G`)**:
  - Staged & Unstaged/Untracked file lists with Stage, Unstage, Stage All, Unstage All, and Discard (with confirmation).
  - Commit & Amend box.
  - **Undo & Redo Commits**: `Undo Soft` (`git reset --soft HEAD~1`), `Undo Mixed` (`git reset --mixed HEAD~1`), and `Redo` (restores undone commits via reset/cherry-pick).
  - **Commit History & Revert**: Click any commit to inspect its changed files and diffs, or click `Revert` to safely create an inverse commit.
  - **Side-by-Side & Inline Diff Viewer**: Syntax-highlighted diffs with word-level emphasis.

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| `⌘P` | Go to file |
| `⌘S` | Save |
| `⌘W` | Close tab |
| `⌘O` | Open folder |
| `⇧⌘E` / `⇧⌘F` / `⇧⌘G` | Explorer / Search / Source Control |
| `⌘Enter` | Commit (while typing the message) |

On Linux and Windows, use `Ctrl` instead of `⌘`.

## Build & Run

```bash
cargo run --release -- /path/to/your/repo
```

Without a path, the app opens the folder you start it from. If you double-click the app, it asks you to open a folder.

## License

[MIT](LICENSE)
