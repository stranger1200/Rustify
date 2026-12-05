//! Playback through Spotify's Web Playback SDK, hosted in a helper process.
//! See `protocol` for how Rustify and the helper talk to each other.

pub mod backend;
pub mod helper;
pub mod protocol;
