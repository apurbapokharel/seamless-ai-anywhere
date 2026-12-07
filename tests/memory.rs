//! Memory copy between two machines, each a fake home folder: "laptop" and "server".

mod common;

use common::TempHome;
use sai::machine::LocalMachine;
use sai::memory::{self, MemoryFile, MemoryVerdict};

const PROJECT: &str = "/home/apu/Work/app";
const DIR: &str = "-home-apu-Work-app";
const MEM: &str = ".claude/projects/-home-apu-Work-app/memory";

fn machines(laptop: &TempHome, server: &TempHome) -> (LocalMachine, LocalMachine) {
    (
        LocalMachine::new(laptop.path()).named("laptop"),
        LocalMachine::new(server.path()).named("server"),
    )
}

fn plan(laptop: &TempHome, server: &TempHome) -> Vec<MemoryFile> {
    let (src, dst) = machines(laptop, server);
    memory::plan(&src, DIR, &dst, PROJECT).unwrap()
}

fn find<'a>(files: &'a [MemoryFile], name: &str) -> &'a MemoryFile {
    files.iter().find(|f| f.name == name).unwrap()
}

#[test]
fn new_files_are_copied_and_identical_ones_skipped() {
    let (laptop, server) = (TempHome::new(), TempHome::new());
    laptop.write(&format!("{MEM}/MEMORY.md"), "- [Style](style.md)\n");
    laptop.write(&format!("{MEM}/style.md"), "short answers\n");
    server.write(&format!("{MEM}/style.md"), "short answers\n");

    let files = plan(&laptop, &server);
    assert_eq!(find(&files, "MEMORY.md").verdict, MemoryVerdict::New);
    assert_eq!(find(&files, "style.md").verdict, MemoryVerdict::Identical);

    let (_, dst) = machines(&laptop, &server);
    memory::copy_new(find(&files, "MEMORY.md"), &dst).unwrap();
    assert_eq!(
        server.read(&format!("{MEM}/MEMORY.md")).as_deref(),
        Some("- [Style](style.md)\n")
    );
}

#[test]
fn a_new_file_never_overwrites_one_that_appeared_since_the_plan() {
    let (laptop, server) = (TempHome::new(), TempHome::new());
    laptop.write(&format!("{MEM}/notes.md"), "from laptop\n");
    let files = plan(&laptop, &server);
    server.write(&format!("{MEM}/notes.md"), "written meanwhile\n");

    let (_, dst) = machines(&laptop, &server);
    assert!(memory::copy_new(find(&files, "notes.md"), &dst).is_err());
    assert_eq!(
        server.read(&format!("{MEM}/notes.md")).as_deref(),
        Some("written meanwhile\n")
    );
}

#[test]
fn keep_both_saves_the_incoming_file_beside_and_leaves_memory_md_alone() {
    let (laptop, server) = (TempHome::new(), TempHome::new());
    laptop.write(&format!("{MEM}/MEMORY.md"), "- laptop index\n");
    laptop.write(&format!("{MEM}/style.md"), "short answers\nshow the diff\n");
    server.write(&format!("{MEM}/MEMORY.md"), "- server index\n");
    server.write(&format!("{MEM}/style.md"), "short answers\n");

    let files = plan(&laptop, &server);
    assert_eq!(find(&files, "MEMORY.md").verdict, MemoryVerdict::Differs);
    assert_eq!(find(&files, "style.md").verdict, MemoryVerdict::Differs);

    let (_, dst) = machines(&laptop, &server);
    for name in ["MEMORY.md", "style.md"] {
        memory::keep_both(find(&files, name), "laptop", &dst).unwrap();
    }
    // The target's own files are unchanged.
    assert_eq!(
        server.read(&format!("{MEM}/MEMORY.md")).as_deref(),
        Some("- server index\n")
    );
    assert_eq!(
        server.read(&format!("{MEM}/style.md")).as_deref(),
        Some("short answers\n")
    );
    // The incoming copies sit beside them.
    assert_eq!(
        server
            .read(&format!("{MEM}/sai-movefrom-laptop-style.md"))
            .as_deref(),
        Some("short answers\nshow the diff\n")
    );
    assert_eq!(
        server
            .read(&format!("{MEM}/sai-movefrom-laptop-MEMORY.md"))
            .as_deref(),
        Some("- laptop index\n")
    );
}

#[test]
fn keep_both_again_replaces_the_earlier_incoming_copy() {
    let (laptop, server) = (TempHome::new(), TempHome::new());
    laptop.write(&format!("{MEM}/style.md"), "second version\n");
    server.write(&format!("{MEM}/style.md"), "server version\n");
    server.write(
        &format!("{MEM}/sai-movefrom-laptop-style.md"),
        "first version\n",
    );

    let files = plan(&laptop, &server);
    let (_, dst) = machines(&laptop, &server);
    memory::keep_both(find(&files, "style.md"), "laptop", &dst).unwrap();
    assert_eq!(
        server
            .read(&format!("{MEM}/sai-movefrom-laptop-style.md"))
            .as_deref(),
        Some("second version\n")
    );
    assert_eq!(
        server.read(&format!("{MEM}/style.md")).as_deref(),
        Some("server version\n")
    );
}

#[test]
fn no_memory_folder_means_nothing_to_copy() {
    let (laptop, server) = (TempHome::new(), TempHome::new());
    assert!(plan(&laptop, &server).is_empty());
}

const ARCHIVE_MEM: &str = ".local/share/sai/archive/-home-apu-Work-app/memory";

#[test]
fn a_saved_merge_archives_both_originals_first() {
    let (laptop, server) = (TempHome::new(), TempHome::new());
    laptop.write(
        &format!("{MEM}/MEMORY.md"),
        "- [Style](style.md)\n- [Notes](notes.md)\n",
    );
    server.write(&format!("{MEM}/MEMORY.md"), "- [Style](style.md)\n");

    let files = plan(&laptop, &server);
    let (_, dst) = machines(&laptop, &server);
    let merged = b"- [Style](style.md)\n- [Notes](notes.md)\n";
    memory::save_merge(
        find(&files, "MEMORY.md"),
        "laptop",
        &dst,
        merged,
        "20261206-183000",
    )
    .unwrap();

    assert_eq!(
        server.read(&format!("{MEM}/MEMORY.md")).as_deref(),
        Some("- [Style](style.md)\n- [Notes](notes.md)\n")
    );
    assert_eq!(
        server
            .read(&format!("{ARCHIVE_MEM}/MEMORY.md.20261206-183000"))
            .as_deref(),
        Some("- [Style](style.md)\n")
    );
    assert_eq!(
        server
            .read(&format!(
                "{ARCHIVE_MEM}/sai-movefrom-laptop-MEMORY.md.20261206-183000"
            ))
            .as_deref(),
        Some("- [Style](style.md)\n- [Notes](notes.md)\n")
    );
}

#[test]
fn a_merge_is_not_saved_when_the_target_changed_since_the_diff() {
    let (laptop, server) = (TempHome::new(), TempHome::new());
    laptop.write(&format!("{MEM}/style.md"), "from laptop\n");
    server.write(&format!("{MEM}/style.md"), "from server\n");

    let files = plan(&laptop, &server);
    server.write(&format!("{MEM}/style.md"), "Claude wrote this meanwhile\n");
    let (_, dst) = machines(&laptop, &server);
    let result = memory::save_merge(
        find(&files, "style.md"),
        "laptop",
        &dst,
        b"merged\n",
        "20261206-183000",
    );

    assert!(result.is_err());
    assert_eq!(
        server.read(&format!("{MEM}/style.md")).as_deref(),
        Some("Claude wrote this meanwhile\n")
    );
    assert!(
        server
            .read(&format!("{ARCHIVE_MEM}/style.md.20261206-183000"))
            .is_none()
    );
}

#[test]
fn a_merge_never_overwrites_an_earlier_archive() {
    let (laptop, server) = (TempHome::new(), TempHome::new());
    laptop.write(&format!("{MEM}/style.md"), "from laptop\n");
    server.write(&format!("{MEM}/style.md"), "from server\n");
    server.write(
        &format!("{ARCHIVE_MEM}/style.md.20261206-183000"),
        "an earlier archive\n",
    );

    let files = plan(&laptop, &server);
    let (_, dst) = machines(&laptop, &server);
    let result = memory::save_merge(
        find(&files, "style.md"),
        "laptop",
        &dst,
        b"merged\n",
        "20261206-183000",
    );

    assert!(result.is_err());
    assert_eq!(
        server
            .read(&format!("{ARCHIVE_MEM}/style.md.20261206-183000"))
            .as_deref(),
        Some("an earlier archive\n")
    );
    assert_eq!(
        server.read(&format!("{MEM}/style.md")).as_deref(),
        Some("from server\n")
    );
}

#[test]
fn archive_stamps_are_utc_dates() {
    use std::time::{Duration, UNIX_EPOCH};
    // 2026-12-06 18:30:05 UTC, and a leap day.
    assert_eq!(
        memory::stamp(UNIX_EPOCH + Duration::from_secs(1_796_581_805)),
        "20261206-183005"
    );
    assert_eq!(
        memory::stamp(UNIX_EPOCH + Duration::from_secs(1_709_164_800)),
        "20240229-000000"
    );
}
