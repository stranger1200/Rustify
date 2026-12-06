//! Playback: the entry point the views use, and the glue to the engine.
//!
//! # For other views
//!
//! * [`play`] starts a [`PlayRequest`]: a list of track URIs plus a start
//!   index (playlist, album and Liked Songs rows), or just a context URI with
//!   no tracks (a card's play button), in which case the context's tracks are
//!   loaded first.
//! * [`remember_tracks`] should be called with the `Arc<Track>`s a page
//!   already holds, right before `play`. The queue only stores ids; the player
//!   bar and queue view need titles, artists, covers and durations. Without it
//!   `play` still works, by loading the context (playlist, album, Liked Songs)
//!   or the single track from the Web API, just later.
//! * [`add_to_queue`] puts a track after the current one.
//! * [`state`] is the global [`PlaybackState`] entity for views to observe.
//!
//! # How it works
//!
//! `state.rs` is the pure model (status, position clock, shuffle, repeat,
//! volume) and `queue.rs` the pure queue; both are unit tested. This file
//! wraps the model in an `Entity`, starts the web player engine from
//! `rustify_services::webplayer::backend`, and moves information both ways:
//!
//! * user actions change the model, which returns a [`Command`]; commands go
//!   to the engine as one-track `LoadQueue`s, `Pause`, `Resume`, `Seek`, and
//!   `Next` past the end of the queue (the engine ends the track);
//! * when another Spotify client takes the device, the engine lets go and
//!   reports `TakenOver`: the track is shown paused where it was and nothing is
//!   sent. Play then restarts it from there (a `Seek`, then a `Resume` the
//!   engine answers by loading its queued track at that position, or with
//!   `Stopped` when it has nothing left to load);
//! * engine events are queued by the engine's thread on a channel and applied
//!   to the model from a polling task on the UI thread.
//!
//! # Autoplay
//!
//! The device does not continue a track it was started with alone (that is how
//! every track is requested), so Rustify does what Spotify's own apps do:
//! when three or fewer items are left after the current one, the radio of the
//! queue's last item is fetched in the background (`fetch_radio_if_needed`:
//! Spotify's "inspired by" mix for the track, loaded as a playlist, which is
//! two requests and can wait out a rate limit, hence the head start) and its
//! tracks join the queue as autoplay items. The queue then plays on into them
//! with no gap, and asks for more from the same radio when those run low. The
//! rules are in `state.rs`.
//! Autoplay is an account setting in Spotify, but the session does not carry
//! it; it is on unless `RUSTIFY_NO_AUTOPLAY` is set.
//!
//! The engine is only started when `RUSTIFY_NO_WEB_PLAYER` is not set and the
//! user is signed in (so nothing starts a helper without credentials). The
//! built-in librespot player is not available in the GPUI app: it needs audio
//! keys Spotify no longer hands out to most accounts. The config's
//! `playback_engine` is ignored.
//!
//! In debug builds `RUSTIFY_DEBUG_FAKE_PLAYER=1` fills the state with fake
//! tracks and keeps the engine off, for screenshots (see `debug.rs`).

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use gpui::{App, AppContext as _, Entity, Global};
use rustify_core::{
    audio::normalize::NormalizationLevel,
    item_id::{ItemId, ItemIdType},
    player::{PlayerCommand, PlayerEvent, item::PlaybackItem},
};
use rustify_model::Track;
use rustify_services::{
    webapi::WebApi,
    webplayer::backend::{self, WebPlayerEvent},
};

use crate::backend::Backend;

mod clock;
#[cfg(debug_assertions)]
mod debug;
mod queue;
mod state;

pub use queue::Repeat;
use state::{Command, PlayContext};
pub use state::{EngineState, PlaybackState, Status, format_time};

/// Environment variable that keeps the web player helper from starting.
const ENV_NO_WEB_PLAYER: &str = "RUSTIFY_NO_WEB_PLAYER";
/// Environment variable that turns Autoplay off (it is on without it).
const ENV_NO_AUTOPLAY: &str = "RUSTIFY_NO_AUTOPLAY";
/// Debug builds only: fake tracks instead of a player (see `debug.rs`).
const ENV_FAKE_PLAYER: &str = "RUSTIFY_DEBUG_FAKE_PLAYER";
/// How often the UI thread looks for engine events.
const EVENT_POLL: Duration = Duration::from_millis(40);
/// With no context to load metadata from, this many upcoming tracks are
/// fetched one by one.
const PREFETCH_UPCOMING: usize = 8;

/// Play something, optionally starting partway through a list.
#[allow(dead_code)] // built by the page views, which are in other branches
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

/// The engine, as far as the UI thread needs it.
struct Engine {
    send: Box<dyn Fn(PlayerCommand)>,
}

struct Playback {
    state: Entity<PlaybackState>,
    engine: Option<Engine>,
    /// Bumped by every `play`, so a context that finishes loading after the
    /// user asked for something else does not start.
    generation: u64,
    /// Items whose metadata is being fetched one by one.
    fetching: HashSet<ItemId>,
    /// Contexts already loaded (or loading) for their metadata.
    contexts_fetched: HashSet<String>,
    /// Contexts whose tracks could not be loaded (artists and shows are not
    /// supported): their tracks' details are fetched one by one instead.
    failed_contexts: HashSet<String>,
    /// Names of the contexts seen so far, for the "Next from" label.
    context_names: HashMap<String, String>,
}

impl Global for Playback {}

/// Creates the playback state, starts the engine (unless disabled) and
/// registers the Space shortcut. Call once, after `backend::init`.
pub fn init(cx: &mut App) {
    crate::views::PanelState::init(cx);

    let (volume, signed_in) = {
        let backend = cx.global::<Backend>();
        (backend.config.volume, backend.is_signed_in())
    };
    let disabled_reason = if std::env::var_os(ENV_NO_WEB_PLAYER).is_some() {
        Some("Player disabled (RUSTIFY_NO_WEB_PLAYER)")
    } else if cfg!(debug_assertions) && std::env::var_os(ENV_FAKE_PLAYER).is_some() {
        // The fake tracks have made-up ids that must never reach Spotify.
        Some("Player disabled (RUSTIFY_DEBUG_FAKE_PLAYER)")
    } else if !signed_in {
        Some("Not signed in. Log in with the Rustify (druid) app first.")
    } else {
        None
    };
    let engine_state = match disabled_reason {
        Some(reason) => EngineState::NotConnected(reason),
        None => EngineState::Running,
    };
    let state = cx.new(|_| {
        let mut state = PlaybackState::new(engine_state, volume, Instant::now());
        state.set_autoplay_enabled(std::env::var_os(ENV_NO_AUTOPLAY).is_none());
        state
    });

    let engine = match disabled_reason {
        Some(reason) => {
            log::info!("the web player is not started: {reason}");
            None
        }
        None => Some(start_engine(&state, cx)),
    };
    cx.set_global(Playback {
        state,
        engine,
        generation: 0,
        fetching: HashSet::new(),
        contexts_fetched: HashSet::new(),
        failed_contexts: HashSet::new(),
        context_names: HashMap::new(),
    });
    send(PlayerCommand::SetVolume { volume }, cx);

    // Space toggles play/pause unless a text field has focus. An interceptor
    // rather than a key binding: with nothing focused (the usual state after
    // clicking a row) there is no key context to hang a binding on.
    cx.intercept_keystrokes(|event, _window, cx| {
        let key = &event.keystroke;
        let plain = !(key.modifiers.control
            || key.modifiers.alt
            || key.modifiers.platform
            || key.modifiers.function);
        let typing = event
            .context_stack
            .iter()
            .any(|context| context.contains("Input"));
        if key.key == "space" && plain && !typing {
            toggle_play_pause(cx);
            cx.stop_propagation();
        }
    })
    .detach();

    #[cfg(debug_assertions)]
    debug::install_fake_player(cx);
}

/// The global playback state, for views to read and observe.
pub fn state(cx: &App) -> Entity<PlaybackState> {
    cx.global::<Playback>().state.clone()
}

fn start_engine(state: &Entity<PlaybackState>, cx: &mut App) -> Engine {
    let (events_tx, events_rx) = mpsc::channel::<WebPlayerEvent>();
    // The engine calls this on its own thread for everything it reports. It
    // does not follow the device's own Autoplay (`follow_autoplay` stays off):
    // the queue plays the radio itself.
    let (commands, _thread) = backend::start(move |event| {
        let _ = events_tx.send(event);
    });
    let weak = state.downgrade();
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(EVENT_POLL).await;
            while let Ok(event) = events_rx.try_recv() {
                if weak.upgrade().is_none() {
                    return;
                }
                cx.update(|cx| handle_event(event, cx));
            }
        }
    })
    .detach();
    Engine {
        send: Box::new(move |command| {
            if let Err(err) = commands.send(PlayerEvent::Command(command)) {
                log::warn!("web player: could not send a command: {err}");
            }
        }),
    }
}

// --- Actions for the views ---------------------------------------------------

/// Start playing `request`. See the module docs.
#[allow(dead_code)] // called by the page views, which are in other branches
pub fn play(request: PlayRequest, cx: &mut App) {
    let context_uri = request.context_uri.clone();

    if request.track_uris.is_empty() {
        let Some(uri) = context_uri else {
            log::warn!("play requested with neither tracks nor a context");
            return;
        };
        let generation = begin_play(Some(&uri), cx);
        load_context(uri, Some((generation, request.shuffle)), cx);
        return;
    }

    let (items, start) = playable_items(&request.track_uris, request.start_index);
    if items.is_empty() {
        // Leave what plays now (and its queue) alone.
        log::warn!("not playing: none of the requested items is a track");
        if state(cx).read(cx).status() == Status::Stopped {
            handle_event(
                WebPlayerEvent::LoadFailed("There is nothing to play here".into()),
                cx,
            );
        }
        return;
    }
    let generation = begin_play(context_uri.as_deref(), cx);
    start_items(items, start, request.shuffle, context_uri.clone(), cx);

    // Fill in titles and covers for tracks nobody told us about, and the
    // context's name for the "Next from" label.
    if let Some(uri) = context_uri {
        let named = apply_cached_context_name(&uri, cx);
        let missing = state(cx).read(cx).missing_metadata(PREFETCH_UPCOMING);
        if !missing.is_empty() {
            load_context(uri, None, cx);
        } else if !named {
            fetch_context_name(uri, generation, cx);
        }
    }
}

/// Only plain tracks play through the web player: the track ids of `uris`,
/// and the index in them of the item to start at. When the start item is
/// dropped the next playable one starts (past the end means the first, like
/// `PlayQueue::start`).
fn playable_items(uris: &[String], start_index: usize) -> (Vec<ItemId>, usize) {
    let mut items = Vec::with_capacity(uris.len());
    let mut start = 0;
    for (index, uri) in uris.iter().enumerate() {
        if index == start_index {
            start = items.len();
        }
        match ItemId::from_uri(uri).filter(|id| id.id_type == ItemIdType::Track) {
            Some(id) => items.push(id),
            None => log::warn!("not playing {uri}: only tracks are supported"),
        }
    }
    (items, start)
}

/// Invalidates contexts still loading for an earlier `play`, and gives a
/// context that failed before another chance.
fn begin_play(context_uri: Option<&str>, cx: &mut App) -> u64 {
    let playback = cx.global_mut::<Playback>();
    playback.generation += 1;
    if let Some(uri) = context_uri {
        playback.failed_contexts.remove(uri);
    }
    let generation = playback.generation;
    // Something is about to replace the queue (and a context that has to load
    // first leaves it as it is meanwhile): a radio arriving now is not wanted.
    state(cx).update(cx, |state, _| state.cancel_late_radio());
    generation
}

/// Tells playback about tracks a page already has, so the bar and queue can
/// show them without another request. Call before [`play`] or
/// [`add_to_queue`].
pub fn remember_tracks(tracks: impl IntoIterator<Item = Arc<Track>>, cx: &mut App) {
    state(cx).update(cx, |state, cx| {
        state.remember(tracks);
        cx.notify();
    });
}

/// Plays `track` after the current one (and before the rest of the context).
#[allow(dead_code)] // called by the track menus, which are in other branches
pub fn add_to_queue(track: Arc<Track>, cx: &mut App) {
    let id = track.id.0;
    remember_tracks([track], cx);
    update_state(cx, |state, _| state.add_to_queue(id));
}

pub fn toggle_play_pause(cx: &mut App) {
    let command = update_state(cx, |state, now| state.toggle_play(now));
    run(command, cx);
}

pub fn next(cx: &mut App) {
    let command = update_state(cx, |state, now| state.next(now));
    run(command, cx);
}

pub fn previous(cx: &mut App) {
    let command = update_state(cx, |state, now| state.previous(now));
    run(command, cx);
}

/// Seek to `fraction` (0 to 1) of the current track.
pub fn seek_fraction(fraction: f64, cx: &mut App) {
    let command = update_state(cx, |state, now| {
        let duration = state.duration_ms()?;
        state.seek((duration as f64 * fraction.clamp(0., 1.)) as u64, now)
    });
    run(command, cx);
}

pub fn toggle_shuffle(cx: &mut App) {
    update_state(cx, |state, _| state.toggle_shuffle());
}

pub fn cycle_repeat(cx: &mut App) {
    update_state(cx, |state, _| state.cycle_repeat());
}

/// Volume from 0 to 1.
pub fn set_volume(volume: f64, cx: &mut App) {
    let volume = update_state(cx, |state, _| state.set_volume(volume));
    send(PlayerCommand::SetVolume { volume }, cx);
}

pub fn toggle_mute(cx: &mut App) {
    let volume = update_state(cx, |state, _| state.toggle_mute());
    send(PlayerCommand::SetVolume { volume }, cx);
}

// --- Internals ------------------------------------------------------------------

/// Runs `f` on the state with the current time, and notifies observers.
fn update_state<R>(cx: &mut App, f: impl FnOnce(&mut PlaybackState, Instant) -> R) -> R {
    let result = state(cx).update(cx, |state, cx| {
        let result = f(state, Instant::now());
        cx.notify();
        result
    });
    fetch_radio_if_needed(cx);
    result
}

fn handle_event(event: WebPlayerEvent, cx: &mut App) {
    // The queue rewound to its first item without a `Load`, so nothing else
    // has asked for its details.
    let changes_current = matches!(event, WebPlayerEvent::Stopped);
    let outcome = state(cx).update(cx, |state, cx| {
        let outcome = state.apply_event(event, Instant::now());
        if outcome.changed {
            cx.notify();
        }
        outcome
    });
    run(outcome.command, cx);
    fetch_radio_if_needed(cx);
    if changes_current {
        fetch_missing_metadata(0, cx);
    }
}

fn send(command: PlayerCommand, cx: &App) {
    if let Some(engine) = &cx.global::<Playback>().engine {
        (engine.send)(command);
    }
}

/// Carries a command out. Loading also makes sure the new track's details are
/// being fetched.
fn run(command: Option<Command>, cx: &mut App) {
    let Some(command) = command else { return };
    match command {
        Command::Load(id) => {
            if cx.global::<Playback>().engine.is_none() {
                let message = match state(cx).read(cx).engine() {
                    EngineState::NotConnected(reason) => reason,
                    EngineState::Running => "The player is not running",
                };
                handle_event(WebPlayerEvent::LoadFailed(message.into()), cx);
                return;
            }
            send(
                PlayerCommand::LoadQueue {
                    items: vec![PlaybackItem {
                        item_id: id,
                        norm_level: NormalizationLevel::Track,
                    }],
                    position: 0,
                },
                cx,
            );
            let upcoming = if context_supplies_metadata(cx) {
                0
            } else {
                PREFETCH_UPCOMING
            };
            fetch_missing_metadata(upcoming, cx);
        }
        // The engine let go of the track when another client took the device
        // but kept it queued: the seek tells it where we are, and a resume
        // with nothing loaded then plays it again from there.
        Command::Restart(ms) => {
            send(
                PlayerCommand::Seek {
                    position: Duration::from_millis(ms),
                },
                cx,
            );
            send(PlayerCommand::Resume, cx);
        }
        Command::Pause => send(PlayerCommand::Pause, cx),
        Command::Resume => send(PlayerCommand::Resume, cx),
        Command::Seek(ms) => send(
            PlayerCommand::Seek {
                position: Duration::from_millis(ms),
            },
            cx,
        ),
        Command::Next => send(PlayerCommand::Next, cx),
    }
}

fn start_items(
    items: Vec<ItemId>,
    start: usize,
    shuffle: bool,
    context_uri: Option<String>,
    cx: &mut App,
) {
    let context = context_uri.map(|uri| PlayContext { uri, name: None });
    let command = update_state(cx, |state, now| {
        state.start(items, start, shuffle, context, now)
    });
    run(command, cx);
}

/// The current context's loading fills in the upcoming tracks' details, so
/// they need no requests of their own.
fn context_supplies_metadata(cx: &App) -> bool {
    let failed = &cx.global::<Playback>().failed_contexts;
    state(cx)
        .read(cx)
        .context()
        .is_some_and(|context| !failed.contains(&context.uri))
}

/// Fetches details for the current track and the next `upcoming`, one request
/// each.
fn fetch_missing_metadata(upcoming: usize, cx: &mut App) {
    let missing = state(cx).read(cx).missing_metadata(upcoming);
    for id in missing {
        if id.id_type != ItemIdType::Track || !cx.global_mut::<Playback>().fetching.insert(id) {
            continue;
        }
        let task = cx
            .background_executor()
            .spawn(async move { WebApi::global().get_track(&id.to_base62()) });
        cx.spawn(async move |cx| {
            let result = task.await;
            cx.update(|cx| {
                cx.global_mut::<Playback>().fetching.remove(&id);
                match result {
                    Ok(track) => remember_tracks([track], cx),
                    Err(err) => log::warn!("could not load a track's details: {err}"),
                }
            });
        })
        .detach();
    }
}

/// When the queue needs its radio (see `PlaybackState::take_radio_request`),
/// fetches it on a background thread and gives the tracks to the queue. The
/// state drops the answer when another `play` has started since. Called after
/// every change, so it is cheap when there is nothing to do.
fn fetch_radio_if_needed(cx: &mut App) {
    let Some(request) = state(cx).update(cx, |state, _| state.take_radio_request()) else {
        return;
    };
    let Some(seed) = request.seed.to_uri() else {
        update_state(cx, |state, _| state.fail_radio(request));
        return;
    };
    let task = cx
        .background_executor()
        .spawn(async move { fetch_radio(&seed) });
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| match result {
            Ok(tracks) => {
                let ids: Vec<ItemId> = tracks.iter().map(|track| track.id.0).collect();
                // Titles and covers for the queue and the bar, without a
                // request per track.
                remember_tracks(tracks, cx);
                let command = update_state(cx, |state, now| state.finish_radio(request, ids, now));
                run(command, cx);
            }
            Err(message) => {
                log::warn!("could not load the radio for autoplay: {message}");
                update_state(cx, |state, _| state.fail_radio(request));
            }
        });
    })
    .detach();
}

/// Blocking: the playable tracks of the radio of `track_uri`, in its order.
fn fetch_radio(track_uri: &str) -> Result<Vec<Arc<Track>>, String> {
    let api = WebApi::global();
    let playlist_uri = api
        .get_track_radio(track_uri)
        .map_err(|e| e.to_string())?
        .ok_or("Spotify has no radio for this track")?;
    let id = playlist_uri
        .strip_prefix("spotify:playlist:")
        .ok_or("the radio is not a playlist")?;
    let (tracks, _) = api.get_playlist_tracks(id).map_err(|e| e.to_string())?;
    Ok(tracks
        .into_iter()
        .filter(|track| !track.is_local && !track.is_unavailable())
        .collect())
}

/// Loads a context's tracks on a background thread. With `start`, playback
/// begins when they arrive, unless another `play` has happened since;
/// without, the tracks are only remembered.
fn load_context(uri: String, start: Option<(u64, bool)>, cx: &mut App) {
    {
        let playback = cx.global_mut::<Playback>();
        if start.is_none() && !playback.contexts_fetched.insert(uri.clone()) {
            return;
        }
    }
    let fetch_uri = uri.clone();
    let task = cx
        .background_executor()
        .spawn(async move { fetch_context(&fetch_uri) });
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| match result {
            Ok(loaded) => finish_context(uri, loaded, start, cx),
            Err(message) => {
                log::warn!("could not load {uri}: {message}");
                let playback = cx.global_mut::<Playback>();
                playback.contexts_fetched.remove(&uri);
                playback.failed_contexts.insert(uri);
                match start {
                    Some((generation, _)) => {
                        if generation == current_generation(cx) {
                            handle_event(WebPlayerEvent::LoadFailed(message), cx);
                        }
                    }
                    // Without the context, the queue rows would stay on
                    // "Loading…": ask for the upcoming tracks one by one.
                    None => fetch_missing_metadata(PREFETCH_UPCOMING, cx),
                }
            }
        });
    })
    .detach();
}

fn current_generation(cx: &App) -> u64 {
    cx.global::<Playback>().generation
}

struct LoadedContext {
    tracks: Vec<Arc<Track>>,
    name: Option<String>,
}

fn finish_context(uri: String, loaded: LoadedContext, start: Option<(u64, bool)>, cx: &mut App) {
    let items: Vec<ItemId> = loaded.tracks.iter().map(|track| track.id.0).collect();
    let name = loaded.name;
    remember_tracks(loaded.tracks, cx);
    if let Some((generation, shuffle)) = start
        && generation == current_generation(cx)
    {
        if items.is_empty() {
            handle_event(
                WebPlayerEvent::LoadFailed("There is nothing to play here".into()),
                cx,
            );
            return;
        }
        start_items(items, 0, shuffle, Some(uri.clone()), cx);
    }
    // After `start_items`, which replaces the context. Ignored when the
    // current context is a different one.
    if let Some(name) = name {
        cx.global_mut::<Playback>()
            .context_names
            .insert(uri.clone(), name.clone());
        update_state(cx, |state, _| state.set_context_name(&uri, name));
    }
}

/// Gives the current context the name remembered for `uri`, if there is one.
fn apply_cached_context_name(uri: &str, cx: &mut App) -> bool {
    let Some(name) = cx.global::<Playback>().context_names.get(uri).cloned() else {
        return false;
    };
    update_state(cx, |state, _| state.set_context_name(uri, name));
    true
}

/// Looks up just the name of a context on a background thread, for the "Next
/// from" label. Dropped when another `play` has happened since.
fn fetch_context_name(uri: String, generation: u64, cx: &mut App) {
    let lookup_uri = uri.clone();
    let task = cx
        .background_executor()
        .spawn(async move { lookup_context_name(&lookup_uri) });
    cx.spawn(async move |cx| {
        let name = task.await;
        cx.update(|cx| {
            let Some(name) = name else { return };
            cx.global_mut::<Playback>()
                .context_names
                .insert(uri.clone(), name.clone());
            if generation == current_generation(cx) {
                update_state(cx, |state, _| state.set_context_name(&uri, name));
            }
        });
    })
    .detach();
}

/// Blocking: a context's name with the cheapest request there is.
fn lookup_context_name(uri: &str) -> Option<String> {
    let api = WebApi::global();
    let parts: Vec<&str> = uri.split(':').collect();
    match parts.as_slice() {
        ["spotify", "playlist", id] => api.get_playlist(id).ok().map(|p| p.name.to_string()),
        ["spotify", "album", id] => api.get_album(id).ok().map(|a| a.data.name.to_string()),
        ["spotify", "user", _, "collection"] | ["spotify", "collection", "tracks"] => {
            Some("Liked Songs".to_string())
        }
        _ => None,
    }
}

/// Blocking: the playable tracks of a playlist, album or Liked Songs.
fn fetch_context(uri: &str) -> Result<LoadedContext, String> {
    let api = WebApi::global();
    let parts: Vec<&str> = uri.split(':').collect();
    let (tracks, name) = match parts.as_slice() {
        ["spotify", "playlist", id] => {
            let (tracks, _) = api.get_playlist_tracks(id).map_err(|e| e.to_string())?;
            let name = api.get_playlist(id).ok().map(|p| p.name.to_string());
            (tracks.into_iter().collect::<Vec<_>>(), name)
        }
        ["spotify", "album", id] => {
            let album = api.get_album(id).map_err(|e| e.to_string())?.data;
            let name = album.name.to_string();
            (
                album.into_tracks_with_context().into_iter().collect(),
                Some(name),
            )
        }
        ["spotify", "user", _, "collection"] | ["spotify", "collection", "tracks"] => {
            let tracks = api.get_saved_tracks().map_err(|e| e.to_string())?;
            (
                tracks.into_iter().collect(),
                Some("Liked Songs".to_string()),
            )
        }
        _ => return Err("Playing this from its play button is not supported yet".into()),
    };
    // Local files and tracks Spotify says are unavailable cannot be played.
    let tracks = tracks
        .into_iter()
        .filter(|track| !track.is_local && !track.is_unavailable())
        .collect();
    Ok(LoadedContext { tracks, name })
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "spotify:track:4uLU6hMCjMI75M1A2tKUQC";
    const B: &str = "spotify:track:0VjIjW4GlUZAMYd2vXMi3b";
    const C: &str = "spotify:track:7qiZfU4dY1lWllzX7mPBI3";
    const EPISODE: &str = "spotify:episode:512ojhOuo1ktJprKbVcKyQ";
    const LOCAL: &str = "spotify:local:Artist::Album:Title:100";

    fn uris(list: &[&str]) -> Vec<String> {
        list.iter().map(|uri| uri.to_string()).collect()
    }

    fn base62(id: ItemId) -> String {
        id.to_base62()
    }

    #[test]
    fn the_start_index_follows_its_track_past_dropped_items() {
        let (items, start) = playable_items(&uris(&[A, B, C]), 1);
        assert_eq!((items.len(), start), (3, 1));

        // Items before the start are dropped: the index shifts down.
        let (items, start) = playable_items(&uris(&[EPISODE, LOCAL, A, B]), 3);
        assert_eq!(base62(items[start]), "0VjIjW4GlUZAMYd2vXMi3b");
        assert_eq!((items.len(), start), (2, 1));
    }

    #[test]
    fn a_dropped_start_item_starts_the_next_playable_one() {
        let (items, start) = playable_items(&uris(&[A, EPISODE, LOCAL, B, C]), 1);
        assert_eq!(items.len(), 3);
        assert_eq!(base62(items[start]), "0VjIjW4GlUZAMYd2vXMi3b");
        // With nothing playable after it, the index falls past the end, which
        // the queue turns into the first track.
        let (items, start) = playable_items(&uris(&[A, B, EPISODE]), 2);
        assert_eq!((items.len(), start), (2, 2));
    }

    #[test]
    fn nothing_playable_gives_no_items() {
        let (items, _) = playable_items(&uris(&[EPISODE, LOCAL]), 0);
        assert!(items.is_empty());
    }
}
