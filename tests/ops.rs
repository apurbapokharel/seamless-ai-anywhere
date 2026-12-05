//! Archive and restore, through the `Machine` interface on a fake home folder.

mod common;

use common::TempHome;
use sai::claude_store::list_sessions;
use sai::machine::LocalMachine;
use sai::ops::{self, OpError};

const PROJECT: &str = ".claude/projects/-home-apu-Work-app";
const ARCHIVE: &str = ".local/share/sai/archive/-home-apu-Work-app";
const LINE: &str =
    r#"{"type":"user","cwd":"/home/apu/Work/app","sessionId":"s1","message":{"content":"hi"}}"#;

/// A conversation `s1` with a sidecar folder holding a subagent transcript.
fn home_with_session() -> TempHome {
    let home = TempHome::new();
    home.write(&format!("{PROJECT}/s1.jsonl"), LINE);
    home.write(&format!("{PROJECT}/s1/subagents/agent-1.jsonl"), "subagent");
    home
}

#[test]
fn archive_then_restore_moves_file_and_sidecar_and_back() {
    let home = home_with_session();
    let m = LocalMachine::new(home.path());

    let s = list_sessions(&m).unwrap().remove(0);
    ops::archive(&m, &s).unwrap();

    assert_eq!(home.read(&format!("{PROJECT}/s1.jsonl")), None);
    assert_eq!(
        home.read(&format!("{PROJECT}/s1/subagents/agent-1.jsonl")),
        None
    );
    assert_eq!(
        home.read(&format!("{ARCHIVE}/s1.jsonl")).as_deref(),
        Some(LINE)
    );
    assert_eq!(
        home.read(&format!("{ARCHIVE}/s1/subagents/agent-1.jsonl"))
            .as_deref(),
        Some("subagent")
    );

    let s = list_sessions(&m).unwrap().remove(0);
    assert!(s.archived);
    ops::restore(&m, &s).unwrap();

    assert_eq!(
        home.read(&format!("{PROJECT}/s1.jsonl")).as_deref(),
        Some(LINE)
    );
    assert_eq!(
        home.read(&format!("{PROJECT}/s1/subagents/agent-1.jsonl"))
            .as_deref(),
        Some("subagent")
    );
    assert_eq!(home.read(&format!("{ARCHIVE}/s1.jsonl")), None);
    assert!(!list_sessions(&m).unwrap()[0].archived);
}

#[test]
fn open_session_is_not_archived() {
    let home = home_with_session();
    // This test's own process plays the running Claude.
    home.write(
        &format!(".claude/sessions/{}.json", std::process::id()),
        r#"{"sessionId":"s1"}"#,
    );
    let m = LocalMachine::new(home.path());

    let s = list_sessions(&m).unwrap().remove(0);
    assert!(s.open);
    assert!(matches!(ops::archive(&m, &s), Err(OpError::Open)));

    assert_eq!(
        home.read(&format!("{PROJECT}/s1.jsonl")).as_deref(),
        Some(LINE)
    );
    assert_eq!(home.read(&format!("{ARCHIVE}/s1.jsonl")), None);
}

#[test]
fn archive_never_overwrites_an_archived_copy() {
    let home = home_with_session();
    home.write(&format!("{ARCHIVE}/s1.jsonl"), "older archived copy");
    let m = LocalMachine::new(home.path());

    let s = list_sessions(&m)
        .unwrap()
        .into_iter()
        .find(|s| !s.archived)
        .unwrap();
    assert!(ops::archive(&m, &s).is_err());

    assert_eq!(
        home.read(&format!("{PROJECT}/s1.jsonl")).as_deref(),
        Some(LINE)
    );
    assert_eq!(
        home.read(&format!("{ARCHIVE}/s1.jsonl")).as_deref(),
        Some("older archived copy")
    );
}

#[test]
fn delete_removes_file_and_sidecar() {
    let home = home_with_session();
    let m = LocalMachine::new(home.path());

    let s = list_sessions(&m).unwrap().remove(0);
    ops::delete(&m, &s).unwrap();

    assert_eq!(home.read(&format!("{PROJECT}/s1.jsonl")), None);
    assert!(!home.path().join(PROJECT).join("s1").exists());
    assert!(list_sessions(&m).unwrap().is_empty());
}

#[test]
fn open_session_is_not_deleted() {
    let home = home_with_session();
    home.write(
        &format!(".claude/sessions/{}.json", std::process::id()),
        r#"{"sessionId":"s1"}"#,
    );
    let m = LocalMachine::new(home.path());

    let s = list_sessions(&m).unwrap().remove(0);
    assert!(matches!(ops::delete(&m, &s), Err(OpError::Open)));

    assert_eq!(
        home.read(&format!("{PROJECT}/s1.jsonl")).as_deref(),
        Some(LINE)
    );
    assert_eq!(
        home.read(&format!("{PROJECT}/s1/subagents/agent-1.jsonl"))
            .as_deref(),
        Some("subagent")
    );
}
