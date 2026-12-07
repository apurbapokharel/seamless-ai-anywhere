//! Memory copy: the files in a project's memory folder, copied during a
//! transfer when the user asks. New files are copied, identical files are
//! skipped, and for a file that differs the user chooses: keep both (the
//! incoming file is saved as `sai-movefrom-<machine>-<file>`) or keep the
//! target's version. `MEMORY.md` on the target is never changed.

use crate::claude_store::{MEMORY_DIR, MEMORY_INDEX, PROJECTS_DIR, encode_project_path};
use crate::machine::Machine;
use crate::ops::OpError;
use similar::{ChangeTag, TextDiff};
use std::path::{Path, PathBuf};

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
