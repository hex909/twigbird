use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::git::GitFileStatus;

#[derive(Debug, Clone)]
pub struct TreeNode {
    pub name: String,
    pub rel_path: String,
    pub full_path: PathBuf,
    pub is_dir: bool,
    pub children: Option<Vec<TreeNode>>,
}

#[derive(Debug, Clone)]
pub struct FlatTreeRow {
    pub name: String,
    pub rel_path: String,
    pub full_path: PathBuf,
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

    pub fn flatten(&self, filter: &str) -> Vec<FlatTreeRow> {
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
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();

        if name == ".git" {
            continue;
        }
        if !show_hidden && name.starts_with('.') {
            continue;
        }

        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let rel_path = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");

        nodes.push(TreeNode {
            name,
            rel_path,
            full_path: path,
            is_dir,
            children: None,
        });
    }

    nodes.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    nodes
}

fn load_node_children(
    root: &Path,
    nodes: &mut [TreeNode],
    target_rel: &str,
    show_hidden: bool,
) -> bool {
    for node in nodes {
        if node.is_dir && node.rel_path == target_rel {
            if node.children.is_none() {
                node.children = Some(read_dir_children(root, &node.full_path, show_hidden));
            }
            return true;
        }
        if node.is_dir && target_rel.starts_with(&format!("{}/", node.rel_path)) {
            if node.children.is_none() {
                node.children = Some(read_dir_children(root, &node.full_path, show_hidden));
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
        if node.is_dir && expanded.contains(&node.rel_path) {
            let mut children = read_dir_children(root, &node.full_path, show_hidden);
            refresh_expanded_children(root, &mut children, expanded, show_hidden);
            node.children = Some(children);
        }
    }
}

fn flatten_nodes(
    nodes: &[TreeNode],
    expanded: &HashSet<String>,
    depth: usize,
    filter_lower: &str,
    out: &mut Vec<FlatTreeRow>,
) {
    for node in nodes {
        let is_expanded = node.is_dir && expanded.contains(&node.rel_path);
        let matches = filter_lower.is_empty()
            || node.name.to_lowercase().contains(filter_lower)
            || node.rel_path.to_lowercase().contains(filter_lower);

        if matches || is_expanded {
            out.push(FlatTreeRow {
                name: node.name.clone(),
                rel_path: node.rel_path.clone(),
                full_path: node.full_path.clone(),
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
}
