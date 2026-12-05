//! Removing a key from authorized_keys: a bug here could lock the user
//! out of a server or remove other people's keys.

mod common;

use common::TempHome;
use sai::keys::{self, AUTHORIZED_KEYS};
use sai::machine::LocalMachine;

#[test]
fn removing_my_key_keeps_every_other_line() {
    let laptop = TempHome::new();
    laptop.write(".ssh/id_ed25519.pub", "ssh-ed25519 AAAAmine me@laptop\n");
    let server = TempHome::new();
    let before = "\
# keys for this account
ssh-ed25519 AAAAother colleague@desk
from=\"10.0.0.0/8\" ssh-ed25519 AAAAmine me@laptop
ssh-rsa AAAAminewithsuffix me@laptop
ssh-ed25519 AAAAmine renamed-comment

ssh-ed25519 AAAAlast me@phone";
    server.write(AUTHORIZED_KEYS, before);

    let mine = keys::local_keys(&LocalMachine::new(laptop.path()));
    let m = LocalMachine::new(server.path());
    let backup = keys::remove_from(&m, &mine).unwrap();

    // Only the two lines with exactly my key are gone, whatever their
    // options or comment. The last line has no newline and stays that way.
    assert_eq!(
        server.read(AUTHORIZED_KEYS).unwrap(),
        "\
# keys for this account
ssh-ed25519 AAAAother colleague@desk
ssh-rsa AAAAminewithsuffix me@laptop

ssh-ed25519 AAAAlast me@phone"
    );
    assert_eq!(
        server.read(backup.to_str().unwrap()).as_deref(),
        Some(before)
    );
}
