//! Playback through Spotify's Web Playback SDK, hosted in a helper process.
//! See `protocol` for how Rustify and the helper talk to each other.

pub mod helper;
pub mod protocol;

use std::process::{Child, Command, Stdio};

/// Start the web player helper: this executable with [`protocol::HELPER_FLAG`].
/// Its stdin and stdout are piped for the protocol; stderr (its log) is
/// inherited.
#[allow(dead_code)] // Used by the web player backend, which is not wired up yet.
pub fn spawn_helper() -> std::io::Result<Child> {
    Command::new(std::env::current_exe()?)
        .arg(protocol::HELPER_FLAG)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
}
