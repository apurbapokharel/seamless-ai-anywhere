//! This computer's ssh public keys, and removing them from a machine's
//! `~/.ssh/authorized_keys`.

use crate::machine::Machine;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const AUTHORIZED_KEYS: &str = ".ssh/authorized_keys";

/// One public key: the base64 key itself and its comment.
#[derive(Debug, Clone, PartialEq)]
pub struct PublicKey {
    pub blob: String,
    pub comment: String,
}

/// The public keys in `~/.ssh/*.pub` on this computer.
pub fn local_keys(local: &dyn Machine) -> Vec<PublicKey> {
    let dir = Path::new(".ssh");
    let mut keys = Vec::new();
    for entry in local.list_dir(dir).unwrap_or_default() {
        if entry.is_dir || !entry.name.ends_with(".pub") {
            continue;
        }
        let Ok(text) = local.read_to_string(&dir.join(&entry.name)) else {
            continue;
        };
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            if let (Some(_kind), Some(blob)) = (fields.next(), fields.next()) {
                keys.push(PublicKey {
                    blob: blob.to_string(),
                    comment: fields.collect::<Vec<_>>().join(" "),
                });
            }
        }
    }
    keys
}

/// Whether an `authorized_keys` line holds one of `keys`. The key is matched
/// exactly, wherever it is on the line (a line may start with options),
/// and comments do not count.
fn holds(line: &str, keys: &[PublicKey]) -> bool {
    let line = line.trim();
    !line.starts_with('#')
        && line
            .split_whitespace()
            .any(|field| keys.iter().any(|k| k.blob == field))
}

/// The lines of `text` that hold one of `keys`.
pub fn matching_lines(text: &str, keys: &[PublicKey]) -> Vec<String> {
    text.lines()
        .filter(|l| holds(l, keys))
        .map(str::to_string)
        .collect()
}

/// `text` without the lines that hold one of `keys`. Every other line is
/// kept exactly as it was.
pub fn without_keys(text: &str, keys: &[PublicKey]) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if !holds(line, keys) {
            out.push_str(line);
        }
    }
    out
}

/// Remove `keys` from the machine's `authorized_keys`, after copying it to
/// `authorized_keys.sai-backup-<time>`. Returns the backup path.
pub fn remove_from(m: &dyn Machine, keys: &[PublicKey]) -> io::Result<PathBuf> {
    let path = Path::new(AUTHORIZED_KEYS);
    let text = m.read_to_string(path)?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let backup = PathBuf::from(format!("{AUTHORIZED_KEYS}.sai-backup-{secs}"));
    m.write(&backup, &text)?;
    m.write(path, &without_keys(&text, keys))?;
    Ok(backup)
}
