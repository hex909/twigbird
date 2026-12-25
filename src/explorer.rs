use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::git::GitFileStatus;

/// More files of one folder are not shown.
const MAX_FILES: usize = 20_000;

#[derive(Debug, Clone)]
pub struct TreeNode {
    /// With "/" between the folders.
    pub rel_path: Box<str>,
    pub is_dir: bool,
    pub children: Option<Vec<TreeNode>>,
}

impl TreeNode {
    pub fn name(&self) -> &str {
        self.rel_path.rsplit('/').next().unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FlatTreeRow<'a> {
    pub name: &'a str,
    pub rel_path: &'a str,
    pub is_dir: bool,
    pub depth: usize,
    pub expanded: bool,
}

#[derive(Debug, Clone)]
pub struct FileExplorer {
    pub root: PathBuf,
    pub root_name: String,
    pub nodes: Vec<TreeNode>,
    pub expanded: HashSet<String>,
    pub show_hidden: bool,
}

impl FileExplorer {
    pub fn new(root: PathBuf) -> Self {
        let root_name = root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("workspace")
            .to_string();
        let mut explorer = Self {
            root,
            root_name,
            nodes: Vec::new(),
            expanded: HashSet::new(),
            show_hidden: true,
        };
        explorer.refresh();
        explorer
    }

    pub fn refresh(&mut self) {
        self.nodes = read_dir_children(&self.root, &self.root, self.show_hidden);
        let expanded = self.expanded.clone();
        refresh_expanded_children(&self.root, &mut self.nodes, &expanded, self.show_hidden);
    }

    pub fn toggle_dir(&mut self, rel_path: &str) {
        if self.expanded.contains(rel_path) {
            self.expanded.remove(rel_path);
        } else {
            self.expanded.insert(rel_path.to_string());
            load_node_children(&self.root, &mut self.nodes, rel_path, self.show_hidden);
        }
    }

    pub fn flatten(&self, filter: &str) -> Vec<FlatTreeRow<'_>> {
        let filter_lower = filter.trim().to_lowercase();
        let mut out = Vec::new();
        flatten_nodes(&self.nodes, &self.expanded, 0, &filter_lower, &mut out);
        out
    }

    pub fn folder_status(
        rel_dir: &str,
        file_map: &HashMap<String, GitFileStatus>,
    ) -> Option<GitFileStatus> {
        let prefix = if rel_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", rel_dir)
        };

        let mut best: Option<GitFileStatus> = None;
        for (path, &status) in file_map {
            if path.starts_with(&prefix) {
                best = Some(match (best, status) {
                    (Some(GitFileStatus::Conflicted), _) | (_, GitFileStatus::Conflicted) => {
                        GitFileStatus::Conflicted
                    }
                    (Some(GitFileStatus::Modified), _) | (_, GitFileStatus::Modified) => {
                        GitFileStatus::Modified
                    }
                    (Some(GitFileStatus::Added), _) | (_, GitFileStatus::Added) => {
                        GitFileStatus::Added
                    }
                    (Some(GitFileStatus::Deleted), _) | (_, GitFileStatus::Deleted) => {
                        GitFileStatus::Deleted
                    }
                    (Some(prev), _) => prev,
                    (None, s) => s,
                });
            }
        }
        best
    }
}

fn read_dir_children(root: &Path, dir: &Path, show_hidden: bool) -> Vec<TreeNode> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut nodes = Vec::new();
    let mut files = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == ".git" || !show_hidden && name.as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        files += usize::from(!is_dir);
        if !is_dir && files > MAX_FILES {
            continue;
        }
        let path = entry.path();
        let rel_path = path.strip_prefix(root).unwrap_or(&path).to_string_lossy();
        let rel_path = match cfg!(windows) {
            true => rel_path.replace('\\', "/"),
            false => rel_path.into_owned(),
        };
        nodes.push(TreeNode {
            rel_path: rel_path.into(),
            is_dir,
            children: None,
        });
    }

    nodes.sort_by_cached_key(|node| (!node.is_dir, node.name().to_lowercase()));
    nodes.shrink_to_fit();
    nodes
}

fn load_node_children(
    root: &Path,
    nodes: &mut [TreeNode],
    target_rel: &str,
    show_hidden: bool,
) -> bool {
    for node in nodes {
        if node.is_dir && *node.rel_path == *target_rel {
            if node.children.is_none() {
                node.children = Some(read_dir_children(root, &root.join(&*node.rel_path), show_hidden));
            }
            return true;
        }
        if node.is_dir && target_rel.starts_with(&format!("{}/", node.rel_path)) {
            if node.children.is_none() {
                node.children = Some(read_dir_children(root, &root.join(&*node.rel_path), show_hidden));
            }
            if let Some(children) = node.children.as_mut() {
                if load_node_children(root, children, target_rel, show_hidden) {
                    return true;
                }
            }
        }
    }
    false
}

fn refresh_expanded_children(
    root: &Path,
    nodes: &mut [TreeNode],
    expanded: &HashSet<String>,
    show_hidden: bool,
) {
    for node in nodes {
        if node.is_dir && expanded.contains(&*node.rel_path) {
            let mut children = read_dir_children(root, &root.join(&*node.rel_path), show_hidden);
            refresh_expanded_children(root, &mut children, expanded, show_hidden);
            node.children = Some(children);
        }
    }
}

fn flatten_nodes<'a>(
    nodes: &'a [TreeNode],
    expanded: &HashSet<String>,
    depth: usize,
    filter_lower: &str,
    out: &mut Vec<FlatTreeRow<'a>>,
) {
    for node in nodes {
        let is_expanded = node.is_dir && expanded.contains(&*node.rel_path);
        let matches = filter_lower.is_empty()
            || node.name().to_lowercase().contains(filter_lower)
            || node.rel_path.to_lowercase().contains(filter_lower);

        if matches || is_expanded {
            out.push(FlatTreeRow {
                name: node.name(),
                rel_path: &node.rel_path,
                is_dir: node.is_dir,
                depth,
                expanded: is_expanded,
            });
        }

        if is_expanded {
            if let Some(children) = &node.children {
                flatten_nodes(children, expanded, depth + 1, filter_lower, out);
            }
        }
    }
    let files = nodes.iter().filter(|node| !node.is_dir).count();
    if files == MAX_FILES {
        out.push(FlatTreeRow {
            name: "More files are not shown",
            rel_path: "",
            is_dir: false,
            depth,
            expanded: false,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn very_full_folders_say_that_they_are_cut() {
        let dir = tempfile::TempDir::new().unwrap();
        for i in 0..MAX_FILES + 5 {
            fs::File::create(dir.path().join(format!("{i}"))).unwrap();
        }
        fs::create_dir(dir.path().join("z")).unwrap();
        let explorer = FileExplorer::new(dir.path().to_path_buf());
        let rows = explorer.flatten("");
        assert_eq!(rows.len(), MAX_FILES + 2);
        assert!(rows[0].is_dir && rows[0].name == "z", "folders are all shown");
        assert_eq!(rows.last().unwrap().rel_path, "");
    }
}
