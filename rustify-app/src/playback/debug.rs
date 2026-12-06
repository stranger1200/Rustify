//! Debug builds only: fake player contents for screenshots and layout work.
//!
//! `RUSTIFY_DEBUG_FAKE_PLAYER=1` puts three made-up tracks in the queue with
//! the first one "playing" a minute and a half in. It also switches the engine
//! off (`playback::init`), so nothing is ever played or sent to Spotify. Add `=paused` to show the
//! paused state. `RUSTIFY_DEBUG_PLAY=<context uri>` runs `playback::play` for a
//! context (read-only Web API calls to load its tracks) but only when the
//! engine is off, so it ends in the "player disabled" error instead of
//! playing. `RUSTIFY_DEBUG_PANEL=queue|connect|closed` picks the right
//! panel view.

use std::{sync::Arc, time::Duration};

use gpui::App;
use rustify_core::item_id::{ItemId, ItemIdType};
use rustify_model::{AlbumLink, ArtistLink, Track, TrackId};
use rustify_services::webplayer::backend::WebPlayerEvent;

use super::{PlayContext, PlaybackState};
use crate::views::{PanelMode, PanelState};

fn fake_track(n: u128, name: &str, artists: &[&str], seconds: u64) -> Arc<Track> {
    Arc::new(Track {
        id: TrackId(ItemId::new(n, ItemIdType::Track)),
        name: name.into(),
        album: Some(AlbumLink {
            id: "fake".into(),
            name: "Fake Album".into(),
            images: Default::default(),
        }),
        artists: artists
            .iter()
            .enumerate()
            .map(|(index, name)| ArtistLink {
                id: format!("fake{index}").into(),
                name: (*name).into(),
            })
            .collect(),
        duration: Duration::from_secs(seconds),
        disc_number: 1,
        track_number: n as usize,
        explicit: false,
        is_local: false,
        local_path: None,
        is_playable: Some(true),
        popularity: None,
        track_pos: 0,
        lyrics: None,
    })
}

pub fn install_fake_player(cx: &mut App) {
    if let Ok(mode) = std::env::var("RUSTIFY_DEBUG_PANEL") {
        let mode = match mode.as_str() {
            "queue" => PanelMode::Queue,
            "connect" => PanelMode::Connect,
            "closed" => PanelMode::Closed,
            _ => PanelMode::NowPlaying,
        };
        PanelState::global(cx).update(cx, |panel, cx| panel.set(mode, cx));
    }
    if let Ok(uri) = std::env::var("RUSTIFY_DEBUG_PLAY") {
        if cx.global::<super::Playback>().engine.is_none() {
            super::play(
                super::PlayRequest {
                    context_uri: Some(uri),
                    track_uris: Vec::new(),
                    start_index: 0,
                    shuffle: false,
                },
                cx,
            );
        } else {
            log::warn!("RUSTIFY_DEBUG_PLAY ignored: the engine is running");
        }
    }
    let Ok(flavour) = std::env::var(super::ENV_FAKE_PLAYER) else {
        return;
    };
    let tracks = [
        fake_track(1, "Midnight Rust", &["The Borrow Checkers", "Ferris"], 214),
        fake_track(2, "Zero Cost Abstractions", &["Lifetimes"], 187),
        fake_track(
            3,
            "A Very Long Track Title That Will Not Fit In The Bar",
            &["Mutex"],
            242,
        ),
        fake_track(4, "Queued By Hand", &["Pin"], 199),
    ];
    let items: Vec<ItemId> = tracks[..3].iter().map(|t| t.id.0).collect();
    let queued = tracks[3].clone();
    let state = super::state(cx);
    state.update(cx, |state: &mut PlaybackState, cx| {
        let now = std::time::Instant::now();
        state.remember(tracks.iter().cloned());
        state.start(
            items.clone(),
            0,
            false,
            Some(PlayContext {
                uri: "spotify:playlist:fake".into(),
                name: Some("Fake Playlist".into()),
            }),
            now,
        );
        state.add_to_queue(queued.id.0);
        state.apply_event(
            WebPlayerEvent::Playing(items[0], Duration::from_secs(93)),
            now,
        );
        if flavour == "paused" {
            state.apply_event(WebPlayerEvent::Pausing, now);
        }
        cx.notify();
    });
}
