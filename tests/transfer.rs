//! Transfer between two machines, each a fake home folder: "laptop" and "server".

mod common;

use common::TempHome;
use sai::claude_store::{Session, list_sessions};
use sai::machine::LocalMachine;
use sai::ops::OpError;
use sai::transfer::{self, Done, Verdict};

const PROJECT: &str = "/home/apu/Work/app";
const DIR: &str = ".claude/projects/-home-apu-Work-app";
const ARCHIVE: &str = ".local/share/sai/archive/-home-apu-Work-app";

const L1: &str = r#"{"type":"user","cwd":"/home/apu/Work/app","sessionId":"s1","message":{"content":"first question"}}"#;
const L2: &str = r#"{"type":"assistant","sessionId":"s1","message":{"content":[{"type":"text","text":"answer"}]}}"#;
const L3: &str = r#"{"type":"user","cwd":"/home/apu/Work/app","sessionId":"s1","message":{"content":"second question"}}"#;
const OTHER: &str = r#"{"type":"user","cwd":"/home/apu/Work/app","sessionId":"s1","message":{"content":"went elsewhere"}}"#;
const SUB: &str =
    r#"{"isSidechain":true,"sessionId":"s1","type":"user","message":{"content":"subagent task"}}"#;

fn conv(lines: &[&str]) -> String {
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// A home with conversation `s1` holding `lines`, with a sidecar folder.
fn home_with(lines: &[&str], sidecar: &str) -> TempHome {
    let home = TempHome::new();
    home.write(&format!("{DIR}/s1.jsonl"), &conv(lines));
    home.write(&format!("{DIR}/s1/subagents/agent-1.jsonl"), sidecar);
    home
}

fn session(m: &LocalMachine) -> Session {
    list_sessions(m)
        .unwrap()
        .into_iter()
        .find(|s| s.id == "s1" && !s.archived)
        .unwrap()
}

/// Mark `s1` open in a running Claude: this test process plays Claude.
fn open_s1(home: &TempHome) {
    home.write(
        &format!(".claude/sessions/{}.json", std::process::id()),
        r#"{"sessionId":"s1"}"#,
    );
}

fn run(laptop: &TempHome, server: &TempHome, replace_older: bool) -> Result<Done, OpError> {
    let (src, dst) = (
        LocalMachine::new(laptop.path()),
        LocalMachine::new(server.path()),
    );
    let plan = transfer::plan(&src, &session(&src), &dst, PROJECT)?;
    transfer::execute(&src, &plan, &dst, replace_older)
}

#[test]
fn new_conversation_is_copied_with_sidecar() {
    let laptop = home_with(&[L1, L2], SUB);
    let server = TempHome::new();

    assert_eq!(run(&laptop, &server, false).unwrap(), Done::Copied);

    assert_eq!(
        server.read(&format!("{DIR}/s1.jsonl")),
        Some(conv(&[L1, L2]))
    );
    assert_eq!(
        server
            .read(&format!("{DIR}/s1/subagents/agent-1.jsonl"))
            .as_deref(),
        Some(SUB)
    );
}

#[test]
fn newer_source_replaces_target_and_archives_it_first() {
    let laptop = home_with(&[L1, L2, L3], SUB);
    let server = home_with(&[L1, L2], "old subagent");

    let (src, dst) = (
        LocalMachine::new(laptop.path()),
        LocalMachine::new(server.path()),
    );
    let plan = transfer::plan(&src, &session(&src), &dst, PROJECT).unwrap();
    assert_eq!(plan.verdict, Verdict::Newer);
    assert_eq!(
        transfer::execute(&src, &plan, &dst, false).unwrap(),
        Done::Replaced
    );

    assert_eq!(
        server.read(&format!("{DIR}/s1.jsonl")),
        Some(conv(&[L1, L2, L3]))
    );
    assert_eq!(
        server
            .read(&format!("{DIR}/s1/subagents/agent-1.jsonl"))
            .as_deref(),
        Some(SUB)
    );
    // The replaced copy is in the archive, whole.
    assert_eq!(
        server.read(&format!("{ARCHIVE}/s1.jsonl")),
        Some(conv(&[L1, L2]))
    );
    assert_eq!(
        server
            .read(&format!("{ARCHIVE}/s1/subagents/agent-1.jsonl"))
            .as_deref(),
        Some("old subagent")
    );
    // No staging files are left.
    assert_eq!(server.read(&format!("{DIR}/s1.jsonl.sai-incoming")), None);
    assert!(!server.path().join(DIR).join("s1.sai-incoming").exists());
}

#[test]
fn older_source_replaces_only_when_confirmed() {
    let laptop = home_with(&[L1, L2], SUB);
    let server = home_with(&[L1, L2, L3], SUB);

    let (src, dst) = (
        LocalMachine::new(laptop.path()),
        LocalMachine::new(server.path()),
    );
    let plan = transfer::plan(&src, &session(&src), &dst, PROJECT).unwrap();
    assert_eq!(plan.verdict, Verdict::Older);

    assert!(transfer::execute(&src, &plan, &dst, false).is_err());
    assert_eq!(
        server.read(&format!("{DIR}/s1.jsonl")),
        Some(conv(&[L1, L2, L3]))
    );
    assert_eq!(server.read(&format!("{ARCHIVE}/s1.jsonl")), None);

    assert_eq!(
        transfer::execute(&src, &plan, &dst, true).unwrap(),
        Done::Replaced
    );
    assert_eq!(
        server.read(&format!("{DIR}/s1.jsonl")),
        Some(conv(&[L1, L2]))
    );
    assert_eq!(
        server.read(&format!("{ARCHIVE}/s1.jsonl")),
        Some(conv(&[L1, L2, L3]))
    );
}

#[test]
fn identical_does_nothing() {
    let laptop = home_with(&[L1, L2], SUB);
    let server = home_with(&[L1, L2], SUB);

    assert_eq!(run(&laptop, &server, false).unwrap(), Done::Same);

    assert_eq!(
        server.read(&format!("{DIR}/s1.jsonl")),
        Some(conv(&[L1, L2]))
    );
    assert_eq!(server.read(&format!("{ARCHIVE}/s1.jsonl")), None);
}

#[test]
fn diverged_keeps_both_with_new_id_and_title() {
    let laptop = home_with(&[L1, L2, L3], SUB);
    let server = home_with(&[L1, L2, OTHER], "server subagent");

    let Done::KeptBoth(id) = run(&laptop, &server, false).unwrap() else {
        panic!("expected keep both");
    };
    assert_ne!(id, "s1");

    // The target's own copy is untouched.
    assert_eq!(
        server.read(&format!("{DIR}/s1.jsonl")),
        Some(conv(&[L1, L2, OTHER]))
    );
    assert_eq!(
        server
            .read(&format!("{DIR}/s1/subagents/agent-1.jsonl"))
            .as_deref(),
        Some("server subagent")
    );

    // The incoming copy: only sessionId changed, plus one title line.
    let copy = server.read(&format!("{DIR}/{id}.jsonl")).unwrap();
    assert!(!copy.contains(r#""sessionId":"s1""#));
    let (body, title) = copy.trim_end().rsplit_once('\n').unwrap();
    let new_id = format!(r#""sessionId":"{id}""#);
    assert_eq!(
        format!("{}\n", body.replace(&new_id, r#""sessionId":"s1""#)),
        conv(&[L1, L2, L3])
    );
    assert_eq!(
        title,
        format!(
            r#"{{"type":"custom-title","customTitle":"sai-movefrom-local-first question","sessionId":"{id}"}}"#
        )
    );

    // Its sidecar moved with it, under the new id.
    let sub = server
        .read(&format!("{DIR}/{id}/subagents/agent-1.jsonl"))
        .unwrap();
    assert_eq!(sub, SUB.replace(r#""sessionId":"s1""#, &new_id));

    // Both show up, the incoming one under its new title.
    let titles: Vec<String> = list_sessions(&LocalMachine::new(server.path()))
        .unwrap()
        .into_iter()
        .map(|s| s.title)
        .collect();
    assert!(titles.contains(&"sai-movefrom-local-first question".to_string()));
    assert_eq!(titles.len(), 2);
}

#[test]
fn archived_copy_that_would_lose_lines_blocks_replace() {
    let laptop = home_with(&[L1, L2, L3], SUB);
    let server = home_with(&[L1, L2], SUB);
    // An earlier archived copy with a line the target does not have.
    server.write(&format!("{ARCHIVE}/s1.jsonl"), &conv(&[L1, OTHER]));

    assert!(run(&laptop, &server, false).is_err());

    assert_eq!(
        server.read(&format!("{DIR}/s1.jsonl")),
        Some(conv(&[L1, L2]))
    );
    assert_eq!(
        server.read(&format!("{ARCHIVE}/s1.jsonl")),
        Some(conv(&[L1, OTHER]))
    );
}

#[test]
fn archived_copy_contained_in_target_is_replaced() {
    let laptop = home_with(&[L1, L2, L3], SUB);
    let server = home_with(&[L1, L2], SUB);
    server.write(&format!("{ARCHIVE}/s1.jsonl"), &conv(&[L1]));

    assert_eq!(run(&laptop, &server, false).unwrap(), Done::Replaced);

    assert_eq!(
        server.read(&format!("{DIR}/s1.jsonl")),
        Some(conv(&[L1, L2, L3]))
    );
    assert_eq!(
        server.read(&format!("{ARCHIVE}/s1.jsonl")),
        Some(conv(&[L1, L2]))
    );
}

#[test]
fn open_target_is_not_replaced() {
    let laptop = home_with(&[L1, L2, L3], SUB);
    let server = home_with(&[L1, L2], SUB);
    open_s1(&server);

    assert!(matches!(run(&laptop, &server, false), Err(OpError::Open)));

    assert_eq!(
        server.read(&format!("{DIR}/s1.jsonl")),
        Some(conv(&[L1, L2]))
    );
    assert_eq!(server.read(&format!("{ARCHIVE}/s1.jsonl")), None);
}

#[test]
fn open_source_is_not_transferred() {
    let laptop = home_with(&[L1, L2], SUB);
    open_s1(&laptop);
    let server = TempHome::new();

    assert!(matches!(run(&laptop, &server, false), Err(OpError::Open)));

    assert_eq!(server.read(&format!("{DIR}/s1.jsonl")), None);
}

fn move_run(laptop: &TempHome, server: &TempHome) -> Result<Done, OpError> {
    let src = LocalMachine::new(laptop.path()).named("laptop");
    let dst = LocalMachine::new(server.path()).named("server");
    let plan = transfer::plan(&src, &session(&src), &dst, PROJECT)?;
    transfer::execute_move(&src, &plan, &dst, false)
}

#[test]
fn move_copies_then_archives_the_source() {
    let laptop = home_with(&[L1, L2], SUB);
    let server = TempHome::new();

    assert_eq!(move_run(&laptop, &server).unwrap(), Done::Copied);

    assert_eq!(
        server.read(&format!("{DIR}/s1.jsonl")),
        Some(conv(&[L1, L2]))
    );
    assert_eq!(
        server
            .read(&format!("{DIR}/s1/subagents/agent-1.jsonl"))
            .as_deref(),
        Some(SUB)
    );
    // The source is archived, whole, not deleted.
    assert_eq!(laptop.read(&format!("{DIR}/s1.jsonl")), None);
    assert_eq!(
        laptop.read(&format!("{ARCHIVE}/s1.jsonl")),
        Some(conv(&[L1, L2]))
    );
    assert_eq!(
        laptop
            .read(&format!("{ARCHIVE}/s1/subagents/agent-1.jsonl"))
            .as_deref(),
        Some(SUB)
    );
}

#[test]
fn move_keeps_the_source_when_the_copy_fails() {
    use std::os::unix::fs::PermissionsExt;
    let laptop = home_with(&[L1, L2], SUB);
    let server = TempHome::new();
    // The target project folder cannot be written to.
    let dir = server.path().join(DIR);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();

    let result = move_run(&laptop, &server);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(result.is_err());

    assert_eq!(
        laptop.read(&format!("{DIR}/s1.jsonl")),
        Some(conv(&[L1, L2]))
    );
    assert_eq!(laptop.read(&format!("{ARCHIVE}/s1.jsonl")), None);
}

#[test]
fn move_keeps_the_source_when_the_target_is_open() {
    let laptop = home_with(&[L1, L2, L3], SUB);
    let server = home_with(&[L1, L2], SUB);
    open_s1(&server);

    assert!(matches!(move_run(&laptop, &server), Err(OpError::Open)));

    assert_eq!(
        laptop.read(&format!("{DIR}/s1.jsonl")),
        Some(conv(&[L1, L2, L3]))
    );
    assert_eq!(laptop.read(&format!("{ARCHIVE}/s1.jsonl")), None);
}

#[test]
fn move_of_a_diverged_copy_keeps_both_then_archives_the_source() {
    let laptop = home_with(&[L1, L2, L3], SUB);
    let server = home_with(&[L1, L2, OTHER], SUB);

    let Done::KeptBoth(id) = move_run(&laptop, &server).unwrap() else {
        panic!("expected keep both");
    };
    let copy = server.read(&format!("{DIR}/{id}.jsonl")).unwrap();
    assert!(copy.contains("sai-movefrom-laptop-first question"));
    assert_eq!(laptop.read(&format!("{DIR}/s1.jsonl")), None);
    assert_eq!(
        laptop.read(&format!("{ARCHIVE}/s1.jsonl")),
        Some(conv(&[L1, L2, L3]))
    );
}

#[test]
fn move_into_its_own_folder_does_nothing() {
    let laptop = home_with(&[L1, L2], SUB);
    let m = LocalMachine::new(laptop.path());
    let plan = transfer::plan(&m, &session(&m), &m, PROJECT).unwrap();

    assert!(transfer::execute_move(&m, &plan, &m, false).is_err());

    assert_eq!(
        laptop.read(&format!("{DIR}/s1.jsonl")),
        Some(conv(&[L1, L2]))
    );
    assert_eq!(laptop.read(&format!("{ARCHIVE}/s1.jsonl")), None);
}
