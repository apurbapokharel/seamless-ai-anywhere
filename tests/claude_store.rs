//! Tests through the `Machine` interface, on a fake home folder.

use sai::claude_store::{PROJECTS_DIR, encode_project_path, list_sessions};
use sai::machine::LocalMachine;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// A temporary home folder, deleted when the test ends.
struct TempHome(PathBuf);

impl TempHome {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "sai-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// Write a conversation into a project folder named `dir`.
    fn write_raw(&self, dir: &str, id: &str, lines: &[&str]) {
        let folder = self.0.join(PROJECTS_DIR).join(dir);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(format!("{id}.jsonl")), lines.join("\n")).unwrap();
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn conversation_is_found_in_its_encoded_project_folder() {
    let home = TempHome::new();
    home.write_raw(
        "-home-apu-Work-my-app",
        "abc-123",
        &[r#"{"type":"user","cwd":"/home/apu/Work/my-app","sessionId":"abc-123","message":{"role":"user","content":"hello there"}}"#],
    );

    let sessions = list_sessions(&LocalMachine::new(home.path())).unwrap();

    assert_eq!(sessions.len(), 1);
    let s = &sessions[0];
    assert_eq!(s.id, "abc-123");
    assert_eq!(s.project_path, "/home/apu/Work/my-app");
    assert_eq!(s.project_dir, encode_project_path(&s.project_path));
    assert_eq!(s.title, "hello there");
    assert_eq!(
        encode_project_path("/home/apu/Work/my-app"),
        "-home-apu-Work-my-app"
    );
    assert_eq!(
        encode_project_path("/home/apu/.config"),
        "-home-apu--config"
    );
}

#[test]
fn project_path_comes_from_cwd_not_folder_name() {
    let home = TempHome::new();
    // "my/app" and "my-app" both encode to "-home-apu-my-app".
    home.write_raw(
        "-home-apu-my-app",
        "s1",
        &[
            r#"{"type":"user","cwd":"/home/apu/my/app","sessionId":"s1"}"#,
            r#"{"type":"user","cwd":"/home/apu/.config","sessionId":"s1"}"#,
        ],
    );
    // Continued from another project: the cwd that matches the folder wins.
    home.write_raw(
        "-home-apu-Work-cooking",
        "s2",
        &[
            r#"{"type":"user","cwd":"/home/apu/Notes/cooking","sessionId":"s2"}"#,
            r#"{"type":"user","cwd":"/home/apu/Work/cooking","sessionId":"s2"}"#,
        ],
    );

    let sessions = list_sessions(&LocalMachine::new(home.path())).unwrap();
    let path_of = |id: &str| {
        sessions
            .iter()
            .find(|s| s.id == id)
            .unwrap()
            .project_path
            .clone()
    };

    assert_eq!(path_of("s1"), "/home/apu/my/app");
    assert_eq!(path_of("s2"), "/home/apu/Work/cooking");
}
