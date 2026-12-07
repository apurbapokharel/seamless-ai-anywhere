//! The `Machine` interface: everything `sai` does to one machine's files.
//!
//! Relative paths given to a machine are relative to its home folder.
//! Absolute paths are paths on the machine itself.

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

/// Which lines of a file to keep, as fixed strings (like `grep -F`).
#[derive(Debug, Clone, Default)]
pub struct LineFilter {
    /// Keep a line that contains any of these...
    pub keep_any: Vec<&'static str>,
    /// ...unless it contains any of these.
    pub drop_any: Vec<&'static str>,
    /// Also count the lines that contain all of these. Empty: count nothing.
    pub count_all: Vec<&'static str>,
}

impl LineFilter {
    pub fn keeps(&self, line: &str) -> bool {
        self.keep_any.iter().any(|p| line.contains(p))
            && !self.drop_any.iter().any(|p| line.contains(p))
    }

    pub fn counts(&self, line: &str) -> bool {
        !self.count_all.is_empty() && self.count_all.iter().all(|p| line.contains(p))
    }
}

/// The kept lines of one file, and how many lines it counted.
#[derive(Debug, Clone, Default)]
pub struct Filtered {
    pub lines: String,
    pub count: usize,
}

pub trait Machine: Send + Sync {
    /// Display name, for example "local" or a nickname.
    fn name(&self) -> &str;

    /// List the entries of a folder. A missing folder gives an empty list.
    fn list_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>>;

    /// Read a whole file, byte for byte.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;

    /// Read a whole file as text.
    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        String::from_utf8(self.read(path)?)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Read many files through a line filter, in one go. The result has one
    /// entry per file, in order. A file that cannot be read gives an empty entry.
    fn filter_lines(&self, files: &[PathBuf], filter: &LineFilter) -> io::Result<Vec<Filtered>>;

    /// Search the conversation files directly inside each project folder of
    /// `dirs` (`<dir>/<project>/<id>.jsonl`, not the sidecar folders) for
    /// lines holding `phrase`, ignoring case. Returns each matching line with
    /// its file, relative to home. A missing folder gives nothing.
    fn grep(&self, dirs: &[PathBuf], phrase: &str) -> io::Result<Vec<(PathBuf, String)>>;

    /// Whether a path exists. An absolute path is a path on the machine;
    /// a relative path is relative to the home folder.
    fn exists(&self, path: &Path) -> bool;

    /// Write a whole file, replacing it if it exists. Creates parent folders.
    /// The new content is written to a temporary file first and then moved
    /// into place, so a crash never leaves a half-written file.
    fn write_bytes(&self, path: &Path, contents: &[u8]) -> io::Result<()>;

    /// Write a whole text file, as `write_bytes`.
    fn write(&self, path: &Path, contents: &str) -> io::Result<()> {
        self.write_bytes(path, contents.as_bytes())
    }

    /// Move a file or folder. Creates the destination's parent folders.
    /// Fails if the destination exists, so nothing is ever overwritten.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Delete a file, or a folder and everything in it.
    fn remove(&self, path: &Path) -> io::Result<()>;

    /// Whether process `pid` is running. When `start` is given, the process
    /// must also have that start time, so a reused pid does not count.
    fn process_alive(&self, pid: u32, start: Option<&str>) -> bool;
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

    /// The same machine under another display name. Tests use it to tell
    /// two fake machines apart.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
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

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(self.abs(path))
    }

    fn exists(&self, path: &Path) -> bool {
        self.abs(path).exists()
    }

    fn filter_lines(&self, files: &[PathBuf], filter: &LineFilter) -> io::Result<Vec<Filtered>> {
        Ok(files
            .iter()
            .map(|f| {
                let mut out = Filtered::default();
                // Lossy, like grep: a bad byte must not hide the whole file.
                let Ok(bytes) = std::fs::read(self.abs(f)) else {
                    return out;
                };
                for line in String::from_utf8_lossy(&bytes).lines() {
                    if filter.keeps(line) {
                        out.lines.push_str(line);
                        out.lines.push('\n');
                    }
                    if filter.counts(line) {
                        out.count += 1;
                    }
                }
                out
            })
            .collect())
    }

    fn grep(&self, dirs: &[PathBuf], phrase: &str) -> io::Result<Vec<(PathBuf, String)>> {
        let needle = phrase.to_lowercase();
        let mut found = Vec::new();
        for dir in dirs {
            for project in self.list_dir(dir)?.into_iter().filter(|e| e.is_dir) {
                let folder = dir.join(&project.name);
                for file in self.list_dir(&folder)? {
                    if file.is_dir || !file.name.ends_with(".jsonl") {
                        continue;
                    }
                    let path = folder.join(&file.name);
                    let Ok(bytes) = std::fs::read(self.abs(&path)) else {
                        continue;
                    };
                    // Lossy, like grep: a bad byte must not hide the whole file.
                    for line in String::from_utf8_lossy(&bytes).lines() {
                        if line.to_lowercase().contains(&needle) {
                            found.push((path.clone(), line.to_string()));
                        }
                    }
                }
            }
        }
        Ok(found)
    }

    fn write_bytes(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        let path = self.abs(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut tmp = path.clone().into_os_string();
        tmp.push(".sai-tmp");
        let tmp = PathBuf::from(tmp);
        write_private(&tmp, contents)?;
        // Keep the permissions of the file being replaced (ssh is strict about them).
        if let Ok(meta) = std::fs::metadata(&path) {
            std::fs::set_permissions(&tmp, meta.permissions())?;
        }
        std::fs::rename(&tmp, &path)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (from, to) = (self.abs(from), self.abs(to));
        if to.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} already exists", to.display()),
            ));
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(from, to)
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        let path = self.abs(path);
        if path.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        }
    }

    fn process_alive(&self, pid: u32, start: Option<&str>) -> bool {
        // Linux: /proc/<pid>/stat holds the start time as field 22.
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            return match start {
                Some(start) => proc_start_time(&stat) == Some(start),
                None => true,
            };
        }
        if Path::new("/proc/self").exists() {
            // /proc works here, so the process is gone.
            return false;
        }
        // macOS and others: `kill -0` checks the pid only.
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
}

/// Write a new file readable only by its owner, as ssh and Claude Code
/// keep theirs.
fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(contents)
}

/// Field 22 (start time) of a `/proc/<pid>/stat` line. Field 2 is the
/// command name in parentheses and can contain spaces, so count from the
/// last `)`.
pub fn proc_start_time(stat: &str) -> Option<&str> {
    let after_name = &stat[stat.rfind(')')? + 1..];
    after_name.split_whitespace().nth(22 - 3)
}
