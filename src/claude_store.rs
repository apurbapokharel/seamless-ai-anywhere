//! Reads Claude Code's conversation store on a machine.
//! This is the only module that knows Claude Code's file format.

use crate::machine::Machine;
use serde_json::Value;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Where Claude Code keeps conversations, relative to the home folder.
pub const PROJECTS_DIR: &str = ".claude/projects";

/// How many characters of the first prompt to use as a fallback title.
const PROMPT_TITLE_LEN: usize = 60;

/// One conversation.
#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    /// The real project path, from the conversation's `cwd` values.
    pub project_path: String,
    /// Claude's folder name for the project, for example `-home-apu-Work`.
    pub project_dir: String,
    pub title: String,
    pub modified: SystemTime,
    pub size: u64,
    /// Path of the `.jsonl` file, relative to the home folder.
    pub file: PathBuf,
}

/// Claude's folder name for a project path: every character that is not
/// an ASCII letter or digit becomes `-`.
pub fn encode_project_path(path: &str) -> String {
    path.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// List every conversation on the machine, newest first.
pub fn list_sessions(machine: &dyn Machine) -> io::Result<Vec<Session>> {
    let root = Path::new(PROJECTS_DIR);
    let mut sessions = Vec::new();
    for dir in machine.list_dir(root)?.into_iter().filter(|d| d.is_dir) {
        let dir_path = root.join(&dir.name);
        for file in machine.list_dir(&dir_path)? {
            let Some(id) = file.name.strip_suffix(".jsonl") else {
                continue;
            };
            if file.is_dir {
                continue;
            }
            let path = dir_path.join(&file.name);
            let text = machine.read_to_string(&path)?;
            let info = parse(&text);
            let project_path = project_path(&info.cwds, &dir.name);
            sessions.push(Session {
                id: id.to_string(),
                project_path,
                project_dir: dir.name.clone(),
                title: info
                    .custom_title
                    .or(info.ai_title)
                    .or(info.first_prompt)
                    .unwrap_or_else(|| "(empty conversation)".to_string()),
                modified: file.modified,
                size: file.size,
                file: path,
            });
        }
    }
    sessions.sort_by(|a, b| b.modified.cmp(&a.modified));
    Ok(sessions)
}

/// The real project path of a conversation filed under `dir_name`.
///
/// A conversation can have many `cwd` values: Claude changes directory, and a
/// conversation can be continued in another project. The project is the `cwd`
/// whose encoding is the folder name. If none matches, use the first `cwd`.
/// Without any `cwd`, decode the folder name, which is lossy.
fn project_path(cwds: &[String], dir_name: &str) -> String {
    cwds.iter()
        .find(|c| encode_project_path(c) == dir_name)
        .or(cwds.first())
        .cloned()
        .unwrap_or_else(|| dir_name.replace('-', "/"))
}

#[derive(Default)]
struct ParsedInfo {
    /// Every distinct `cwd`, in order of first appearance.
    cwds: Vec<String>,
    custom_title: Option<String>,
    ai_title: Option<String>,
    first_prompt: Option<String>,
}

fn parse(text: &str) -> ParsedInfo {
    let mut info = ParsedInfo::default();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(cwd) = v.get("cwd").and_then(Value::as_str)
            && !info.cwds.iter().any(|c| c == cwd)
        {
            info.cwds.push(cwd.to_string());
        }
        match v.get("type").and_then(Value::as_str) {
            // The last title wins, because `/rename` can run more than once.
            Some("custom-title") => {
                if let Some(t) = v.get("customTitle").and_then(Value::as_str) {
                    info.custom_title = Some(t.to_string());
                }
            }
            Some("ai-title") => {
                if let Some(t) = v.get("aiTitle").and_then(Value::as_str) {
                    info.ai_title = Some(t.to_string());
                }
            }
            Some("user") if info.first_prompt.is_none() => {
                info.first_prompt = user_prompt(&v);
            }
            _ => {}
        }
    }
    info
}

/// The text the user typed, or `None` for tool results, meta lines and commands.
fn user_prompt(v: &Value) -> Option<String> {
    if v.get("isMeta").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let content = v.get("message")?.get("content")?;
    let text = match content {
        Value::String(s) => s.as_str(),
        Value::Array(items) => items
            .iter()
            .find(|i| i.get("type").and_then(Value::as_str) == Some("text"))?
            .get("text")?
            .as_str()?,
        _ => return None,
    };
    let text = text.trim();
    // Slash commands and other harness text start with a tag.
    if text.is_empty() || text.starts_with('<') {
        return None;
    }
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(one_line.chars().take(PROMPT_TITLE_LEN).collect())
}
