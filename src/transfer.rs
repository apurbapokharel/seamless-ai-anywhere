//! Transfer: put a conversation into a project folder on a machine (the same
//! one or another), and decide by content, never by clocks, what to do.

use crate::claude_store::{ARCHIVE_DIR, PROJECTS_DIR, Session, encode_project_path, open_sessions};
use crate::machine::Machine;
use crate::ops::{OpError, move_conversation, moved};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// How many characters of the first prompt name an untitled kept-both copy.
const MOVEFROM_PROMPT_LEN: usize = 40;

/// Suffix of the files `sai` puts on the target before they replace the old copy.
const INCOMING: &str = "sai-incoming";

/// How the source copy of a conversation relates to the target copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The target has no copy: copy it.
    New,
    /// The target's lines are a prefix of the source's: replace, no question.
    Newer,
    /// The source's lines are a prefix of the target's: ask before replacing.
    Older,
    /// The same lines: nothing to do.
    Identical,
    /// Neither holds the other: keep both.
    Diverged,
}

/// Compare two copies of a conversation by their lines. A conversation file
/// only grows, so a copy whose lines start the other's is the older one.
pub fn compare(source: &[u8], target: &[u8]) -> Verdict {
    let (s, t) = (lines(source), lines(target));
    if s == t {
        Verdict::Identical
    } else if s.starts_with(&t) {
        Verdict::Newer
    } else if t.starts_with(&s) {
        Verdict::Older
    } else {
        Verdict::Diverged
    }
}

fn lines(bytes: &[u8]) -> Vec<&[u8]> {
    let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if bytes.is_empty() {
        return Vec::new();
    }
    bytes.split(|&b| b == b'\n').collect()
}

/// What a transfer of one conversation will do.
#[derive(Debug, Clone)]
pub struct Plan {
    pub session: Session,
    /// The project folder on the target, for example `/home/apu/Work/app`.
    pub target_project: String,
    /// Where the conversation goes on the target, relative to home.
    pub target_file: PathBuf,
    pub verdict: Verdict,
}

/// What a transfer did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    Copied,
    /// The old target copy was archived and replaced.
    Replaced,
    /// The target already had the same conversation.
    Same,
    /// Both kept; the incoming copy got this new session id.
    KeptBoth(String),
}

/// Decide what transferring `session` from `source` into `target_project`
/// on `target` will do. Nothing is changed.
pub fn plan(
    source: &dyn Machine,
    session: &Session,
    target: &dyn Machine,
    target_project: &str,
) -> Result<Plan, OpError> {
    decide(source, session, target, target_project).map(|(plan, _)| plan)
}

/// The plan, and the source bytes it was decided on.
fn decide(
    source: &dyn Machine,
    session: &Session,
    target: &dyn Machine,
    target_project: &str,
) -> Result<(Plan, Vec<u8>), OpError> {
    if session.archived {
        return Err(OpError::WrongState("it is archived; restore it first"));
    }
    // A conversation open in Claude may be written while it is copied.
    if open_sessions(source)?.contains(&session.id) {
        return Err(OpError::Open);
    }
    let target_file = Path::new(PROJECTS_DIR)
        .join(encode_project_path(target_project))
        .join(format!("{}.jsonl", session.id));
    let bytes = source.read(&session.file)?;
    let verdict = if target.exists(&target_file) {
        compare(&bytes, &target.read(&target_file)?)
    } else {
        Verdict::New
    };
    if matches!(verdict, Verdict::Newer | Verdict::Older) {
        if open_sessions(target)?.contains(&session.id) {
            return Err(OpError::Open);
        }
        check_archive_slot(target, &target_file)?;
    }
    let plan = Plan {
        session: session.clone(),
        target_project: target_project.to_string(),
        target_file,
        verdict,
    };
    Ok((plan, bytes))
}

/// A replaced target is archived first. If the archive already holds a copy
/// of it, that copy may only be replaced when every line of it is still in
/// the target, so the archive never loses a line.
fn check_archive_slot(target: &dyn Machine, target_file: &Path) -> Result<(), OpError> {
    let archived = moved(target_file, PROJECTS_DIR, ARCHIVE_DIR)?;
    if !target.exists(&archived) {
        return Ok(());
    }
    let verdict = compare(&target.read(target_file)?, &target.read(&archived)?);
    if matches!(verdict, Verdict::Newer | Verdict::Identical) {
        Ok(())
    } else {
        Err(OpError::Io(io::Error::other(format!(
            "the archive on {} holds a different copy of it; restore or delete that first",
            target.name()
        ))))
    }
}

/// Carry out a plan. The decision is made again from the files as they are
/// now; if it changed, nothing is done. An older source replaces the target
/// only with `replace_older`.
pub fn execute(
    source: &dyn Machine,
    planned: &Plan,
    target: &dyn Machine,
    replace_older: bool,
) -> Result<Done, OpError> {
    execute_with(source, planned, target, replace_older, &|_| {})
}

/// `execute`, calling `on_bytes` with the size of each file as it lands.
pub fn execute_with(
    source: &dyn Machine,
    planned: &Plan,
    target: &dyn Machine,
    replace_older: bool,
    on_bytes: &dyn Fn(u64),
) -> Result<Done, OpError> {
    let (plan, bytes) = decide(source, &planned.session, target, &planned.target_project)?;
    if plan.verdict != planned.verdict {
        return Err(OpError::WrongState("it changed since the plan; try again"));
    }
    let session = &plan.session;
    let sidecar_to = plan.target_file.with_extension("");
    match plan.verdict {
        Verdict::Identical => Ok(Done::Same),
        Verdict::New => {
            if target.exists(&sidecar_to) {
                return Err(OpError::WrongState(
                    "the target has a sidecar folder for it but no conversation file",
                ));
            }
            // The file last: the conversation appears only when it is complete.
            copy_tree(
                source,
                &session.sidecar(),
                target,
                &sidecar_to,
                None,
                on_bytes,
            )?;
            target.write_bytes(&plan.target_file, &bytes)?;
            on_bytes(bytes.len() as u64);
            Ok(Done::Copied)
        }
        Verdict::Older if !replace_older => Err(OpError::WrongState(
            "the target has a newer copy; confirm to replace it",
        )),
        Verdict::Newer | Verdict::Older => {
            replace(source, &plan, &bytes, target, on_bytes)?;
            Ok(Done::Replaced)
        }
        Verdict::Diverged => keep_both(source, &plan, &bytes, target, on_bytes).map(Done::KeptBoth),
    }
}

/// Move: carry out the plan as a copy, check that the target holds every
/// line of the source, then archive the source. If the copy is not
/// complete, the source is left where it is.
pub fn execute_move(
    source: &dyn Machine,
    planned: &Plan,
    target: &dyn Machine,
    replace_older: bool,
) -> Result<Done, OpError> {
    execute_move_with(source, planned, target, replace_older, &|_| {})
}

/// `execute_move`, calling `on_bytes` with the size of each file as it lands.
pub fn execute_move_with(
    source: &dyn Machine,
    planned: &Plan,
    target: &dyn Machine,
    replace_older: bool,
    on_bytes: &dyn Fn(u64),
) -> Result<Done, OpError> {
    let session = &planned.session;
    if source.name() == target.name() && planned.target_file == session.file {
        return Err(OpError::WrongState("it is already in that folder"));
    }
    let done = execute_with(source, planned, target, replace_older, on_bytes)?;
    let mut expected = source.read(&session.file)?;
    let target_file = match &done {
        Done::KeptBoth(id) => {
            expected = replace_all(
                &expected,
                format!(r#""sessionId":"{}""#, session.id).as_bytes(),
                format!(r#""sessionId":"{id}""#).as_bytes(),
            );
            planned.target_file.with_file_name(format!("{id}.jsonl"))
        }
        _ => planned.target_file.clone(),
    };
    let landed = target.read(&target_file)?;
    // Every source line, in order, at the start of the target.
    if !matches!(
        compare(&expected, &landed),
        Verdict::Identical | Verdict::Older
    ) {
        return Err(OpError::WrongState(
            "the copy on the target is not complete; the original was kept",
        ));
    }
    crate::ops::archive(source, session).map_err(|e| {
        OpError::Io(io::Error::other(format!(
            "copied, but the original was not archived: {e}"
        )))
    })?;
    Ok(done)
}

/// Put the source next to the target first, then archive the target, then
/// move the source into its place.
fn replace(
    source: &dyn Machine,
    plan: &Plan,
    bytes: &[u8],
    target: &dyn Machine,
    on_bytes: &dyn Fn(u64),
) -> Result<(), OpError> {
    let id = &plan.session.id;
    let file = &plan.target_file;
    let sidecar = file.with_extension("");
    let file_in = incoming(file);
    let sidecar_in = incoming(&sidecar);
    // Leftovers of an earlier transfer that stopped halfway.
    for path in [&file_in, &sidecar_in] {
        if target.exists(path) {
            target.remove(path)?;
        }
    }
    let staged = copy_tree(
        source,
        &plan.session.sidecar(),
        target,
        &sidecar_in,
        None,
        on_bytes,
    )
    .and_then(|()| target.write_bytes(&file_in, bytes))
    .map(|()| on_bytes(bytes.len() as u64));
    let archived = staged.map_err(OpError::from).and_then(|()| {
        // An archived copy here holds no line the target lacks (checked in
        // the plan), so it can go.
        let old = moved(file, PROJECTS_DIR, ARCHIVE_DIR)?;
        if target.exists(&old) {
            let old_sidecar = old.with_extension("");
            if target.exists(&old_sidecar) {
                target.remove(&old_sidecar)?;
            }
            target.remove(&old)?;
        }
        move_conversation(target, file, id, PROJECTS_DIR, ARCHIVE_DIR)
    });
    if let Err(e) = archived {
        for path in [&file_in, &sidecar_in] {
            if target.exists(path) {
                let _ = target.remove(path);
            }
        }
        return Err(e);
    }
    if target.exists(&sidecar_in) {
        target.rename(&sidecar_in, &sidecar)?;
    }
    target.rename(&file_in, file)?;
    Ok(())
}

/// Copy the source in under a new session id, with a title that tells the
/// two apart. Only `sessionId` changes, and one title line is appended.
fn keep_both(
    source: &dyn Machine,
    plan: &Plan,
    bytes: &[u8],
    target: &dyn Machine,
    on_bytes: &dyn Fn(u64),
) -> Result<String, OpError> {
    let session = &plan.session;
    let new_id = new_session_id()?;
    let file = plan.target_file.with_file_name(format!("{new_id}.jsonl"));
    let sidecar = file.with_extension("");
    if target.exists(&file) || target.exists(&sidecar) {
        return Err(OpError::WrongState("the new session id is already in use"));
    }
    let ids = (
        format!(r#""sessionId":"{}""#, session.id),
        format!(r#""sessionId":"{new_id}""#),
    );
    let mut out = replace_all(bytes, ids.0.as_bytes(), ids.1.as_bytes());
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let original = if session.titled {
        session.title.clone()
    } else {
        session
            .first_prompt
            .as_deref()
            .unwrap_or("untitled")
            .chars()
            .take(MOVEFROM_PROMPT_LEN)
            .collect()
    };
    let title = format!("sai-movefrom-{}-{original}", source.name());
    let title = serde_json::to_string(&title).map_err(io::Error::other)?;
    out.extend_from_slice(
        format!(r#"{{"type":"custom-title","customTitle":{title},"sessionId":"{new_id}"}}"#)
            .as_bytes(),
    );
    out.push(b'\n');
    let rewrite = (ids.0.as_bytes(), ids.1.as_bytes());
    copy_tree(
        source,
        &session.sidecar(),
        target,
        &sidecar,
        Some(rewrite),
        on_bytes,
    )?;
    target.write_bytes(&file, &out)?;
    on_bytes(bytes.len() as u64);
    Ok(new_id)
}

/// `path` with `.sai-incoming` added to its name.
fn incoming(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(INCOMING);
    PathBuf::from(name)
}

/// Copy folder `from` on `source` to `to` on `target`, every file byte for
/// byte. With `rewrite`, `.jsonl` files have one string replaced by another.
/// A missing `from` copies nothing.
fn copy_tree(
    source: &dyn Machine,
    from: &Path,
    target: &dyn Machine,
    to: &Path,
    rewrite: Option<(&[u8], &[u8])>,
    on_bytes: &dyn Fn(u64),
) -> io::Result<()> {
    if !source.exists(from) {
        return Ok(());
    }
    for entry in source.list_dir(from)? {
        let (from, to) = (from.join(&entry.name), to.join(&entry.name));
        if entry.is_dir {
            copy_tree(source, &from, target, &to, rewrite, on_bytes)?;
            continue;
        }
        let bytes = source.read(&from)?;
        match rewrite {
            Some((old, new)) if entry.name.ends_with(".jsonl") => {
                target.write_bytes(&to, &replace_all(&bytes, old, new))?
            }
            _ => target.write_bytes(&to, &bytes)?,
        }
        on_bytes(bytes.len() as u64);
    }
    Ok(())
}

/// How many bytes transferring `session` copies: its file and sidecar folder.
pub fn transfer_size(source: &dyn Machine, session: &Session) -> u64 {
    fn tree(m: &dyn Machine, dir: &Path) -> u64 {
        m.list_dir(dir)
            .unwrap_or_default()
            .into_iter()
            .map(|e| {
                if e.is_dir {
                    tree(m, &dir.join(&e.name))
                } else {
                    e.size
                }
            })
            .sum()
    }
    session.size + tree(source, &session.sidecar())
}

fn replace_all(bytes: &[u8], old: &[u8], new: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some(i) = rest.windows(old.len()).position(|w| w == old) {
        out.extend_from_slice(&rest[..i]);
        out.extend_from_slice(new);
        rest = &rest[i + old.len()..];
    }
    out.extend_from_slice(rest);
    out
}

/// A random (version 4) UUID, the form Claude uses for session ids.
fn new_session_id() -> io::Result<String> {
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}
