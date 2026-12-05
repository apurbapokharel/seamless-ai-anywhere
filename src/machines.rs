//! The machines registry: ssh hosts from `~/.ssh/config`, the machines the
//! user chose to show, and nicknames in `~/.ssh/config.d/sai.conf`.
//!
//! `sai` reads every ssh config file but writes only `sai.conf`, its own
//! settings in `~/.config/sai/`, and (with permission, after a backup) one
//! `Include` line at the top of `~/.ssh/config`.

use crate::machine::Machine;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const SSH_CONFIG: &str = ".ssh/config";
pub const SAI_CONF: &str = ".ssh/config.d/sai.conf";
pub const INCLUDE_LINE: &str = "Include config.d/sai.conf";
pub const SHOWN_FILE: &str = ".config/sai/machines";

/// One host alias from the ssh config.
#[derive(Debug, Clone)]
pub struct SshHost {
    pub alias: String,
    /// The option lines of its `Host` block, trimmed, for example `User apu`.
    pub options: Vec<String>,
    /// The file it was read from, relative to home.
    pub file: PathBuf,
    /// Written by `sai` in `sai.conf`.
    pub by_sai: bool,
}

/// What the ssh config holds.
#[derive(Debug, Default)]
pub struct SshConfig {
    pub hosts: Vec<SshHost>,
    /// Whether `sai.conf` is read by ssh, through an `Include`.
    pub includes_sai_conf: bool,
}

impl SshConfig {
    pub fn get(&self, alias: &str) -> Option<&SshHost> {
        self.hosts.iter().find(|h| h.alias == alias)
    }
}

/// Read `~/.ssh/config` and every file it includes.
pub fn read_ssh_config(m: &dyn Machine) -> SshConfig {
    let mut config = SshConfig::default();
    let mut seen = HashSet::new();
    read_file(m, Path::new(SSH_CONFIG), &mut config, &mut seen, 0);
    config
}

fn read_file(
    m: &dyn Machine,
    file: &Path,
    config: &mut SshConfig,
    seen: &mut HashSet<PathBuf>,
    depth: usize,
) {
    // ssh stops at 16 levels of Include; a loop must not hang sai.
    if depth > 16 || !seen.insert(file.to_path_buf()) {
        return;
    }
    let Ok(text) = m.read_to_string(file) else {
        return;
    };
    if file == Path::new(SAI_CONF) {
        config.includes_sai_conf = true;
    }
    let by_sai = file == Path::new(SAI_CONF);
    // Indexes into config.hosts of the current Host block's aliases.
    let mut current: Vec<usize> = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = split_option(line) else {
            continue;
        };
        match key.to_ascii_lowercase().as_str() {
            "host" => {
                current.clear();
                for alias in value.split_whitespace() {
                    if alias.contains(['*', '?', '!']) || config.get(alias).is_some() {
                        continue;
                    }
                    current.push(config.hosts.len());
                    config.hosts.push(SshHost {
                        alias: alias.to_string(),
                        options: Vec::new(),
                        file: file.to_path_buf(),
                        by_sai,
                    });
                }
            }
            "match" => current.clear(),
            "include" => {
                for pattern in value.split_whitespace() {
                    for included in expand_include(m, pattern) {
                        read_file(m, &included, config, seen, depth + 1);
                    }
                }
            }
            _ => {
                for &i in &current {
                    config.hosts[i].options.push(line.trim().to_string());
                }
            }
        }
    }
}

/// Split a config line into keyword and value. `None` for blank lines and comments.
fn split_option(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let value = line[end..].trim_start_matches(|c: char| c.is_whitespace() || c == '=');
    Some((&line[..end], value.trim()))
}

/// The files an `Include` pattern names, relative to home. A relative
/// pattern is relative to `~/.ssh`. `*` and `?` are allowed in the file name.
fn expand_include(m: &dyn Machine, pattern: &str) -> Vec<PathBuf> {
    let path = if let Some(rest) = pattern.strip_prefix("~/") {
        PathBuf::from(rest)
    } else if pattern.starts_with('/') {
        PathBuf::from(pattern)
    } else {
        Path::new(".ssh").join(pattern)
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !name.contains(['*', '?']) {
        return vec![path];
    }
    let dir = path.parent().unwrap_or(Path::new("")).to_path_buf();
    let mut names: Vec<String> = m
        .list_dir(&dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|e| !e.is_dir && glob_match(&name, &e.name))
        .map(|e| e.name)
        .collect();
    names.sort();
    names.into_iter().map(|n| dir.join(n)).collect()
}

fn glob_match(pattern: &str, name: &str) -> bool {
    fn go(p: &[char], n: &[char]) -> bool {
        match (p.first(), n.first()) {
            (None, None) => true,
            (Some('*'), _) => go(&p[1..], n) || (!n.is_empty() && go(p, &n[1..])),
            (Some('?'), Some(_)) => go(&p[1..], &n[1..]),
            (Some(a), Some(b)) if a == b => go(&p[1..], &n[1..]),
            _ => false,
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    go(&p, &n)
}

/// The machines shown in `sai`, in order. `local` is not in the list.
pub fn load_shown(m: &dyn Machine) -> Vec<String> {
    m.read_to_string(Path::new(SHOWN_FILE))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

pub fn save_shown(m: &dyn Machine, shown: &[String]) -> io::Result<()> {
    let mut text = String::from("# Machines shown in sai, one ssh host per line.\n");
    for alias in shown {
        text.push_str(alias);
        text.push('\n');
    }
    m.write(Path::new(SHOWN_FILE), &text)
}

/// Add `Include config.d/sai.conf` at the top of `~/.ssh/config`. The old
/// file is first copied to `~/.ssh/config.sai-backup-<time>`. Returns the
/// backup path, or `None` if there was no config file.
pub fn add_include(m: &dyn Machine) -> io::Result<Option<PathBuf>> {
    let config = Path::new(SSH_CONFIG);
    let old = match m.read_to_string(config) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut backup = None;
    if let Some(old) = &old {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let path = PathBuf::from(format!("{SSH_CONFIG}.sai-backup-{secs}"));
        m.write(&path, old)?;
        backup = Some(path);
    }
    let new = format!(
        "# Added by sai: machines with nicknames.\n{INCLUDE_LINE}\n\n{}",
        old.unwrap_or_default()
    );
    m.write(config, &new)?;
    Ok(backup)
}

/// Why a nickname cannot be used, if it cannot.
pub fn check_alias(config: &SshConfig, alias: &str) -> Option<&'static str> {
    if alias.is_empty() {
        Some("the nickname is empty")
    } else if alias.contains(|c: char| c.is_whitespace() || "*?!#=\"'".contains(c)) {
        Some("use letters, digits, - or _ only")
    } else if config.get(alias).is_some() {
        Some("an ssh host with that name already exists")
    } else {
        None
    }
}

/// Parse `user@host:port`. User and port are optional.
pub fn parse_target(text: &str) -> Option<Vec<String>> {
    let text = text.trim();
    let (user, rest) = match text.split_once('@') {
        Some((u, r)) => (Some(u), r),
        None => (None, text),
    };
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => (h, Some(p)),
        _ => (rest, None),
    };
    if host.is_empty() || host.contains(char::is_whitespace) || user == Some("") {
        return None;
    }
    let mut options = vec![format!("HostName {host}")];
    if let Some(user) = user {
        options.push(format!("User {user}"));
    }
    if let Some(port) = port {
        options.push(format!("Port {port}"));
    }
    Some(options)
}

/// The options to give a new nickname for an existing host: a copy of its
/// block, with `HostName` added if the alias itself was the host name.
pub fn copy_options(host: &SshHost) -> Vec<String> {
    let has_hostname = host
        .options
        .iter()
        .any(|o| split_option(o).is_some_and(|(k, _)| k.eq_ignore_ascii_case("hostname")));
    let mut options = Vec::new();
    if !has_hostname {
        options.push(format!("HostName {}", host.alias));
    }
    options.extend(host.options.iter().cloned());
    options
}

/// Append a `Host` block to `sai.conf`.
pub fn add_host(m: &dyn Machine, alias: &str, options: &[String]) -> io::Result<()> {
    let path = Path::new(SAI_CONF);
    let mut text = match m.read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            "# Written by sai. Hosts here can be removed from sai.\n".to_string()
        }
        Err(e) => return Err(e),
    };
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!("\nHost {alias}\n"));
    for option in options {
        text.push_str(&format!("  {option}\n"));
    }
    m.write(path, &text)
}

/// Remove the `Host <alias>` block from `sai.conf`, and the blank lines
/// before it. Every other line is kept as it is.
pub fn remove_host(m: &dyn Machine, alias: &str) -> io::Result<()> {
    let path = Path::new(SAI_CONF);
    let text = m.read_to_string(path)?;
    let mut out: Vec<&str> = Vec::new();
    let mut skipping = false;
    for line in text.lines() {
        if let Some((key, value)) = split_option(line)
            && (key.eq_ignore_ascii_case("host") || key.eq_ignore_ascii_case("match"))
        {
            skipping = key.eq_ignore_ascii_case("host") && value == alias;
            if skipping {
                while out.last().is_some_and(|l| l.trim().is_empty()) {
                    out.pop();
                }
            }
        }
        if !skipping {
            out.push(line);
        }
    }
    let mut new = out.join("\n");
    new.push('\n');
    m.write(path, &new)
}
