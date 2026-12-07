//! A machine reached over the system `ssh` binary.
//!
//! Every operation is one `sh` command on the remote side, using only `sh`,
//! `grep`, `stat` and the usual file tools. Commands run with `BatchMode`, so
//! they never prompt: logging in (password, host key) is done once by
//! `login`, with the terminal handed to ssh. After that, ssh connection
//! sharing (ControlMaster) reuses the connection for about 10 minutes.

use crate::machine::{DirEntry, Filtered, LineFilter, Machine, proc_start_time};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, UNIX_EPOCH};

/// Seconds to wait for a machine to answer.
const CONNECT_TIMEOUT: u32 = 5;

/// Marks the start and end of each file's part in `filter_lines` output
/// (octal 036 in the script). It cannot appear in a JSON line.
const SEPARATOR: char = '\u{1e}';

pub struct RemoteMachine {
    alias: String,
}

/// Whether a machine can be used.
#[derive(Debug, Clone, PartialEq)]
pub enum Reach {
    Checking,
    Online,
    /// ssh needs the user: a password, or a new host key to accept.
    NeedsLogin(String),
    Offline(String),
}

impl RemoteMachine {
    pub fn new(alias: impl Into<String>) -> Self {
        Self {
            alias: alias.into(),
        }
    }

    /// The ssh command with connection sharing. The socket is under
    /// `$XDG_RUNTIME_DIR/sai/`, which only this user can open.
    fn ssh(&self) -> Command {
        let mut cmd = Command::new("ssh");
        cmd.args(["-o", "ControlMaster=auto"])
            .arg("-o")
            .arg(format!("ControlPath={}/%C", control_dir().display()))
            .args(["-o", "ControlPersist=10m"])
            .arg("-o")
            .arg(format!("ConnectTimeout={CONNECT_TIMEOUT}"))
            // A connection that stops answering fails in about 15 seconds.
            .args(["-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3"]);
        cmd
    }

    /// Check the machine without prompting. Opens the shared connection.
    pub fn check(&self) -> Reach {
        let out = self
            .ssh()
            .args(["-o", "BatchMode=yes"])
            .arg(&self.alias)
            .arg("true")
            .stdin(Stdio::null())
            .output();
        match out {
            Ok(o) if o.status.success() => Reach::Online,
            Ok(o) => {
                let err = String::from_utf8_lossy(&o.stderr);
                let line = err.lines().last().unwrap_or("").trim().to_string();
                let auth = [
                    "Permission denied",
                    "Host key verification failed",
                    "passphrase",
                ];
                if auth.iter().any(|a| err.contains(a)) {
                    Reach::NeedsLogin(line)
                } else {
                    Reach::Offline(line)
                }
            }
            Err(e) => Reach::Offline(format!("cannot run ssh: {e}")),
        }
    }

    /// Log in with the terminal: ssh may ask for a password or to accept a
    /// host key. The shared connection stays open afterwards. The caller
    /// must hand the terminal over first.
    pub fn login(&self) -> io::Result<bool> {
        println!("sai: connecting to {}…", self.alias);
        let status = self.ssh().arg(&self.alias).arg("true").status()?;
        Ok(status.success())
    }

    /// Open an interactive shell on the machine, through the shared
    /// connection. Returns ssh's exit code: 255 means ssh itself failed.
    /// The caller must hand the terminal over first.
    pub fn shell(&self) -> io::Result<Option<i32>> {
        Ok(self.ssh().arg(&self.alias).status()?.code())
    }

    /// Run `claude --resume <id>` in `project` on the machine, with a
    /// terminal (`ssh -t`). It runs in the user's login shell, so a `claude`
    /// installed in their profile's `PATH` is found. Returns the exit code:
    /// 127 means `claude` was not found, 255 that ssh itself failed.
    /// The caller must hand the terminal over first.
    pub fn resume(&self, project: &str, id: &str) -> io::Result<Option<i32>> {
        let inner = format!(
            "cd {} && exec claude --resume {}",
            quote(project),
            quote(id)
        );
        // `sh -c` first, because the login shell may not be POSIX (fish).
        let remote = format!(
            "sh -c {} sh {}",
            quote(r#"exec "${SHELL:-sh}" -l -c "$1""#),
            quote(&inner)
        );
        Ok(self
            .ssh()
            .arg("-t")
            .arg(&self.alias)
            .arg(remote)
            .status()?
            .code())
    }

    /// Install this computer's public key on the machine with `ssh-copy-id`,
    /// through the shared connection, so no password is asked again.
    /// The caller must hand the terminal over first.
    pub fn copy_key(&self) -> io::Result<bool> {
        println!("sai: ssh-copy-id {}", self.alias);
        let status = Command::new("ssh-copy-id")
            .args(["-o", "ControlMaster=auto"])
            .arg("-o")
            .arg(format!("ControlPath={}/%C", control_dir().display()))
            .arg(&self.alias)
            .status()?;
        Ok(status.success())
    }

    /// Whether key login works on its own, without the shared connection
    /// and without prompting.
    pub fn key_login_works(&self) -> bool {
        Command::new("ssh")
            .args(["-o", "ControlPath=none", "-o", "BatchMode=yes"])
            .arg("-o")
            .arg(format!("ConnectTimeout={CONNECT_TIMEOUT}"))
            .arg(&self.alias)
            .arg("true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// The login methods the server allows, for example `publickey` and
    /// `password`, read from its refusal when keys are not offered. `None`
    /// if the server did not say.
    pub fn auth_methods(&self) -> Option<Vec<String>> {
        let out = Command::new("ssh")
            .args(["-o", "ControlPath=none", "-o", "BatchMode=yes"])
            .args(["-o", "PubkeyAuthentication=no"])
            .arg("-o")
            .arg(format!("ConnectTimeout={CONNECT_TIMEOUT}"))
            .arg(&self.alias)
            .arg("true")
            .stdin(Stdio::null())
            .output()
            .ok()?;
        // "user@host: Permission denied (publickey,password)."
        let err = String::from_utf8_lossy(&out.stderr);
        let start = err.find("Permission denied (")? + "Permission denied (".len();
        let end = start + err[start..].find(')')?;
        Some(err[start..end].split(',').map(str::to_string).collect())
    }

    /// Close the shared connection, if there is one. The next use logs in again.
    pub fn disconnect(&self) -> bool {
        self.ssh()
            .args(["-O", "exit"])
            .arg(&self.alias)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Run `script` with `sh -c` on the machine, with `args` as `$1`, `$2`, …
    fn run(&self, script: &str, args: &[&str], stdin: Option<&[u8]>) -> io::Result<Output> {
        let mut remote = format!("sh -c {} sh", quote(script));
        for arg in args {
            remote.push(' ');
            remote.push_str(&quote(arg));
        }
        let mut child = self
            .ssh()
            .args(["-o", "BatchMode=yes"])
            .arg(&self.alias)
            .arg(remote)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(data) = stdin {
            child.stdin.take().expect("piped").write_all(data)?;
        }
        let out = child.wait_with_output()?;
        // 255 is ssh's own failure, not the command's.
        if out.status.code() == Some(255) {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(io::Error::other(format!(
                "{}: {}",
                self.alias,
                err.lines().last().unwrap_or("ssh failed").trim()
            )));
        }
        Ok(out)
    }

    /// Run and require success.
    fn run_ok(&self, script: &str, args: &[&str], stdin: Option<&[u8]>) -> io::Result<Vec<u8>> {
        let out = self.run(script, args, stdin)?;
        if out.status.success() {
            return Ok(out.stdout);
        }
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let kind = match out.status.code() {
            Some(2) => io::ErrorKind::NotFound,
            Some(17) => io::ErrorKind::AlreadyExists,
            _ => io::ErrorKind::Other,
        };
        Err(io::Error::new(kind, format!("{}: {err}", self.alias)))
    }
}

/// Where the shared-connection sockets live.
pub fn control_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        // macOS has no XDG_RUNTIME_DIR. Keep the path short: sockets are
        // limited to about 100 characters.
        .unwrap_or_else(|| {
            PathBuf::from(format!(
                "/tmp/sai-{}",
                std::env::var("USER").unwrap_or_default()
            ))
        });
    let dir = base.join("sai");
    if !dir.exists() {
        let _ = std::fs::create_dir_all(&dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    dir
}

/// Quote for a POSIX shell: `'…'`, with `'` written as `'\''`.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn path_arg(path: &Path) -> String {
    let s = path.to_string_lossy().into_owned();
    // A relative path is relative to the remote home, where ssh starts.
    if s.is_empty() { ".".to_string() } else { s }
}

/// `stat` prints `size/mtime/type/name` per entry. GNU (`-c`) or BSD (`-f`).
const LIST_DIR: &str = r#"
cd -- "$1" 2>/dev/null || exit 0
shift
for f in * .[!.]* ..?*; do
  if [ -e "$f" ]; then set -- "$@" "$f"; fi
done
[ $# -eq 0 ] && exit 0
if stat -c %s . >/dev/null 2>&1; then
  stat -c '%s/%Y/%F/%n' -- "$@"
else
  stat -f '%z/%m/%HT/%N' -- "$@"
fi
exit 0
"#;

/// `$1` is the phrase, the rest are folders. Only `<dir>/<project>/*.jsonl`.
/// grep exits 1 when nothing matches, which is not an error here.
const GREP: &str = r#"
p=$1; shift
for d in "$@"; do
  [ -d "$d" ] || continue
  find "$d" -mindepth 2 -maxdepth 2 -type f -name '*.jsonl' -exec grep -F -i -H -e "$p" -- {} +
done
exit 0
"#;

const READ: &str = r#"[ -e "$1" ] || exit 2; cat -- "$1""#;

/// The `filter_lines` script: for each file, a line with the separator,
/// the kept lines, and `<separator> <count>`.
fn filter_script(filter: &LineFilter) -> String {
    let patterns = |ps: &[&str]| {
        ps.iter()
            .map(|p| format!("-e {}", quote(p)))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut keep = format!(r#"grep -F {} -- "$f""#, patterns(&filter.keep_any));
    if !filter.drop_any.is_empty() {
        keep.push_str(&format!(" | grep -v -F {}", patterns(&filter.drop_any)));
    }
    let count = match filter.count_all.split_first() {
        None => "echo 0".to_string(),
        Some((first, rest)) => {
            let mut c = format!(r#"grep -F -e {} -- "$f""#, quote(first));
            for p in rest {
                c.push_str(&format!(" | grep -F -e {}", quote(p)));
            }
            c + " | wc -l"
        }
    };
    format!(
        r#"for f in "$@"; do
  printf '\036\n'
  if [ -r "$f" ]; then
    {keep}
    n=$({count})
  else
    n=0
  fi
  printf '\036 %s\n' "$n"
done
exit 0
"#
    )
}

const EXISTS: &str = r#"[ -e "$1" ]"#;

const WRITE: &str = r#"
umask 077
mkdir -p -- "$(dirname -- "$1")" || exit 1
cat > "$1.sai-tmp" || exit 1
if [ -e "$1" ]; then chmod --reference="$1" "$1.sai-tmp" 2>/dev/null; fi
mv -f -- "$1.sai-tmp" "$1"
"#;

const RENAME: &str = r#"
[ -e "$1" ] || exit 2
[ -e "$2" ] && exit 17
mkdir -p -- "$(dirname -- "$2")" || exit 1
mv -- "$1" "$2"
"#;

const REMOVE: &str = r#"[ -e "$1" ] || exit 2; rm -rf -- "$1""#;

/// Prints the stat line, or `gone` if `/proc` works and the pid is not
/// there, or `alive` if only `kill -0` can tell.
const PROCESS: &str = r#"
if [ -r "/proc/$1/stat" ]; then cat "/proc/$1/stat"
elif [ -d /proc/self ]; then echo gone
elif kill -0 "$1" 2>/dev/null; then echo alive
else echo gone
fi
"#;

impl Machine for RemoteMachine {
    fn name(&self) -> &str {
        &self.alias
    }

    fn list_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        let out = self.run_ok(LIST_DIR, &[&path_arg(path)], None)?;
        let text = String::from_utf8_lossy(&out);
        let mut entries = Vec::new();
        for line in text.lines() {
            let mut parts = line.splitn(4, '/');
            let (Some(size), Some(mtime), Some(kind), Some(name)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            entries.push(DirEntry {
                name: name.to_string(),
                is_dir: kind.eq_ignore_ascii_case("directory"),
                size: size.parse().unwrap_or(0),
                modified: UNIX_EPOCH + Duration::from_secs(mtime.parse().unwrap_or(0)),
            });
        }
        Ok(entries)
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.run_ok(READ, &[&path_arg(path)], None)
    }

    fn filter_lines(&self, files: &[PathBuf], filter: &LineFilter) -> io::Result<Vec<Filtered>> {
        let script = filter_script(filter);
        let mut result = Vec::with_capacity(files.len());
        // Batches keep the command line well under the system limit.
        for batch in files.chunks(500) {
            let paths: Vec<String> = batch.iter().map(|p| path_arg(p)).collect();
            let args: Vec<&str> = paths.iter().map(String::as_str).collect();
            let out = self.run_ok(&script, &args, None)?;
            let text = String::from_utf8_lossy(&out);
            let mut current: Option<Filtered> = None;
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix(SEPARATOR) {
                    match current.take() {
                        // `<sep> <count>` ends a file.
                        Some(mut f) => {
                            f.count = rest.trim().parse().unwrap_or(0);
                            result.push(f);
                        }
                        // `<sep>` alone starts one.
                        None => current = Some(Filtered::default()),
                    }
                } else if let Some(f) = current.as_mut() {
                    f.lines.push_str(line);
                    f.lines.push('\n');
                }
            }
        }
        if result.len() != files.len() {
            return Err(io::Error::other(format!(
                "{}: read {} of {} conversations",
                self.alias,
                result.len(),
                files.len()
            )));
        }
        Ok(result)
    }

    fn grep(&self, dirs: &[PathBuf], phrase: &str) -> io::Result<Vec<(PathBuf, String)>> {
        let mut args = vec![phrase.to_string()];
        args.extend(dirs.iter().map(|d| path_arg(d)));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.run_ok(GREP, &args, None)?;
        let text = String::from_utf8_lossy(&out);
        // `grep -H` prints `<file>:<line>`. File names here have no `:`.
        Ok(text
            .lines()
            .filter_map(|l| l.split_once(':'))
            .map(|(file, line)| (PathBuf::from(file), line.to_string()))
            .collect())
    }

    fn exists(&self, path: &Path) -> bool {
        self.run(EXISTS, &[&path_arg(path)], None)
            .is_ok_and(|o| o.status.success())
    }

    fn write_bytes(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        self.run_ok(WRITE, &[&path_arg(path)], Some(contents))
            .map(drop)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.run_ok(RENAME, &[&path_arg(from), &path_arg(to)], None)
            .map(drop)
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        let arg = path_arg(path);
        // Never remove the home folder or the root by mistake.
        if arg == "." || arg == "/" || arg.is_empty() {
            return Err(io::Error::other("refusing to remove the home folder"));
        }
        self.run_ok(REMOVE, &[&arg], None).map(drop)
    }

    fn process_alive(&self, pid: u32, start: Option<&str>) -> bool {
        let Ok(out) = self.run_ok(PROCESS, &[&pid.to_string()], None) else {
            return false;
        };
        let text = String::from_utf8_lossy(&out);
        let text = text.trim();
        match text {
            "gone" => false,
            "alive" => true,
            stat => match start {
                Some(start) => proc_start_time(stat) == Some(start),
                None => true,
            },
        }
    }
}
