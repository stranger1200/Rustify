//! Playback requests from the views. This is the one entry point every view
//! uses to start playback, so pages don't need to know how it is done.
//!
//! The playback agent owns this file and replaces the body of [`play`]; other
//! views only construct a [`PlayRequest`] and call it.

use gpui::App;

/// Play something, optionally starting partway through a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayRequest {
    /// The context to play from (`spotify:playlist:…`, `spotify:album:…`,
    /// `spotify:artist:…`), when there is one. Spotify uses it for the
    /// "playing from" label and to continue after the listed tracks.
    pub context_uri: Option<String>,
    /// The tracks to queue, as `spotify:track:…` URIs, in display order.
    pub track_uris: Vec<String>,
    /// Index into `track_uris` to start at.
    pub start_index: usize,
    /// Start with shuffle on.
    pub shuffle: bool,
}

/// Start playing `request`. Not wired to a player yet.
#[allow(dead_code)]
pub fn play(request: PlayRequest, _cx: &mut App) {
    log::info!(
        "play requested ({} tracks, start {}) but playback is not wired yet",
        request.track_uris.len(),
        request.start_index
    );
}
