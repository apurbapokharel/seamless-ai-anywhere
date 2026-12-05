//! The ssh config edits: a bug here could break the user's ssh setup.

mod common;

use common::TempHome;
use sai::machine::LocalMachine;
use sai::machines;

const HAND_WRITTEN: &str = "\
Host *
  ServerAliveInterval 30

Host 203.0.113.10
  HostName 203.0.113.10
  User apu
";

#[test]
fn include_is_added_on_top_with_a_backup_and_nothing_lost() {
    let home = TempHome::new();
    home.write(".ssh/config", HAND_WRITTEN);
    let m = LocalMachine::new(home.path());

    let backup = machines::add_include(&m).unwrap().expect("a backup");

    let backup = backup.to_str().unwrap();
    assert_eq!(home.read(backup).as_deref(), Some(HAND_WRITTEN));
    let new = home.read(".ssh/config").unwrap();
    assert!(new.ends_with(HAND_WRITTEN), "old content kept: {new}");
    let first_option = new
        .lines()
        .find(|l| !l.trim().is_empty() && !l.starts_with('#'));
    assert_eq!(first_option, Some(machines::INCLUDE_LINE));

    // ssh now sees the hosts in sai.conf, and the hand-written ones still.
    machines::add_host(&m, "desk", &["HostName 10.0.0.5".into()]).unwrap();
    let config = machines::read_ssh_config(&m);
    assert!(config.includes_sai_conf);
    assert!(config.get("desk").is_some_and(|h| h.by_sai));
    assert!(config.get("203.0.113.10").is_some_and(|h| !h.by_sai));
}

#[test]
fn removing_a_machine_removes_only_its_block() {
    let home = TempHome::new();
    home.write(".ssh/config", HAND_WRITTEN);
    let m = LocalMachine::new(home.path());
    machines::add_include(&m).unwrap();
    machines::add_host(&m, "desk", &["HostName 10.0.0.5".into(), "User a".into()]).unwrap();
    machines::add_host(&m, "lab", &["HostName 10.0.0.6".into()]).unwrap();
    machines::add_host(&m, "desk2", &["HostName 10.0.0.7".into()]).unwrap();
    let hand_config = home.read(".ssh/config").unwrap();

    machines::remove_host(&m, "desk").unwrap();

    let config = machines::read_ssh_config(&m);
    assert!(config.get("desk").is_none());
    let lab = config.get("lab").expect("lab kept");
    assert_eq!(lab.options, vec!["HostName 10.0.0.6"]);
    assert!(config.get("desk2").is_some());
    assert_eq!(home.read(".ssh/config").unwrap(), hand_config);
}
