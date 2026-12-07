//! Memory copy: the files in a project's memory folder, copied during a
//! transfer when the user asks. New files are copied, identical files are
//! skipped, and for a file that differs the user chooses: keep both (the
//! incoming file is saved as `sai-movefrom-<machine>-<file>`) or keep the
//! target's version, or merge them (with Claude, or by hand in an editor).
//! A merge is saved only after the user saw it and said yes, with both
//! originals archived first. Only a merge changes the target's `MEMORY.md`.

use crate::claude_store::{
    ARCHIVE_DIR, MEMORY_DIR, MEMORY_INDEX, PROJECTS_DIR, encode_project_path,
};
use crate::machine::Machine;
use crate::ops::{OpError, moved};
use similar::{ChangeTag, DiffTag, TextDiff};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

/// How the source copy of a memory file relates to the target's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryVerdict {
    /// The target has no such file: copy it.
    New,
    /// The same bytes: skip.
    Identical,
    /// Different content: the user chooses.
    Differs,
}

/// One memory file of a transfer.
#[derive(Debug, Clone)]
pub struct MemoryFile {
    /// The file name, for example `feedback-style.md`.
    pub name: String,
    /// Where it goes on the target, relative to home.
    pub target_file: PathBuf,
    pub verdict: MemoryVerdict,
    /// The source's content, as it was read for the plan. This is what is
    /// saved, so the user saves exactly what they saw in the diff.
    pub source_bytes: Vec<u8>,
    /// The target's content. Empty for a new file.
    pub target_bytes: Vec<u8>,
}

/// Compare the memory of project folder `source_dir` (Claude's folder name,
/// for example `-home-apu-Work-app`) on `source` with the memory of
/// `target_project` on `target`. Nothing is changed. Only the files directly
/// in the memory folder count; subfolders are left out.
pub fn plan(
    source: &dyn Machine,
    source_dir: &str,
    target: &dyn Machine,
    target_project: &str,
) -> Result<Vec<MemoryFile>, OpError> {
    let from = Path::new(PROJECTS_DIR).join(source_dir).join(MEMORY_DIR);
    let to = Path::new(PROJECTS_DIR)
        .join(encode_project_path(target_project))
        .join(MEMORY_DIR);
    let mut files = Vec::new();
    for entry in source.list_dir(&from)? {
        if entry.is_dir {
            continue;
        }
        let source_bytes = source.read(&from.join(&entry.name))?;
        let target_file = to.join(&entry.name);
        let (verdict, target_bytes) = if target.exists(&target_file) {
            let bytes = target.read(&target_file)?;
            let verdict = if bytes == source_bytes {
                MemoryVerdict::Identical
            } else {
                MemoryVerdict::Differs
            };
            (verdict, bytes)
        } else {
            (MemoryVerdict::New, Vec::new())
        };
        files.push(MemoryFile {
            name: entry.name,
            target_file,
            verdict,
            source_bytes,
            target_bytes,
        });
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(files)
}

/// Copy a new file. Refuses if a file of that name appeared on the target
/// since the plan, so nothing there is overwritten.
pub fn copy_new(file: &MemoryFile, target: &dyn Machine) -> Result<(), OpError> {
    if file.verdict != MemoryVerdict::New {
        return Err(OpError::WrongState("it is not a new file"));
    }
    if target.exists(&file.target_file) {
        return Err(OpError::WrongState(
            "a file of that name appeared on the target; transfer again to compare",
        ));
    }
    target.write_bytes(&file.target_file, &file.source_bytes)?;
    Ok(())
}

/// Keep both: save the incoming file next to the target's as
/// `sai-movefrom-<source machine>-<name>`, replacing an earlier file of that
/// name. The target's own file and `MEMORY.md` are not changed, so Claude
/// does not use the incoming file until it is merged. Returns its path.
pub fn keep_both(
    file: &MemoryFile,
    source_name: &str,
    target: &dyn Machine,
) -> Result<PathBuf, OpError> {
    let name = format!("sai-movefrom-{source_name}-{}", file.name);
    if name == MEMORY_INDEX {
        return Err(OpError::WrongState("that would change MEMORY.md"));
    }
    let path = file.target_file.with_file_name(name);
    target.write_bytes(&path, &file.source_bytes)?;
    Ok(path)
}

/// One line of a diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sign {
    /// In both copies.
    Same,
    /// Only in the target's copy.
    Removed,
    /// Only in the incoming copy.
    Added,
}

/// The line diff from the target's copy (`old`) to the incoming copy (`new`).
pub fn diff(old: &[u8], new: &[u8]) -> Vec<(Sign, String)> {
    let (old, new) = (String::from_utf8_lossy(old), String::from_utf8_lossy(new));
    TextDiff::from_lines(old.as_ref(), new.as_ref())
        .iter_all_changes()
        .map(|c| {
            let sign = match c.tag() {
                ChangeTag::Equal => Sign::Same,
                ChangeTag::Delete => Sign::Removed,
                ChangeTag::Insert => Sign::Added,
            };
            (sign, c.value().trim_end_matches(['\n', '\r']).to_string())
        })
        .collect()
}

/// Save a merge the user said yes to. The target's file must still be the
/// one the user saw. Both originals are archived first, under the target's
/// archive (`<name>.<stamp>` and `sai-movefrom-<source>-<name>.<stamp>`),
/// then the merge replaces the target's file. Returns the archive folder.
pub fn save_merge(
    file: &MemoryFile,
    source_name: &str,
    target: &dyn Machine,
    merged: &[u8],
    stamp: &str,
) -> Result<PathBuf, OpError> {
    if file.verdict != MemoryVerdict::Differs {
        return Err(OpError::WrongState("only a file that differs is merged"));
    }
    let now = if target.exists(&file.target_file) {
        target.read(&file.target_file)?
    } else {
        Vec::new()
    };
    if now != file.target_bytes {
        return Err(OpError::WrongState(
            "the target's file changed since the diff; transfer again",
        ));
    }
    let archived = moved(&file.target_file, PROJECTS_DIR, ARCHIVE_DIR)?;
    let ours = archived.with_file_name(format!("{}.{stamp}", file.name));
    let theirs =
        archived.with_file_name(format!("sai-movefrom-{source_name}-{}.{stamp}", file.name));
    if target.exists(&ours) || target.exists(&theirs) {
        return Err(OpError::WrongState(
            "an archive with this time stamp exists; try again in a second",
        ));
    }
    target.write_bytes(&ours, &file.target_bytes)?;
    target.write_bytes(&theirs, &file.source_bytes)?;
    target.write_bytes(&file.target_file, merged)?;
    Ok(archived.parent().map(Path::to_path_buf).unwrap_or_default())
}

/// The time as `YYYYMMDD-HHMMSS` in UTC, for archive names.
pub fn stamp(now: SystemTime) -> String {
    let secs = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rest) = ((secs / 86400) as i64, secs % 86400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

/// Both copies in one text, with git-style markers around each place they
/// differ, for the user to merge by hand.
pub fn conflict_text(old: &[u8], new: &[u8], old_label: &str, new_label: &str) -> String {
    let (old, new) = (String::from_utf8_lossy(old), String::from_utf8_lossy(new));
    let diff = TextDiff::from_lines(old.as_ref(), new.as_ref());
    let old_lines: Vec<&str> = diff.iter_old_slices().collect();
    let new_lines: Vec<&str> = diff.iter_new_slices().collect();
    let block = |lines: &[&str]| {
        let mut text = lines.concat();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text
    };
    let mut out = String::new();
    for op in diff.ops() {
        let (tag, o, n) = op.as_tag_tuple();
        let (o, n) = (&old_lines[o], &new_lines[n]);
        if tag == DiffTag::Equal {
            out.push_str(&block(o));
        } else {
            out.push_str(&format!("<<<<<<< {old_label}\n"));
            out.push_str(&block(o));
            out.push_str("=======\n");
            out.push_str(&block(n));
            out.push_str(&format!(">>>>>>> {new_label}\n"));
        }
    }
    out
}

/// Whether a hand merge still has markers left. `=======` alone is not
/// counted: Markdown uses it to underline a heading.
pub fn has_markers(text: &[u8]) -> bool {
    String::from_utf8_lossy(text)
        .lines()
        .any(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> "))
}

/// Ask Claude, on this computer, to merge the two copies. Claude gets no
/// tools, so it cannot touch any file, and the run is not saved as a
/// conversation. Returns the merged text; nothing is saved here.
pub fn merge_with_claude(
    name: &str,
    target_name: &str,
    target_bytes: &[u8],
    source_name: &str,
    source_bytes: &[u8],
) -> io::Result<Vec<u8>> {
    let prompt = format!(
        "Merge two versions of the Claude Code memory file `{name}` into one file.\n\
         Keep every fact from both versions. When both say the same thing, keep it once. \
         When they disagree, keep both statements. Keep the file's format \
         (front matter, Markdown, one line per entry in an index).\n\
         Reply with only the merged file content: no code fence, no explanation.\n\n\
         === Version on {target_name} ===\n{}\n=== Version from {source_name} ===\n{}\n",
        String::from_utf8_lossy(target_bytes),
        String::from_utf8_lossy(source_bytes),
    );
    let mut child = Command::new("claude")
        .args(["-p", "--tools", "", "--no-session-persistence"])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => io::Error::other("claude is not installed (not on PATH)"),
            _ => e,
        })?;
    child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(prompt.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let first = err.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        return Err(io::Error::other(format!("claude failed: {first}")));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut text = text.trim();
    // Drop a code fence around the whole reply, if Claude added one.
    if text.starts_with("```") && text.ends_with("```") && text.len() > 6 {
        let inner = &text[3..text.len() - 3];
        text = inner
            .split_once('\n')
            .map_or("", |(_, rest)| rest)
            .trim_end();
    }
    if text.is_empty() {
        return Err(io::Error::other("claude replied with nothing"));
    }
    Ok(format!("{text}\n").into_bytes())
}
