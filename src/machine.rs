//! The `Machine` interface: everything `sai` does to one machine's files.
//!
//! Paths given to a machine are relative to that machine's home folder.

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// One entry in a folder listing.
#[derive(Debug, Clone)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: SystemTime,
}

pub trait Machine {
    /// Display name, for example "local" or a nickname.
    fn name(&self) -> &str;

    /// List the entries of a folder. A missing folder gives an empty list.
    fn list_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>>;

    /// Read a whole file as text.
    fn read_to_string(&self, path: &Path) -> io::Result<String>;
}

/// A machine whose files are on this computer, rooted at a home folder.
/// Tests root it at a temporary folder.
pub struct LocalMachine {
    name: String,
    home: PathBuf,
}

impl LocalMachine {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self {
            name: "local".to_string(),
            home: home.into(),
        }
    }

    fn abs(&self, path: &Path) -> PathBuf {
        self.home.join(path)
    }
}

impl Machine for LocalMachine {
    fn name(&self) -> &str {
        &self.name
    }

    fn list_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        let read = match std::fs::read_dir(self.abs(path)) {
            Ok(r) => r,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        for entry in read {
            let entry = entry?;
            let meta = entry.metadata()?;
            out.push(DirEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                is_dir: meta.is_dir(),
                size: meta.len(),
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            });
        }
        Ok(out)
    }

    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(self.abs(path))
    }
}
