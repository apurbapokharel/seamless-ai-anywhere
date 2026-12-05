//! Actions on conversations, written against the `Machine` interface.

use crate::claude_store::{ARCHIVE_DIR, PROJECTS_DIR, Session, open_sessions};
use crate::machine::Machine;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum OpError {
    /// The conversation is open in a running Claude.
    Open,
    /// The conversation is not in the state the action needs.
    WrongState(&'static str),
    Io(io::Error),
}

impl fmt::Display for OpError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            OpError::Open => write!(f, "it is open in a running Claude; close it first"),
            OpError::WrongState(why) => write!(f, "{why}"),
            OpError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<io::Error> for OpError {
    fn from(e: io::Error) -> Self {
        OpError::Io(e)
    }
}

/// Move a conversation and its sidecar folder to the archive, so it no
/// longer appears in `claude --resume`.
pub fn archive(machine: &dyn Machine, session: &Session) -> Result<(), OpError> {
    if session.archived {
        return Err(OpError::WrongState("it is already archived"));
    }
    move_conversation(
        machine,
        &session.file,
        &session.id,
        PROJECTS_DIR,
        ARCHIVE_DIR,
    )
}

/// Move an archived conversation and its sidecar folder back to Claude.
pub fn restore(machine: &dyn Machine, session: &Session) -> Result<(), OpError> {
    if !session.archived {
        return Err(OpError::WrongState("it is not archived"));
    }
    move_conversation(
        machine,
        &session.file,
        &session.id,
        ARCHIVE_DIR,
        PROJECTS_DIR,
    )
}

/// Delete a conversation and its sidecar folder for good.
pub fn delete(machine: &dyn Machine, session: &Session) -> Result<(), OpError> {
    // Only ever delete inside Claude's store or the archive.
    let root = if session.archived {
        ARCHIVE_DIR
    } else {
        PROJECTS_DIR
    };
    if !session.file.starts_with(root) || session.file.extension() != Some("jsonl".as_ref()) {
        return Err(OpError::WrongState("it is not a conversation file"));
    }
    if open_sessions(machine)?.contains(&session.id) {
        return Err(OpError::Open);
    }
    let sidecar = session.sidecar();
    if machine.exists(&sidecar) {
        machine.remove(&sidecar)?;
    }
    machine.remove(&session.file)?;
    Ok(())
}

/// Move conversation `file` (with id `id`) and its sidecar folder from one
/// root to the same place under another.
pub(crate) fn move_conversation(
    machine: &dyn Machine,
    file: &Path,
    id: &str,
    from_root: &str,
    to_root: &str,
) -> Result<(), OpError> {
    // Check now, not when the list was loaded: Claude may have started since.
    if open_sessions(machine)?.contains(id) {
        return Err(OpError::Open);
    }
    let file_to = moved(file, from_root, to_root)?;
    let sidecar = file.with_extension("");
    let sidecar_to = moved(&sidecar, from_root, to_root)?;
    // Check both destinations first, so we never move only half.
    for to in [&file_to, &sidecar_to] {
        if machine.exists(to) {
            return Err(OpError::Io(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} already exists", to.display()),
            )));
        }
    }
    machine.rename(file, &file_to)?;
    if machine.exists(&sidecar)
        && let Err(e) = machine.rename(&sidecar, &sidecar_to)
    {
        // Put the file back so the conversation stays whole.
        let _ = machine.rename(&file_to, file);
        return Err(e.into());
    }
    Ok(())
}

/// `path` under `from_root`, rewritten to the same place under `to_root`.
pub(crate) fn moved(path: &Path, from_root: &str, to_root: &str) -> Result<PathBuf, OpError> {
    let rel = path.strip_prefix(from_root).map_err(|_| {
        OpError::Io(io::Error::other(format!(
            "{} is not under {from_root}",
            path.display()
        )))
    })?;
    Ok(Path::new(to_root).join(rel))
}
