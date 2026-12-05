//! The project tree: projects nested by real folder path, with their
//! conversations, and the visible rows for the UI.

use crate::claude_store::Session;
use std::collections::{BTreeMap, HashSet};

/// A folder in the tree. A folder with conversations is a project.
#[derive(Debug, Default)]
pub struct Node {
    /// Label, possibly several folders joined, for example `home/apu/Work`.
    pub label: String,
    /// Full path of this folder.
    pub path: String,
    pub children: Vec<Node>,
    /// Indexes into the session list, newest first.
    pub sessions: Vec<usize>,
}

/// Build the tree from sessions sorted newest first. Archived sessions are
/// left out unless `show_archived`.
pub fn build(sessions: &[Session], show_archived: bool) -> Node {
    #[derive(Default)]
    struct Raw {
        children: BTreeMap<String, Raw>,
        sessions: Vec<usize>,
    }
    let mut root = Raw::default();
    for (i, s) in sessions.iter().enumerate() {
        if s.archived && !show_archived {
            continue;
        }
        let mut node = &mut root;
        for part in s.project_path.split('/').filter(|p| !p.is_empty()) {
            node = node.children.entry(part.to_string()).or_default();
        }
        node.sessions.push(i);
    }

    fn convert(label: String, path: String, raw: Raw) -> Node {
        let mut node = Node {
            label,
            path,
            children: Vec::new(),
            sessions: raw.sessions,
        };
        for (name, child) in raw.children {
            let child_path = format!("{}/{}", node.path.trim_end_matches('/'), name);
            node.children.push(convert(name, child_path, child));
        }
        // A folder with no conversations and a single child is shown on one line.
        while node.sessions.is_empty() && node.children.len() == 1 {
            let child = node.children.pop().expect("one child");
            node.label = if node.label == "/" {
                format!("/{}", child.label)
            } else {
                format!("{}/{}", node.label, child.label)
            };
            node.path = child.path;
            node.children = child.children;
            node.sessions = child.sessions;
        }
        node
    }
    convert("/".to_string(), "/".to_string(), root)
}

/// One visible line of the tree.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Folder {
        depth: usize,
        path: String,
        label: String,
        count: usize,
        expanded: bool,
        /// A project whose folder no longer exists on the machine.
        missing: bool,
    },
    Session {
        depth: usize,
        index: usize,
    },
}

impl Row {
    pub fn depth(&self) -> usize {
        match self {
            Row::Folder { depth, .. } | Row::Session { depth, .. } => *depth,
        }
    }
}

/// Which folders to show.
pub struct View<'a> {
    pub collapsed: &'a HashSet<String>,
    /// Projects whose folder no longer exists.
    pub missing: &'a HashSet<String>,
    /// Show only projects whose folder is missing, and the folders above them.
    pub only_missing: bool,
}

/// The visible rows.
pub fn rows(root: &Node, view: &View) -> Vec<Row> {
    fn has_missing(node: &Node, missing: &HashSet<String>) -> bool {
        missing.contains(&node.path) || node.children.iter().any(|c| has_missing(c, missing))
    }
    fn walk(node: &Node, depth: usize, view: &View, out: &mut Vec<Row>) {
        if view.only_missing && !has_missing(node, view.missing) {
            return;
        }
        let missing = view.missing.contains(&node.path);
        let expanded = !view.collapsed.contains(&node.path);
        out.push(Row::Folder {
            depth,
            path: node.path.clone(),
            label: node.label.clone(),
            count: node.sessions.len(),
            expanded,
            missing,
        });
        if !expanded {
            return;
        }
        // A folder's own conversations come before its subfolders, so they
        // are not mistaken for the last subfolder's.
        if missing || !view.only_missing {
            for &index in &node.sessions {
                out.push(Row::Session {
                    depth: depth + 1,
                    index,
                });
            }
        }
        for child in &node.children {
            walk(child, depth + 1, view, out);
        }
    }
    let mut out = Vec::new();
    walk(root, 0, view, &mut out);
    out
}

/// Paths of all projects (folders with conversations).
pub fn projects(root: &Node) -> Vec<String> {
    fn walk(node: &Node, out: &mut Vec<String>) {
        if !node.sessions.is_empty() {
            out.push(node.path.clone());
        }
        for child in &node.children {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

/// Folders that start collapsed: projects with no subfolders. Their
/// conversations are hidden, so the tree stays short, but no other project is.
pub fn initially_collapsed(root: &Node) -> HashSet<String> {
    fn walk(node: &Node, out: &mut HashSet<String>) {
        if !node.sessions.is_empty() && node.children.is_empty() {
            out.insert(node.path.clone());
        }
        for child in &node.children {
            walk(child, out);
        }
    }
    let mut out = HashSet::new();
    walk(root, &mut out);
    out
}
