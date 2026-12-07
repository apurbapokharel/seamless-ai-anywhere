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
