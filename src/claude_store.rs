//! Reads Claude Code's conversation store on a machine.
//! This is the only module that knows Claude Code's file format.

use crate::machine::{LineFilter, Machine};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Where Claude Code keeps conversations, relative to the home folder.
pub const PROJECTS_DIR: &str = ".claude/projects";

/// A project's memory folder, inside its folder under `PROJECTS_DIR`.
/// `MEMORY.md` in it is Claude's index of the other files.
pub const MEMORY_DIR: &str = "memory";

/// The memory index. `sai` never changes it on the target.
pub const MEMORY_INDEX: &str = "MEMORY.md";

/// Where `sai` keeps archived conversations, relative to the home folder.
/// Same layout as `PROJECTS_DIR`. Claude does not look here, so archived
/// conversations do not appear in `claude --resume`.
pub const ARCHIVE_DIR: &str = ".local/share/sai/archive";

/// Where Claude Code records running sessions, one `<pid>.json` each.
pub const SESSIONS_DIR: &str = ".claude/sessions";

/// How many characters of a prompt to keep.
const PROMPT_LEN: usize = 200;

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
    /// The title was set by `/rename` or by Claude, not taken from the first prompt.
    pub titled: bool,
    pub modified: SystemTime,
    pub size: u64,
    /// Path of the `.jsonl` file, relative to the home folder.
    pub file: PathBuf,
    /// The first prompt the user typed.
    pub first_prompt: Option<String>,
    /// The last prompt the user typed: where the conversation left off.
    pub last_prompt: Option<String>,
    /// Number of prompts the user typed.
    pub prompt_count: usize,
    /// Number of assistant replies that contain text.
    pub reply_count: usize,
    /// Open in a running Claude right now.
    pub open: bool,
    /// Archived by `sai`: the files are under `ARCHIVE_DIR`.
    pub archived: bool,
}

impl Session {
    /// The sidecar folder (subagent transcripts, tool results), next to the
    /// `.jsonl` file. It may not exist.
    pub fn sidecar(&self) -> PathBuf {
        self.file.with_extension("")
    }
}

/// Claude's folder name for a project path: every character that is not
/// an ASCII letter or digit becomes `-`.
pub fn encode_project_path(path: &str) -> String {
    path.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// List every conversation on the machine, archived ones included, newest first.
pub fn list_sessions(machine: &dyn Machine) -> io::Result<Vec<Session>> {
    let open = open_sessions(machine)?;
    let mut sessions = Vec::new();
    list_in(
        machine,
        Path::new(PROJECTS_DIR),
        false,
        &open,
        &mut sessions,
    )?;
    list_in(machine, Path::new(ARCHIVE_DIR), true, &open, &mut sessions)?;
    sessions.sort_by_key(|s| std::cmp::Reverse(s.modified));
    Ok(sessions)
}

/// The lines `parse` needs: titles and user prompts, without tool results.
/// Replies are only counted. On a remote machine this runs as grep there,
/// so only these lines cross the network. Local and remote use the same
/// rule, so a machine looks the same either way.
fn summary_filter() -> LineFilter {
    LineFilter {
        keep_any: vec![
            r#""type":"user""#,
            r#""type":"custom-title""#,
            r#""type":"ai-title""#,
        ],
        drop_any: vec![r#""tool_use_id""#, r#""type":"assistant""#],
        // An assistant line with a text block: a reply, not only tool calls.
        count_all: vec![r#""type":"assistant""#, r#""type":"text""#],
    }
}

fn list_in(
    machine: &dyn Machine,
    root: &Path,
    archived: bool,
    open: &HashSet<String>,
    sessions: &mut Vec<Session>,
) -> io::Result<()> {
    // First list every conversation file, then read them all in one go.
    let mut found = Vec::new();
    for dir in machine.list_dir(root)?.into_iter().filter(|d| d.is_dir) {
        let dir_path = root.join(&dir.name);
        for file in machine.list_dir(&dir_path)? {
            if !file.is_dir && file.name.ends_with(".jsonl") {
                found.push((dir.name.clone(), dir_path.join(&file.name), file));
            }
        }
    }
    let paths: Vec<PathBuf> = found.iter().map(|(_, p, _)| p.clone()).collect();
    let summaries = machine.filter_lines(&paths, &summary_filter())?;
    // Real folders found for Claude folder names, looked up at most once each.
    let mut folders: HashMap<String, Option<String>> = HashMap::new();
    for ((dir_name, path, file), summary) in found.into_iter().zip(summaries) {
        let id = file.name.trim_end_matches(".jsonl");
        let mut info = parse(&summary.lines);
        info.reply_count = summary.count;
        let project_path = project_path(machine, &info.cwds, &dir_name, &mut folders);
        let titled = info.custom_title.is_some() || info.ai_title.is_some();
        sessions.push(Session {
            id: id.to_string(),
            project_path,
            project_dir: dir_name.clone(),
            title: info
                .custom_title
                .or(info.ai_title)
                .or_else(|| {
                    info.first_prompt
                        .as_ref()
                        .map(|p| p.chars().take(PROMPT_TITLE_LEN).collect())
                })
                .unwrap_or_else(|| "(empty conversation)".to_string()),
            titled,
            modified: file.modified,
            size: file.size,
            file: path,
            first_prompt: info.first_prompt,
            last_prompt: info.last_prompt,
            prompt_count: info.prompt_count,
            reply_count: info.reply_count,
            open: open.contains(id),
            archived,
        });
    }
    Ok(())
}

/// Ids of the sessions open in a running Claude.
///
/// Claude writes `<pid>.json` for each running session. A file counts only if
/// its process is alive and started at the recorded time, so a reused pid
/// does not count.
pub fn open_sessions(machine: &dyn Machine) -> io::Result<HashSet<String>> {
    let dir = Path::new(SESSIONS_DIR);
    let mut open = HashSet::new();
    for entry in machine.list_dir(dir)? {
        let Some(pid) = entry
            .name
            .strip_suffix(".json")
            .and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(text) = machine.read_to_string(&dir.join(&entry.name)) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(id) = v.get("sessionId").and_then(Value::as_str) else {
            continue;
        };
        let start = v.get("procStart").and_then(Value::as_str);
        if machine.process_alive(pid, start) {
            open.insert(id.to_string());
        }
    }
    Ok(open)
}

/// The real project path of a conversation filed under `dir_name`.
///
/// A conversation can have many `cwd` values: Claude changes directory, a
/// conversation can be continued in another project, and a transferred one
/// still carries the paths of where it came from. The project is the `cwd`
/// whose encoding is the folder name. If none matches, it is the folder on
/// the machine whose encoding is the folder name. If there is none, the first
/// `cwd`. Without any `cwd`, the folder name decoded, which is lossy.
fn project_path(
    machine: &dyn Machine,
    cwds: &[String],
    dir_name: &str,
    folders: &mut HashMap<String, Option<String>>,
) -> String {
    if let Some(cwd) = cwds.iter().find(|c| encode_project_path(c) == dir_name) {
        return cwd.clone();
    }
    let found = folders
        .entry(dir_name.to_string())
        .or_insert_with(|| find_folder(machine, dir_name));
    found
        .clone()
        .or_else(|| cwds.first().cloned())
        .unwrap_or_else(|| dir_name.replace('-', "/"))
}

/// The existing folder whose encoding is `dir_name`, found by listing one
/// folder per level from `/`. The encoding is lossy (`my-app` and `my/app`
/// look the same), so a name that does not fit leads back a step.
fn find_folder(machine: &dyn Machine, dir_name: &str) -> Option<String> {
    fn walk(machine: &dyn Machine, base: &Path, rest: &str, depth: usize) -> Option<String> {
        if depth > 64 {
            return None;
        }
        for entry in machine.list_dir(base).ok()? {
            if !entry.is_dir {
                continue;
            }
            let encoded = encode_project_path(&entry.name);
            let path = base.join(&entry.name);
            if rest == encoded {
                return Some(path.to_string_lossy().into_owned());
            }
            if let Some(next) = rest
                .strip_prefix(&encoded)
                .and_then(|r| r.strip_prefix('-'))
                && let Some(found) = walk(machine, &path, next, depth + 1)
            {
                return Some(found);
            }
        }
        None
    }
    walk(machine, Path::new("/"), dir_name.strip_prefix('-')?, 0)
}

#[derive(Default)]
struct ParsedInfo {
    /// Every distinct `cwd`, in order of first appearance.
    cwds: Vec<String>,
    custom_title: Option<String>,
    ai_title: Option<String>,
    first_prompt: Option<String>,
    last_prompt: Option<String>,
    prompt_count: usize,
    reply_count: usize,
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
            Some("user") => {
                if let Some(p) = user_prompt(&v) {
                    info.prompt_count += 1;
                    if info.first_prompt.is_none() {
                        info.first_prompt = Some(p.clone());
                    }
                    info.last_prompt = Some(p);
                }
            }
            _ => {}
        }
    }
    info
}

/// Conversations on a machine that hold `phrase` in what the user typed or
/// in Claude's reply text, ignoring case. Tool calls, tool output, thinking
/// and harness lines do not count. With `archived`, `sai`'s archive is
/// searched too. One `Hit` per conversation file, in the order found.
pub fn search(machine: &dyn Machine, phrase: &str, archived: bool) -> io::Result<Vec<Hit>> {
    let phrase = phrase.trim();
    if phrase.is_empty() {
        return Ok(Vec::new());
    }
    let mut dirs = vec![PathBuf::from(PROJECTS_DIR)];
    if archived {
        dirs.push(PathBuf::from(ARCHIVE_DIR));
    }
    let needle = phrase.to_lowercase();
    let mut hits: Vec<Hit> = Vec::new();
    for (file, line) in machine.grep(&dirs, phrase)? {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let (by_user, texts) = match v.get("type").and_then(Value::as_str) {
            Some("user") => (true, user_texts(&v)),
            Some("assistant") => (false, reply_texts(&v)),
            _ => continue,
        };
        for text in texts {
            let Some(snippet) = snippet(text, &needle) else {
                continue;
            };
            let snippet = Snippet {
                by_user,
                text: snippet,
            };
            match hits.iter_mut().find(|h| h.file == file) {
                Some(hit) => hit.snippets.push(snippet),
                None => hits.push(Hit {
                    file: file.clone(),
                    snippets: vec![snippet],
                }),
            }
        }
    }
    Ok(hits)
}

/// One conversation that matched a search.
#[derive(Debug, Clone)]
pub struct Hit {
    /// The conversation file, relative to home.
    pub file: PathBuf,
    pub snippets: Vec<Snippet>,
}

/// A piece of text around one match.
#[derive(Debug, Clone)]
pub struct Snippet {
    /// Typed by the user, else written by Claude.
    pub by_user: bool,
    /// One line, with the match in it.
    pub text: String,
}

/// How many characters a snippet keeps before and after the match.
const SNIPPET_BEFORE: usize = 60;
const SNIPPET_AFTER: usize = 140;

/// The text around the first match of `needle` (lowercase), on one line,
/// or `None` if the text does not hold it.
fn snippet(text: &str, needle: &str) -> Option<String> {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = one_line.chars().collect();
    let lower: Vec<char> = chars.iter().flat_map(|c| c.to_lowercase()).collect();
    let needle: Vec<char> = needle.chars().collect();
    // Lowercasing can change the length of some letters; then show the start.
    let at = if lower.len() == chars.len() {
        lower
            .windows(needle.len())
            .position(|w| w == needle.as_slice())?
    } else if one_line
        .to_lowercase()
        .contains(&needle.iter().collect::<String>())
    {
        0
    } else {
        return None;
    };
    let start = at.saturating_sub(SNIPPET_BEFORE);
    let end = (at + needle.len() + SNIPPET_AFTER).min(chars.len());
    let mut out: String = chars[start..end].iter().collect();
    if start > 0 {
        out.insert(0, '…');
    }
    if end < chars.len() {
        out.push('…');
    }
    Some(out)
}

/// Every piece of text the user typed on a user line. Tool results, meta
/// lines, compact summaries and harness text (starting with `<`) are left out.
fn user_texts(v: &Value) -> Vec<&str> {
    let flag = |k: &str| v.get(k).and_then(Value::as_bool) == Some(true);
    if flag("isMeta") || flag("isCompactSummary") {
        return Vec::new();
    }
    let typed = |t: &&str| {
        let t = t.trim();
        !t.is_empty() && !t.starts_with('<') && !t.starts_with("[Request interrupted")
    };
    match v.get("message").and_then(|m| m.get("content")) {
        Some(Value::String(s)) => [s.as_str()].into_iter().filter(typed).collect(),
        Some(Value::Array(items)) => items
            .iter()
            .filter(|i| i.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|i| i.get("text").and_then(Value::as_str))
            .filter(typed)
            .collect(),
        _ => Vec::new(),
    }
}

/// The reply text of an assistant line: its `text` blocks, not tool calls
/// or thinking.
fn reply_texts(v: &Value) -> Vec<&str> {
    match v.get("message").and_then(|m| m.get("content")) {
        Some(Value::Array(items)) => items
            .iter()
            .filter(|i| i.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|i| i.get("text").and_then(Value::as_str))
            .collect(),
        Some(Value::String(s)) => vec![s.as_str()],
        _ => Vec::new(),
    }
}

/// The text the user typed, or `None` for tool results, meta lines and commands.
fn user_prompt(v: &Value) -> Option<String> {
    // Meta lines and the summary Claude writes when it compacts are not prompts.
    let flag = |k: &str| v.get(k).and_then(Value::as_bool) == Some(true);
    if flag("isMeta") || flag("isCompactSummary") {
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
    // Slash commands and other harness text start with a tag;
    // interrupt notes start with "[Request interrupted".
    if text.is_empty() || text.starts_with('<') || text.starts_with("[Request interrupted") {
        return None;
    }
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(one_line.chars().take(PROMPT_LEN).collect())
}
