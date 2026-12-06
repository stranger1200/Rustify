//! What the player bar and right panel show, and the rules that move it.
//!
//! [`PlaybackState`] is plain data plus pure transitions: user actions
//! (`toggle_play`, `next`, `seek`, ...) and engine events ([`apply_event`])
//! both return the [`Command`] the engine should be sent, if any. The glue in
//! `playback.rs` wraps it in an `Entity` and carries the commands out, so all
//! of this is unit tested without GPUI or a running engine.
//!
//! The engine plays exactly one track per `Load`; Rustify's own [`PlayQueue`]
//! decides what comes next. The engine therefore tells us a track is over by
//! reporting `Stopped` (its queue of one ran out) while we think we are
//! playing or paused (a pause can arrive just as the end does), which is when
//! the next track is loaded.
//!
//! When another Spotify client takes the device in the middle of a track, the
//! engine lets go and says so with `TakenOver`. Rustify then shows the track
//! paused where it was and sends nothing: loading anything would take the
//! device back from what the user just started. The engine holds nothing
//! playing then, so Play starts the track again from that position
//! ([`Command::Restart`]) instead of resuming it.
//!
//! Autoplay is ours to drive, because the device does not continue a track it
//! was given on its own. Once [`RADIO_LOOKAHEAD`] or fewer items are left after
//! the current one, [`take_radio_request`] asks the glue for the radio of the
//! last item of the queue that is not an autoplay one (in play order, so a
//! track the user queued last is the seed); asking this early gives a slow
//! answer (two HTTP calls, a retry after a 429) time to arrive before the
//! queue ends. The tracks that come back join the queue as autoplay items
//! ([`finish_radio`]), so the last item is no longer the last and the normal
//! advance plays them with no gap. Further requests, when the autoplay items
//! run low, keep the same seed, and go by the autoplay item that plays once
//! that radio has nothing new. When the queue ends with nothing to continue
//! it, it rewinds to its first item, stopped at 0:00, like Spotify does (and
//! asks again, from scratch, on the next pass). Radio tracks that arrive
//! within [`RADIO_LATE_GRACE`] after that are started anyway, unless the user
//! has done anything with the queue since: the user would rather have music
//! after a short silence than a rewound queue.
//!
//! [`take_radio_request`]: PlaybackState::take_radio_request
//! [`finish_radio`]: PlaybackState::finish_radio
//! [`apply_event`]: PlaybackState::apply_event

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use rustify_core::item_id::{ItemId, ItemIdType};
use rustify_model::Track;
use rustify_services::webplayer::backend::WebPlayerEvent;

use super::{
    clock::Clock,
    queue::{PlayQueue, Repeat, random_seed},
};

/// "Previous" restarts the track when it is further along than this, like the
/// engine's own rule.
const RESTART_AFTER_MS: u64 = 3_000;
/// The volume un-muting returns to when the remembered one is silent.
const DEFAULT_VOLUME: f64 = 0.5;
/// At most this many radio tracks join the queue per request.
const RADIO_CAP: usize = 50;
/// Radio tracks arriving this long after the queue ended still start playing.
const RADIO_LATE_GRACE: Duration = Duration::from_secs(5);
/// The radio is asked for when this many items or fewer play after the
/// current one.
const RADIO_LOOKAHEAD: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Nothing is playing: no track, the queue ended, or loading failed.
    Stopped,
    /// A track was requested and the engine has not started it yet.
    Loading,
    Playing,
    Paused,
}

/// Whether there is an engine to send commands to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineState {
    /// No engine; the reason is for the player bar.
    NotConnected(&'static str),
    Running,
}

/// What the engine should do. Volume is not here: it needs no state check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Play this item from the start (replacing whatever plays).
    Load(ItemId),
    /// Another client took the device and the engine let go of our track:
    /// play the current item again from this position (in milliseconds).
    Restart(u64),
    Pause,
    Resume,
    Seek(u64),
    /// The user skipped past the last item. The engine ends the track and
    /// answers with `Stopped`, which rewinds the queue like any other end.
    Next,
}

/// The list playback came from, for the "Next from" label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayContext {
    pub uri: String,
    pub name: Option<String>,
}

/// A request for the radio of `seed`, handed to the glue by
/// [`PlaybackState::take_radio_request`] and handed back with the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RadioRequest {
    /// The play request this belongs to: the answer is dropped when another
    /// one has started since.
    generation: u64,
    /// How many times the queue had rewound when it was made: an answer from
    /// an earlier pass says nothing about this one.
    pass: u64,
    /// The seed is the autoplay item that played (see `take_radio_request`),
    /// not the one the radio was first asked for.
    fallback: bool,
    pub seed: ItemId,
}

pub struct PlaybackState {
    queue: PlayQueue,
    /// Metadata for every item we have seen. The queue holds ids only.
    tracks: HashMap<ItemId, Arc<Track>>,
    status: Status,
    clock: Clock,
    repeat: Repeat,
    shuffle: bool,
    volume: f64,
    /// The volume to return to when un-muting; `Some` while muted.
    muted_from: Option<f64>,
    context: Option<PlayContext>,
    /// The last playback error, shown until something plays.
    error: Option<String>,
    engine: EngineState,
    /// A `Load` was sent and the engine has not answered with `Playing` yet.
    /// Everything the engine says about the previous track is stale until then.
    awaiting_play: bool,
    /// The load awaited is a `Restart` after a takeover. The engine may have
    /// nothing to restart (it ended its queue meanwhile) and says `Stopped`,
    /// which must not be taken for the previous track ending.
    restarting: bool,
    /// Consecutive unplayable tracks skipped, so a queue of nothing but
    /// unplayable tracks does not loop forever.
    skipped_in_a_row: usize,
    /// An `Unplayable` was just handled; the `LoadFailed` that follows it
    /// belongs to the skipped track, not to the one now loading.
    failure_handled: bool,
    /// Autoplay is on (see `set_autoplay_enabled`).
    autoplay_enabled: bool,
    /// Counts `start`s, which replace the queue: a radio answer for an older
    /// one is stale.
    generation: u64,
    /// The track the radio of the current queue was first asked for: the last
    /// one that was not an autoplay item. Later requests (when the autoplay
    /// items run low) use it too, so the radio does not drift.
    radio_seed: Option<ItemId>,
    /// The radio of `radio_seed` has nothing new for the queue (Spotify
    /// answers with the same playlist every time), so requests now go by the
    /// autoplay item that plays, which drifts on from the seed but keeps going.
    radio_seed_used_up: bool,
    radio_in_flight: bool,
    /// The radio failed or had nothing new: do not ask again for this queue.
    radio_exhausted: bool,
    /// When the queue last ran out and rewound, until something else loads.
    rewound_at: Option<Instant>,
    /// How many times the queue has rewound.
    pass: u64,
    /// Another client took the device (`TakenOver`): the track is shown paused
    /// but the engine has nothing loaded, so Play must load it again.
    released: bool,
}

/// What an engine event changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub command: Option<Command>,
    /// Views need to redraw. False for plain progress reports while playing:
    /// the player bar extrapolates the position itself.
    pub changed: bool,
}

impl PlaybackState {
    pub fn new(engine: EngineState, volume: f64, now: Instant) -> Self {
        Self {
            queue: PlayQueue::default(),
            tracks: HashMap::new(),
            status: Status::Stopped,
            clock: Clock::new(now),
            repeat: Repeat::Off,
            shuffle: false,
            volume: volume.clamp(0.0, 1.0),
            muted_from: None,
            context: None,
            error: None,
            engine,
            awaiting_play: false,
            restarting: false,
            skipped_in_a_row: 0,
            failure_handled: false,
            autoplay_enabled: true,
            generation: 0,
            radio_seed: None,
            radio_seed_used_up: false,
            radio_in_flight: false,
            radio_exhausted: false,
            rewound_at: None,
            pass: 0,
            released: false,
        }
    }

    // --- Reading ----------------------------------------------------------

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn engine(&self) -> EngineState {
        self.engine
    }

    pub fn queue(&self) -> &PlayQueue {
        &self.queue
    }

    pub fn current_id(&self) -> Option<ItemId> {
        self.queue.current()
    }

    pub fn track(&self, id: ItemId) -> Option<&Arc<Track>> {
        self.tracks.get(&id)
    }

    pub fn current_track(&self) -> Option<&Arc<Track>> {
        self.current_id().and_then(|id| self.track(id))
    }

    /// The current track's length. `None` when unknown or reported as zero.
    pub fn duration_ms(&self) -> Option<u64> {
        self.current_track()
            .map(|track| track.duration.as_millis() as u64)
            .filter(|&ms| ms > 0)
    }

    pub fn position_ms(&self, now: Instant) -> u64 {
        self.clock.position_ms(now, self.duration_ms())
    }

    /// The position clock is running, so views showing it must tick.
    pub fn is_ticking(&self) -> bool {
        self.clock.is_running()
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    /// 0.0 to 1.0, 0 while muted.
    pub fn volume(&self) -> f64 {
        if self.muted_from.is_some() {
            0.0
        } else {
            self.volume
        }
    }

    pub fn is_muted(&self) -> bool {
        self.muted_from.is_some()
    }

    pub fn context(&self) -> Option<&PlayContext> {
        self.context.as_ref()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Items the metadata for which is still missing, the first `limit` of
    /// what plays now and next.
    pub fn missing_metadata(&self, limit: usize) -> Vec<ItemId> {
        self.queue
            .current()
            .into_iter()
            .chain(self.queue.next_items(limit))
            .filter(|id| !self.tracks.contains_key(id))
            .collect()
    }

    // --- Metadata ---------------------------------------------------------

    pub fn remember(&mut self, tracks: impl IntoIterator<Item = Arc<Track>>) {
        for track in tracks {
            self.tracks.insert(track.id.0, track);
        }
    }

    pub fn set_context_name(&mut self, uri: &str, name: String) {
        if let Some(context) = self.context.as_mut().filter(|c| c.uri == uri) {
            context.name = Some(name);
        }
    }

    // --- Autoplay ---------------------------------------------------------

    /// Turns following the radio at the end of the queue on or off. On by
    /// default.
    pub fn set_autoplay_enabled(&mut self, enabled: bool) {
        self.autoplay_enabled = enabled;
    }

    /// Whether the queue needs its radio now: autoplay is on, a real engine
    /// plays, [`RADIO_LOOKAHEAD`] or fewer items follow the current one (repeat
    /// off), and no request is out or has come to nothing. Returns what to ask
    /// for and marks it as asked, so call [`finish_radio`] or [`fail_radio`]
    /// with the answer. Cheap, so the glue calls it after every change.
    ///
    /// The seed is the last item of the queue that is not an autoplay one, so
    /// a second request continues the same radio instead of drifting off what
    /// the user played. Only when that radio has nothing new left does the
    /// autoplay item that plays become the seed.
    ///
    /// [`finish_radio`]: Self::finish_radio
    /// [`fail_radio`]: Self::fail_radio
    pub fn take_radio_request(&mut self) -> Option<RadioRequest> {
        if !self.autoplay_enabled
            || self.engine != EngineState::Running
            || self.radio_in_flight
            || self.radio_exhausted
            || self.status == Status::Stopped
            // Radio tracks only join a context; with none there is nothing to ask for.
            || self.queue.len() == 0
            // With repeat on the queue never runs out.
            || self.repeat != Repeat::Off
            || self.queue.remaining() > RADIO_LOOKAHEAD
        {
            return None;
        }
        let (seed, fallback) = if !self.queue.has_autoplay() {
            let seed = self.queue.last_non_autoplay_track()?;
            self.radio_seed = Some(seed);
            self.radio_seed_used_up = false;
            (seed, false)
        } else if !self.radio_seed_used_up {
            (self.radio_seed?, false)
        } else if self.queue.is_autoplay_current() {
            let current = self
                .queue
                .current()
                .filter(|id| id.id_type == ItemIdType::Track)?;
            (current, true)
        } else {
            // The radio of the playing autoplay item continues the queue, so
            // wait until one plays.
            return None;
        };
        self.radio_in_flight = true;
        Some(RadioRequest {
            generation: self.generation,
            pass: self.pass,
            fallback,
            seed,
        })
    }

    /// The radio's tracks, in the radio's order. They join the queue as
    /// autoplay items (without the seed, anything already queued, and past the
    /// cap), and the queue goes on into them when the current track ends.
    /// Dropped when another play request has started since. When the queue
    /// ended in the last few seconds and rewound, they are started instead.
    /// With nothing new in them the radio counts as used up for this queue.
    pub fn finish_radio(
        &mut self,
        request: RadioRequest,
        tracks: impl IntoIterator<Item = ItemId>,
        now: Instant,
    ) -> Option<Command> {
        if request.generation != self.generation {
            log::debug!("dropping a radio that belongs to an earlier play request");
            return None;
        }
        self.radio_in_flight = false;
        let ended_just_now = self.status == Status::Stopped
            && self
                .rewound_at
                .is_some_and(|at| now.saturating_duration_since(at) <= RADIO_LATE_GRACE);
        if self.status == Status::Stopped && !ended_just_now {
            // Too late: the queue has been standing at its start for a while.
            return None;
        }
        if ended_just_now && self.queue.user_queue().next().is_some() {
            // The user queue plays first, and Play then starts that: the radio
            // would only be left at the end of the rewound queue.
            return None;
        }
        let stale_pass = request.pass != self.pass;
        let tracks = tracks.into_iter().filter(|&id| id != request.seed);
        if self.queue.append_autoplay(tracks, RADIO_CAP) == 0 {
            if stale_pass {
                // Asked before the queue last rewound: nothing is known about
                // the radio of this pass.
                return None;
            }
            // The seed's own radio is used up: go on by the autoplay item that
            // plays (the next `take_radio_request` asks), once. When that has
            // nothing new either, the queue ends.
            if Some(request.seed) == self.radio_seed
                && !self.radio_seed_used_up
                && self.queue.has_autoplay()
            {
                self.radio_seed_used_up = true;
            } else {
                self.radio_exhausted = true;
            }
            return None;
        }
        if self.radio_seed.is_none() {
            // The rewind forgot the seed, which this request knows.
            self.radio_seed = Some(request.seed);
            self.radio_seed_used_up = request.fallback;
        }
        if !ended_just_now {
            return None;
        }
        let first = self.queue.jump_to_autoplay()?;
        self.skipped_in_a_row = 0;
        Some(self.load(first, now))
    }

    /// The radio could not be loaded: the queue ends as it would without
    /// autoplay, and nothing more is asked for it.
    pub fn fail_radio(&mut self, request: RadioRequest) {
        if request.generation == self.generation {
            self.radio_in_flight = false;
            // A failure from before the queue last rewound is not this pass's.
            self.radio_exhausted |= request.pass == self.pass;
        }
    }

    // --- User actions -----------------------------------------------------

    /// Starts `items` from `start` (see [`PlayQueue::start`]). `shuffle`
    /// is an explicit "shuffle play": it turns shuffle on and picks a random
    /// first item. Otherwise a shuffle already on stays on, with the chosen
    /// item first.
    pub fn start(
        &mut self,
        items: Vec<ItemId>,
        start: usize,
        shuffle: bool,
        context: Option<PlayContext>,
        now: Instant,
    ) -> Option<Command> {
        if shuffle {
            self.shuffle = true;
        }
        self.context = context;
        let first = self
            .queue
            .start(items, start, self.shuffle, shuffle, random_seed())?;
        self.generation += 1;
        self.radio_seed = None;
        self.radio_seed_used_up = false;
        self.radio_in_flight = false;
        self.radio_exhausted = false;
        self.skipped_in_a_row = 0;
        Some(self.load(first, now))
    }

    /// Play/pause. From "stopped" with a track still loaded, plays it again.
    pub fn toggle_play(&mut self, now: Instant) -> Option<Command> {
        match self.status {
            Status::Playing => {
                self.status = Status::Paused;
                self.clock.set_running(false, now);
                Some(Command::Pause)
            }
            Status::Paused if self.released => {
                let position = self.position_ms(now);
                self.queue.current()?;
                self.begin_load(position, now);
                self.restarting = true;
                Some(Command::Restart(position))
            }
            Status::Paused => {
                self.status = Status::Playing;
                self.clock.set_running(true, now);
                Some(Command::Resume)
            }
            Status::Stopped => self.queue.current().map(|id| self.load(id, now)),
            Status::Loading => None,
        }
    }

    /// The next button: skips even with repeat-one. Past the end of the queue
    /// the track playing now is still going, so the engine is asked to end it
    /// (`Stopped`, which rewinds like any other end of the queue, or starts
    /// the radio when it has just arrived). Until it answers, nothing here
    /// changes.
    pub fn next(&mut self, now: Instant) -> Option<Command> {
        self.queue.current()?;
        self.skipped_in_a_row = 0;
        match self.queue.advance(false, self.repeat, random_seed()) {
            Some(id) => Some(self.load(id, now)),
            None if matches!(self.status, Status::Playing | Status::Paused) => Some(Command::Next),
            None => None,
        }
    }

    /// The previous button: restarts the track when it has played for a
    /// while, otherwise goes back.
    pub fn previous(&mut self, now: Instant) -> Option<Command> {
        self.queue.current()?;
        if self.status != Status::Stopped && self.position_ms(now) > RESTART_AFTER_MS {
            return self.seek(0, now);
        }
        let id = self.queue.previous()?;
        Some(self.load(id, now))
    }

    pub fn seek(&mut self, ms: u64, now: Instant) -> Option<Command> {
        if !matches!(self.status, Status::Playing | Status::Paused) {
            return None;
        }
        let ms = self.duration_ms().map_or(ms, |duration| ms.min(duration));
        self.clock.set(ms, now);
        Some(Command::Seek(ms))
    }

    pub fn toggle_shuffle(&mut self) {
        self.cancel_late_radio();
        self.shuffle = !self.shuffle;
        self.queue.set_shuffle(self.shuffle, random_seed());
    }

    pub fn cycle_repeat(&mut self) {
        self.cancel_late_radio();
        self.repeat = self.repeat.cycle();
    }

    /// Dragging the slider: a volume above zero also un-mutes.
    pub fn set_volume(&mut self, volume: f64) -> f64 {
        let volume = volume.clamp(0.0, 1.0);
        self.volume = volume;
        self.muted_from = None;
        volume
    }

    /// The volume the engine should now have. Un-muting (or pressing mute with
    /// the slider already at zero) never leaves it silent.
    pub fn toggle_mute(&mut self) -> f64 {
        let restored = match self.muted_from.take() {
            Some(before) => before,
            None if self.volume <= 0.0 => 0.0,
            None => {
                self.muted_from = Some(self.volume);
                return 0.0;
            }
        };
        self.volume = if restored > 0.0 {
            restored
        } else {
            DEFAULT_VOLUME
        };
        self.volume
    }

    pub fn add_to_queue(&mut self, id: ItemId) {
        self.cancel_late_radio();
        self.queue.add_to_queue(id);
    }

    /// The user is doing something with the queue (or a context to play is
    /// still loading): a radio that arrives late must not start playing
    /// behind their back. Loading anything does this too.
    pub fn cancel_late_radio(&mut self) {
        self.rewound_at = None;
    }

    // --- Engine events ----------------------------------------------------

    pub fn apply_event(&mut self, event: WebPlayerEvent, now: Instant) -> Outcome {
        let changed = Outcome {
            command: None,
            changed: true,
        };
        match event {
            WebPlayerEvent::Loading(id) => {
                if Some(id) == self.queue.current() && self.status != Status::Playing {
                    self.status = Status::Loading;
                }
                changed
            }
            WebPlayerEvent::Playing(id, position) => {
                if Some(id) != self.queue.current() {
                    log::debug!("ignoring Playing for a track that is no longer current");
                    return Outcome::default();
                }
                self.awaiting_play = false;
                self.restarting = false;
                // The engine plays it, so it did not let go of it.
                self.released = false;
                self.skipped_in_a_row = 0;
                self.error = None;
                self.status = Status::Playing;
                self.clock.set(position.as_millis() as u64, now);
                self.clock.set_running(true, now);
                changed
            }
            WebPlayerEvent::Progress(position) => {
                if self.awaiting_play || !matches!(self.status, Status::Playing | Status::Paused) {
                    return Outcome::default();
                }
                self.clock.set(position.as_millis() as u64, now);
                Outcome {
                    command: None,
                    changed: self.status == Status::Paused,
                }
            }
            WebPlayerEvent::Pausing => {
                if self.awaiting_play || self.status != Status::Playing {
                    return Outcome::default();
                }
                self.status = Status::Paused;
                self.clock.set_running(false, now);
                changed
            }
            WebPlayerEvent::Resuming => {
                if self.awaiting_play || self.status != Status::Paused {
                    return Outcome::default();
                }
                self.status = Status::Playing;
                self.released = false;
                self.clock.set_running(true, now);
                changed
            }
            WebPlayerEvent::Stopped => {
                if self.awaiting_play && self.restarting {
                    // The engine had nothing to restart: its queue ended while
                    // our request was on its way. Nothing plays; at the end of
                    // the queue it rewinds like any other end.
                    if self.queue.has_next(self.repeat) {
                        self.stop(now);
                    } else {
                        self.rewind(now);
                    }
                    return changed;
                }
                if self.awaiting_play {
                    // The previous track ending (or being replaced) while a
                    // new one is already requested.
                    return Outcome::default();
                }
                // Every `Stopped` means the engine's queue is over, which is
                // also what a skip past the end or a pause during the grace
                // period at the end comes to. So a paused track goes on (or
                // rewinds) like a playing one; only when nothing was loaded
                // is there nothing to advance from.
                let ended_by_itself = matches!(self.status, Status::Playing | Status::Paused);
                if ended_by_itself {
                    Outcome {
                        command: self.advance(true, now),
                        changed: true,
                    }
                } else {
                    self.stop(now);
                    changed
                }
            }
            WebPlayerEvent::TakenOver(position) => {
                if self.awaiting_play || !matches!(self.status, Status::Playing | Status::Paused) {
                    // From before the load we asked for, or with nothing
                    // playing to take over.
                    log::debug!("ignoring TakenOver while nothing of ours plays");
                    return Outcome::default();
                }
                log::info!("another client took the device; pausing here");
                self.status = Status::Paused;
                self.released = true;
                self.clock.set_running(false, now);
                self.clock.set(position.as_millis() as u64, now);
                changed
            }
            // Only sent with the engine's `follow_autoplay`, which is off:
            // the device does not continue a track it was given alone.
            WebPlayerEvent::AutoplayOffered(_) | WebPlayerEvent::Autoplaying(..) => {
                Outcome::default()
            }
            WebPlayerEvent::Unplayable(id) => {
                log::warn!("track is unplayable; skipping it");
                if Some(id) != self.queue.current() {
                    return Outcome::default();
                }
                self.skipped_in_a_row += 1;
                let command = if self.skipped_in_a_row > self.queue.len() {
                    self.stop(now);
                    None
                } else {
                    self.advance(false, now)
                };
                // `load` cleared this; the engine's `LoadFailed` for the
                // skipped track is still on its way.
                self.failure_handled = true;
                Outcome {
                    command,
                    changed: true,
                }
            }
            WebPlayerEvent::LoadFailed(message) => {
                log::warn!("playback failed: {message}");
                self.error = Some(message);
                if std::mem::take(&mut self.failure_handled) {
                    // Belongs to the track `Unplayable` already moved past.
                } else if self.status == Status::Loading {
                    self.stop(now);
                }
                changed
            }
        }
    }

    // --- Internals --------------------------------------------------------

    /// Asks for `id` and shows it as loading.
    fn load(&mut self, id: ItemId, now: Instant) -> Command {
        self.begin_load(0, now);
        Command::Load(id)
    }

    /// Shows the current item as loading, from `position_ms`.
    fn begin_load(&mut self, position_ms: u64, now: Instant) {
        self.rewound_at = None;
        self.status = Status::Loading;
        self.awaiting_play = true;
        self.restarting = false;
        self.released = false;
        self.failure_handled = false;
        self.error = None;
        self.clock.set_running(false, now);
        self.clock.set(position_ms, now);
    }

    /// Nothing plays; the current track stays loaded at the start.
    fn stop(&mut self, now: Instant) {
        self.status = Status::Stopped;
        self.awaiting_play = false;
        self.restarting = false;
        self.released = false;
        self.clock.set_running(false, now);
        self.clock.set(0, now);
    }

    /// Moves to the next queue item and loads it, or rewinds at the end.
    fn advance(&mut self, auto: bool, now: Instant) -> Option<Command> {
        match self.queue.advance(auto, self.repeat, random_seed()) {
            Some(id) => Some(self.load(id, now)),
            None => {
                self.rewind(now);
                None
            }
        }
    }

    /// What Spotify does when the queue ends and nothing continues it: the
    /// first item, in play order, is current again, stopped at 0:00 and not
    /// loaded. Play starts it.
    fn rewind(&mut self, now: Instant) {
        self.queue.rewind();
        self.stop(now);
        self.rewound_at = Some(now);
        self.pass += 1;
        // The radio was for the queue as it was: the next pass asks again, so
        // a request that failed once does not end autoplay for good.
        self.radio_seed = None;
        self.radio_seed_used_up = false;
        self.radio_exhausted = false;
    }
}

/// `m:ss`, or `h:mm:ss` from an hour up.
pub fn format_time(duration: Duration) -> String {
    let total = duration.as_secs();
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use rustify_core::item_id::ItemIdType;

    use super::*;

    fn id(n: u128) -> ItemId {
        ItemId::new(n, ItemIdType::Track)
    }

    fn track(n: u128, seconds: u64) -> Arc<Track> {
        Arc::new(Track {
            id: rustify_model::TrackId(id(n)),
            name: "t".into(),
            album: None,
            artists: Default::default(),
            duration: Duration::from_secs(seconds),
            disc_number: 1,
            track_number: 1,
            explicit: false,
            is_local: false,
            local_path: None,
            is_playable: Some(true),
            popularity: None,
            track_pos: 0,
            lyrics: None,
        })
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn state() -> (PlaybackState, Instant) {
        let now = Instant::now();
        (PlaybackState::new(EngineState::Running, 0.5, now), now)
    }

    /// Plays items 1..=n and has the engine confirm the first.
    fn playing(n: u128) -> (PlaybackState, Instant) {
        let (mut s, now) = state();
        let items = (1..=n).map(id).collect();
        assert_eq!(
            s.start(items, 0, false, None, now),
            Some(Command::Load(id(1)))
        );
        s.apply_event(WebPlayerEvent::Playing(id(1), ms(0)), now);
        (s, now)
    }

    #[test]
    fn taken_over_pauses_where_it_was_and_sends_nothing() {
        let (mut s, t0) = playing(3);
        let t1 = t0 + Duration::from_secs(70);
        let outcome = s.apply_event(WebPlayerEvent::TakenOver(ms(65_000)), t1);
        assert_eq!(
            outcome,
            Outcome {
                command: None,
                changed: true
            }
        );
        assert_eq!(s.status(), Status::Paused);
        assert_eq!(s.current_id(), Some(id(1)));
        assert!(!s.is_ticking());
        assert_eq!(s.position_ms(t1 + Duration::from_secs(30)), 65_000);
        // The queue and the radio are not touched: nothing else is asked for.
        assert_eq!(s.queue().current(), Some(id(1)));
    }

    #[test]
    fn play_after_a_takeover_loads_the_track_again_at_that_position() {
        let (mut s, t0) = playing(3);
        s.apply_event(WebPlayerEvent::TakenOver(ms(65_000)), t0);
        let t1 = t0 + Duration::from_secs(20);
        assert_eq!(s.toggle_play(t1), Some(Command::Restart(65_000)));
        assert_eq!(s.status(), Status::Loading);
        assert_eq!(s.position_ms(t1), 65_000);
        assert!(!s.is_ticking());
        // The engine answers like for any load.
        s.apply_event(WebPlayerEvent::Playing(id(1), ms(65_300)), t1);
        assert_eq!(s.status(), Status::Playing);
        assert_eq!(s.position_ms(t1), 65_300);
        // And it is an ordinary playing track again: pause, then resume.
        assert_eq!(s.toggle_play(t1), Some(Command::Pause));
        assert_eq!(s.toggle_play(t1), Some(Command::Resume));
    }

    #[test]
    fn a_seek_while_taken_over_moves_where_play_restarts() {
        let (mut s, now) = playing(2);
        s.apply_event(WebPlayerEvent::TakenOver(ms(65_000)), now);
        assert_eq!(s.seek(10_000, now), Some(Command::Seek(10_000)));
        assert_eq!(s.status(), Status::Paused);
        assert_eq!(s.toggle_play(now), Some(Command::Restart(10_000)));
    }

    #[test]
    fn next_and_previous_after_a_takeover_load_as_usual() {
        let (mut s, now) = playing(3);
        s.apply_event(WebPlayerEvent::TakenOver(ms(65_000)), now);
        assert_eq!(s.next(now), Some(Command::Load(id(2))));
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        // Released no more: the next pause is an ordinary one.
        assert_eq!(s.toggle_play(now), Some(Command::Pause));
        assert_eq!(s.toggle_play(now), Some(Command::Resume));

        let (mut s, now) = playing(3);
        s.apply_event(WebPlayerEvent::Stopped, now);
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        s.apply_event(WebPlayerEvent::TakenOver(ms(1_000)), now);
        // Early in the track, previous goes back; late, it restarts it.
        assert_eq!(s.previous(now), Some(Command::Load(id(1))));
        s.apply_event(WebPlayerEvent::Playing(id(1), ms(0)), now);
        s.apply_event(WebPlayerEvent::TakenOver(ms(65_000)), now);
        assert_eq!(s.previous(now), Some(Command::Seek(0)));
        assert_eq!(s.toggle_play(now), Some(Command::Restart(0)));
    }

    #[test]
    fn a_stale_takeover_while_a_load_is_awaited_is_ignored() {
        let (mut s, now) = playing(3);
        assert_eq!(s.next(now), Some(Command::Load(id(2))));
        assert_eq!(
            s.apply_event(WebPlayerEvent::TakenOver(ms(5_000)), now),
            Outcome::default()
        );
        assert_eq!(s.status(), Status::Loading);
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        assert_eq!(s.status(), Status::Playing);
        assert_eq!(s.toggle_play(now), Some(Command::Pause), "not released");

        // Nothing playing: nothing to take over either.
        let (mut s, now) = state();
        assert_eq!(
            s.apply_event(WebPlayerEvent::TakenOver(ms(5_000)), now),
            Outcome::default()
        );
        assert_eq!(s.status(), Status::Stopped);
    }

    #[test]
    fn stopping_after_a_takeover_forgets_it() {
        // Next past the end: the engine answers `Stopped`, the queue rewinds.
        let (mut s, now) = playing(1);
        s.apply_event(WebPlayerEvent::TakenOver(ms(65_000)), now);
        assert_eq!(s.next(now), Some(Command::Next));
        s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.toggle_play(now), Some(Command::Load(id(1))));
    }

    #[test]
    fn start_loads_the_first_item_and_waits_for_the_engine() {
        let (mut s, now) = state();
        assert_eq!(s.status(), Status::Stopped);
        let command = s.start(vec![id(1), id(2)], 1, false, None, now);
        assert_eq!(command, Some(Command::Load(id(2))));
        assert_eq!(s.status(), Status::Loading);
        assert!(!s.is_ticking());
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        assert_eq!(s.status(), Status::Playing);
        assert!(s.is_ticking());
    }

    #[test]
    fn empty_start_does_nothing() {
        let (mut s, now) = state();
        assert_eq!(s.start(vec![], 0, false, None, now), None);
        assert_eq!(s.status(), Status::Stopped);
    }

    #[test]
    fn explicit_shuffle_turns_shuffle_on_and_it_stays_for_later_plays() {
        let (mut s, now) = state();
        s.start((1..=10).map(id).collect(), 0, true, None, now);
        assert!(s.shuffle());
        // A plain play afterwards keeps shuffle and starts at the chosen item.
        let command = s.start((1..=10).map(id).collect(), 3, false, None, now);
        assert_eq!(command, Some(Command::Load(id(4))));
        assert!(s.shuffle());
    }

    #[test]
    fn stale_engine_events_are_ignored_after_a_new_load() {
        let (mut s, now) = playing(3);
        assert_eq!(s.next(now), Some(Command::Load(id(2))));
        // The old track's last reports arrive after we asked for the next one.
        assert_eq!(
            s.apply_event(WebPlayerEvent::Progress(ms(5_000)), now),
            Outcome::default()
        );
        assert_eq!(
            s.apply_event(WebPlayerEvent::Pausing, now),
            Outcome::default()
        );
        assert_eq!(
            s.apply_event(WebPlayerEvent::Stopped, now),
            Outcome::default()
        );
        assert_eq!(
            s.apply_event(WebPlayerEvent::Playing(id(1), ms(0)), now),
            Outcome::default()
        );
        assert_eq!(s.status(), Status::Loading);
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        assert_eq!(s.status(), Status::Playing);
    }

    #[test]
    fn a_track_ending_loads_the_next_and_the_last_one_rewinds() {
        let (mut s, now) = playing(2);
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(outcome.command, Some(Command::Load(id(2))));
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(outcome.command, None);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.current_id(), Some(id(1)), "back to the first track");
        // Play starts it.
        assert_eq!(s.toggle_play(now), Some(Command::Load(id(1))));
    }

    #[test]
    fn repeat_one_replays_and_repeat_all_wraps() {
        let (mut s, now) = playing(2);
        s.cycle_repeat();
        assert_eq!(s.repeat(), Repeat::All);
        s.apply_event(WebPlayerEvent::Stopped, now);
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(outcome.command, Some(Command::Load(id(1))));
        s.apply_event(WebPlayerEvent::Playing(id(1), ms(0)), now);
        s.cycle_repeat();
        assert_eq!(s.repeat(), Repeat::One);
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(outcome.command, Some(Command::Load(id(1))));
    }

    #[test]
    fn pause_and_resume_update_the_clock_immediately() {
        let (mut s, t0) = playing(2);
        let t1 = t0 + Duration::from_secs(4);
        assert_eq!(s.toggle_play(t1), Some(Command::Pause));
        assert_eq!(s.status(), Status::Paused);
        assert_eq!(s.position_ms(t1 + Duration::from_secs(10)), 4_000);
        // The engine echoing the pause changes nothing.
        assert_eq!(
            s.apply_event(WebPlayerEvent::Pausing, t1),
            Outcome::default()
        );
        assert_eq!(s.toggle_play(t1), Some(Command::Resume));
        assert!(s.is_ticking());
    }

    #[test]
    fn progress_only_asks_for_a_redraw_while_paused() {
        let (mut s, now) = playing(1);
        assert!(
            !s.apply_event(WebPlayerEvent::Progress(ms(1_000)), now)
                .changed
        );
        s.toggle_play(now);
        assert!(
            s.apply_event(WebPlayerEvent::Progress(ms(2_000)), now)
                .changed
        );
        assert_eq!(s.position_ms(now), 2_000);
    }

    #[test]
    fn previous_restarts_late_in_a_track_and_goes_back_early() {
        let (mut s, t0) = playing(3);
        s.apply_event(WebPlayerEvent::Stopped, t0);
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), t0);
        // Early: back to track 1.
        assert_eq!(
            s.previous(t0 + Duration::from_secs(1)),
            Some(Command::Load(id(1)))
        );
        s.apply_event(WebPlayerEvent::Playing(id(1), ms(0)), t0);
        // Late: restart (a seek, the track stays).
        assert_eq!(
            s.previous(t0 + Duration::from_secs(10)),
            Some(Command::Seek(0))
        );
        assert_eq!(s.current_id(), Some(id(1)));
    }

    #[test]
    fn seek_is_clamped_to_the_duration_and_ignored_when_nothing_plays() {
        let (mut s, now) = state();
        assert_eq!(s.seek(1_000, now), None);
        let (mut s, now) = playing(1);
        assert_eq!(s.seek(30_000, now), Some(Command::Seek(30_000)));
        assert_eq!(s.position_ms(now), 30_000);
    }

    #[test]
    fn unplayable_tracks_are_skipped_but_not_forever() {
        let (mut s, now) = playing(2);
        let outcome = s.apply_event(WebPlayerEvent::Unplayable(id(1)), now);
        assert_eq!(outcome.command, Some(Command::Load(id(2))));
        // The error report for the skipped track must not stop the new load.
        s.apply_event(WebPlayerEvent::LoadFailed("nope".into()), now);
        assert_eq!(s.status(), Status::Loading);
        assert_eq!(s.error(), Some("nope"));
        // The last one failing ends playback.
        let outcome = s.apply_event(WebPlayerEvent::Unplayable(id(2)), now);
        assert_eq!(outcome.command, None);
        assert_eq!(s.status(), Status::Stopped);
    }

    #[test]
    fn a_failed_load_stops_and_keeps_the_message_until_something_plays() {
        let (mut s, now) = state();
        s.start(vec![id(1)], 0, false, None, now);
        s.apply_event(WebPlayerEvent::LoadFailed("no device".into()), now);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.error(), Some("no device"));
        s.toggle_play(now);
        assert_eq!(s.error(), None);
    }

    #[test]
    fn mute_remembers_the_volume() {
        let (mut s, _) = state();
        assert_eq!(s.volume(), 0.5);
        assert_eq!(s.toggle_mute(), 0.0);
        assert!(s.is_muted());
        assert_eq!(s.volume(), 0.0);
        assert_eq!(s.toggle_mute(), 0.5);
        s.toggle_mute();
        // Moving the slider while muted un-mutes.
        assert_eq!(s.set_volume(0.8), 0.8);
        assert!(!s.is_muted());
    }

    #[test]
    fn unmuting_never_leaves_the_volume_silent() {
        let (mut s, _) = state();
        s.set_volume(0.0);
        // The slider is at zero and not muted: the button restores a volume.
        assert_eq!(s.toggle_mute(), DEFAULT_VOLUME);
        assert!(!s.is_muted());
        // Muted from a silent volume (e.g. restored from the config).
        s.muted_from = Some(0.0);
        assert_eq!(s.toggle_mute(), DEFAULT_VOLUME);
        assert_eq!(s.volume(), DEFAULT_VOLUME);
    }

    #[test]
    fn next_past_the_end_asks_the_engine_to_end_the_track_and_changes_nothing_yet() {
        let (mut s, now) = playing(2);
        assert_eq!(s.next(now), Some(Command::Load(id(2))));
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        assert_eq!(s.next(now), Some(Command::Next));
        assert_eq!(s.status(), Status::Playing);
        assert_eq!(s.current_id(), Some(id(2)));

        // The engine ends the track, which rewinds to the first track.
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(outcome.command, None);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.current_id(), Some(id(1)));
        assert_eq!(s.position_ms(now), 0);
        assert!(!s.is_ticking());
        // Play starts it; the engine has nothing loaded to resume.
        assert_eq!(s.toggle_play(now), Some(Command::Load(id(1))));
    }

    #[test]
    fn stopped_after_a_pause_still_rewinds_or_advances() {
        // Paused on the last item, then Next: the engine ends the track and
        // says Stopped. The queue is over: rewind, as when playing.
        let (mut s, now) = playing(1);
        s.toggle_play(now);
        assert_eq!(s.status(), Status::Paused);
        assert_eq!(s.next(now), Some(Command::Next));
        assert_eq!(
            s.status(),
            Status::Paused,
            "nothing changes until it answers"
        );
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(outcome.command, None);
        assert!(outcome.changed);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.current_id(), Some(id(1)));
        assert!(!s.is_ticking());

        // With something queued meanwhile, it plays that instead.
        let (mut s, now) = playing(1);
        s.toggle_play(now);
        s.next(now);
        s.add_to_queue(id(100));
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(outcome.command, Some(Command::Load(id(100))));
        assert_eq!(s.status(), Status::Loading);
        assert_eq!(s.current_id(), Some(id(100)));

        // A pause during the engine's grace period at the end of the queue:
        // the engine cancels the wait with Stopped, the paused app rewinds.
        let (mut s, now) = playing(3);
        s.next(now);
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        s.next(now);
        s.apply_event(WebPlayerEvent::Playing(id(3), ms(0)), now);
        s.toggle_play(now);
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(outcome.command, None);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.current_id(), Some(id(1)));
    }

    #[test]
    fn next_with_nothing_playing_does_nothing() {
        let (mut s, now) = playing(1);
        s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.next(now), None);
    }

    #[test]
    fn rewinding_follows_shuffle_and_keeps_the_bar_on_a_track() {
        let (mut s, now) = state();
        s.remember([track(4, 200)]);
        s.start((1..=6).map(id).collect(), 3, false, None, now);
        s.toggle_shuffle();
        assert_eq!(s.current_id(), Some(id(4)), "shuffling keeps what plays");
        while !s.queue().upcoming(1).is_empty() {
            s.next(now);
            s.apply_event(WebPlayerEvent::Playing(s.current_id().unwrap(), ms(0)), now);
        }
        s.apply_event(WebPlayerEvent::Stopped, now);
        // The first item in play order again, with its details for the bar.
        assert_eq!(s.current_id(), Some(id(4)));
        assert!(s.current_track().is_some());
        assert_eq!(s.status(), Status::Stopped);
    }

    /// Plays items 1..=n to the last one, which the engine has confirmed.
    fn playing_last(n: u128) -> (PlaybackState, Instant) {
        let (mut s, now) = playing(n);
        for k in 2..=n {
            s.apply_event(WebPlayerEvent::Stopped, now);
            s.apply_event(WebPlayerEvent::Playing(id(k), ms(0)), now);
        }
        (s, now)
    }

    #[test]
    fn the_radio_is_asked_for_once_three_items_or_fewer_follow_the_current_one() {
        let (mut s, now) = playing(6);
        assert_eq!(s.take_radio_request(), None, "five items to come");
        s.apply_event(WebPlayerEvent::Stopped, now);
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        assert_eq!(s.take_radio_request(), None, "four items to come");
        s.apply_event(WebPlayerEvent::Stopped, now);
        s.apply_event(WebPlayerEvent::Playing(id(3), ms(0)), now);
        let request = s.take_radio_request().expect("three items to come");
        assert_eq!(request.seed, id(6), "the last item, not the current one");
        assert_eq!(s.take_radio_request(), None, "one request at a time");

        // A single track asks at once.
        let (mut s, _) = playing(1);
        assert_eq!(s.take_radio_request().unwrap().seed, id(1));
    }

    #[test]
    fn the_seed_is_the_last_non_autoplay_item_in_play_order() {
        // A user-queued item that plays last is the seed...
        let (mut s, _) = playing_last(2);
        s.add_to_queue(id(100));
        assert_eq!(s.take_radio_request().unwrap().seed, id(100));

        // ...also while it plays, and not an item queued before it.
        let (mut s, now) = playing_last(2);
        s.add_to_queue(id(100));
        s.apply_event(WebPlayerEvent::Stopped, now);
        s.apply_event(WebPlayerEvent::Playing(id(100), ms(0)), now);
        assert_eq!(s.take_radio_request().unwrap().seed, id(100));

        // The context's last item stays the seed when the user queue is
        // played first: the context is last in play order.
        let (mut s, _) = playing(3);
        s.add_to_queue(id(100));
        assert_eq!(s.take_radio_request().unwrap().seed, id(3));

        // With shuffle, the last item of the shuffled order.
        let (mut s, now) = state();
        s.start((1..=3).map(id).collect(), 0, true, None, now);
        let last = *s.queue().upcoming(5).last().unwrap();
        assert_eq!(s.take_radio_request().unwrap().seed, last);
    }

    #[test]
    fn the_radio_is_not_asked_for_with_repeat_autoplay_off_or_nothing_playing() {
        // Repeat all and repeat one never reach the end.
        let (mut s, _) = playing_last(2);
        s.cycle_repeat();
        assert_eq!(s.take_radio_request(), None);
        s.cycle_repeat();
        assert_eq!(s.take_radio_request(), None);
        s.cycle_repeat();
        assert!(s.take_radio_request().is_some(), "repeat off again");

        let (mut s, _) = playing_last(2);
        s.set_autoplay_enabled(false);
        assert_eq!(s.take_radio_request(), None);

        // Stopped (nothing plays), or no engine (fake tracks must not be
        // looked up).
        let (mut s, now) = playing(1);
        s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.take_radio_request(), None);
        let mut s = PlaybackState::new(EngineState::NotConnected("test"), 0.5, now);
        s.start(vec![id(1)], 0, false, None, now);
        assert_eq!(s.take_radio_request(), None);
        let mut nothing = PlaybackState::new(EngineState::Running, 0.5, now);
        assert_eq!(nothing.take_radio_request(), None);
    }

    #[test]
    fn the_radio_is_seeded_by_the_track_the_radio_came_from() {
        let (mut s, now) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        assert_eq!(request.seed, id(2));
        s.finish_radio(request, [id(2), id(50), id(51)], now);
        assert_eq!(s.queue().upcoming(5), vec![id(50), id(51)]);

        // Two autoplay items are few: more are asked for at once, by the same
        // seed and not by the autoplay item.
        let more = s.take_radio_request().expect("running low");
        assert_eq!(more.seed, id(2));
        // Two new tracks and three the queue knows: only the new ones join.
        s.finish_radio(more, [id(50), id(60), id(1), id(61), id(2)], now);
        assert_eq!(s.queue().upcoming(5), vec![id(50), id(51), id(60), id(61)]);
        assert_eq!(s.take_radio_request(), None, "four items to come");

        // On an autoplay item the seed is still the track the user played.
        s.apply_event(WebPlayerEvent::Stopped, now);
        s.apply_event(WebPlayerEvent::Playing(id(50), ms(0)), now);
        assert!(s.queue().is_autoplay_current());
        let again = s.take_radio_request().expect("three items to come");
        assert_eq!(again.seed, id(2));
    }

    #[test]
    fn radio_tracks_join_the_queue_without_the_seed_duplicates_and_past_the_cap() {
        let (mut s, now) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        let radio = [id(2), id(1), id(60), id(60)]
            .into_iter()
            .chain((100..300).map(id));
        assert_eq!(s.finish_radio(request, radio, now), None);
        let upcoming = s.queue().upcoming(1000);
        assert_eq!(upcoming.len(), RADIO_CAP);
        assert_eq!(&upcoming[..2], [id(60), id(100)]);
        // Playing is not interrupted, the next track is simply there.
        assert_eq!(s.current_id(), Some(id(2)));
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(outcome.command, Some(Command::Load(id(60))));
    }

    #[test]
    fn autoplay_items_stay_after_the_context_with_shuffle_on_or_off() {
        for shuffle in [false, true] {
            let (mut s, now) = state();
            s.start((1..=4).map(id).collect(), 0, shuffle, None, now);
            s.apply_event(WebPlayerEvent::Playing(s.current_id().unwrap(), ms(0)), now);
            // Play to the last item in play order.
            while !s.queue().upcoming(1).is_empty() {
                s.next(now);
                s.apply_event(WebPlayerEvent::Playing(s.current_id().unwrap(), ms(0)), now);
            }
            let request = s.take_radio_request().unwrap();
            s.finish_radio(request, [id(50), id(51)], now);
            assert_eq!(
                s.queue().upcoming(5),
                vec![id(50), id(51)],
                "shuffle {shuffle}"
            );
            s.apply_event(WebPlayerEvent::Stopped, now);
            assert_eq!(s.current_id(), Some(id(50)));
            assert!(s.queue().is_autoplay_current());
        }
    }

    #[test]
    fn the_queue_goes_on_into_the_radio_and_rewinds_when_that_is_over() {
        let (mut s, now) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        s.finish_radio(request, [id(50)], now);
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(outcome.command, Some(Command::Load(id(50))));
        s.apply_event(WebPlayerEvent::Playing(id(50), ms(0)), now);
        // Neither the radio of the seed nor, as a fallback, the radio of the
        // autoplay item has anything new: the queue ends.
        let more = s.take_radio_request().unwrap();
        assert_eq!(more.seed, id(2));
        assert_eq!(s.finish_radio(more, [id(2), id(50)], now), None);
        let fallback = s
            .take_radio_request()
            .expect("one try by the autoplay item");
        assert_eq!(fallback.seed, id(50));
        assert_eq!(s.finish_radio(fallback, [id(2), id(50)], now), None);
        assert_eq!(s.take_radio_request(), None, "used up for this queue");
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(outcome.command, None);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.current_id(), Some(id(1)), "back to the first item");
        assert!(
            !s.queue().is_autoplay_item(id(50)),
            "autoplay items dropped"
        );
    }

    #[test]
    fn once_the_seeds_radio_is_used_up_the_playing_autoplay_item_seeds_the_next() {
        let (mut s, now) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        s.finish_radio(request, [id(50)], now);
        s.apply_event(WebPlayerEvent::Stopped, now);
        s.apply_event(WebPlayerEvent::Playing(id(50), ms(0)), now);

        // The seed's radio is the same playlist again: nothing new.
        let more = s.take_radio_request().unwrap();
        assert_eq!(more.seed, id(2));
        s.finish_radio(more, [id(2), id(50)], now);
        // So the radio of the autoplay item that plays continues the queue...
        let fallback = s.take_radio_request().unwrap();
        assert_eq!(fallback.seed, id(50));
        s.finish_radio(fallback, [id(50), id(60)], now);
        assert_eq!(s.queue().upcoming(5), vec![id(60)]);
        // ...and again when that runs low, from the one playing by then.
        s.apply_event(WebPlayerEvent::Stopped, now);
        s.apply_event(WebPlayerEvent::Playing(id(60), ms(0)), now);
        let next = s.take_radio_request().unwrap();
        assert_eq!(next.seed, id(60));
        s.finish_radio(next, [id(61)], now);
        assert_eq!(s.queue().upcoming(5), vec![id(61)]);
    }

    #[test]
    fn nothing_new_for_the_first_request_ends_the_radio_without_a_second_try() {
        let (mut s, now) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        // Everything in it is queued already; the current item is not autoplay.
        s.finish_radio(request, [id(1), id(2)], now);
        assert_eq!(s.take_radio_request(), None);
    }

    #[test]
    fn a_failed_radio_ends_the_queue_as_before_and_is_not_asked_again() {
        let (mut s, now) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        s.fail_radio(request);
        assert_eq!(s.take_radio_request(), None);
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(outcome.command, None);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.current_id(), Some(id(1)));
    }

    #[test]
    fn a_radio_that_arrives_just_after_the_end_starts_playing() {
        let (mut s, t0) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        s.apply_event(WebPlayerEvent::Stopped, t0);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.current_id(), Some(id(1)));
        let t1 = t0 + Duration::from_secs(3);
        assert_eq!(
            s.finish_radio(request, [id(50), id(51)], t1),
            Some(Command::Load(id(50)))
        );
        assert_eq!(s.status(), Status::Loading);
        assert_eq!(s.current_id(), Some(id(50)));
        assert_eq!(s.queue().upcoming(5), vec![id(51)]);
    }

    #[test]
    fn a_radio_that_arrives_long_after_the_end_is_dropped() {
        let (mut s, t0) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        s.apply_event(WebPlayerEvent::Stopped, t0);
        let late = t0 + RADIO_LATE_GRACE + Duration::from_secs(1);
        assert_eq!(s.finish_radio(request, [id(50)], late), None);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.current_id(), Some(id(1)));
        assert_eq!(s.queue().upcoming(5), vec![id(2)], "nothing was added");
    }

    #[test]
    fn a_radio_for_an_earlier_play_request_is_ignored() {
        let (mut s, now) = playing_last(2);
        let stale = s.take_radio_request().unwrap();
        // The user starts something else while the radio is loading.
        s.start(vec![id(7), id(8)], 0, false, None, now);
        s.apply_event(WebPlayerEvent::Playing(id(7), ms(0)), now);
        assert_eq!(s.finish_radio(stale, [id(50), id(51)], now), None);
        assert_eq!(s.queue().upcoming(5), vec![id(8)]);
        // Nor does its failure spoil the new queue's chance.
        s.fail_radio(stale);
        s.apply_event(WebPlayerEvent::Stopped, now);
        s.apply_event(WebPlayerEvent::Playing(id(8), ms(0)), now);
        let fresh = s.take_radio_request().expect("the new queue asks itself");
        assert_eq!(fresh.seed, id(8));
        // The stale answer arriving while the new request is out changes nothing.
        s.finish_radio(stale, [id(50)], now);
        assert_eq!(s.take_radio_request(), None, "the new request is still out");
        s.finish_radio(fresh, [id(60)], now);
        assert_eq!(s.queue().upcoming(5), vec![id(60)]);
    }

    #[test]
    fn engine_autoplay_events_are_ignored() {
        let (mut s, now) = playing_last(1);
        assert_eq!(
            s.apply_event(WebPlayerEvent::AutoplayOffered(id(50)), now),
            Outcome::default()
        );
        assert_eq!(
            s.apply_event(WebPlayerEvent::Autoplaying(id(50), ms(0)), now),
            Outcome::default()
        );
        assert_eq!(s.current_id(), Some(id(1)));
        assert_eq!(s.status(), Status::Playing);
    }

    #[test]
    fn a_radio_that_failed_is_asked_for_again_after_a_rewind_and_replay() {
        let (mut s, now) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        s.fail_radio(request);
        assert_eq!(s.take_radio_request(), None, "not within this pass");
        s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.toggle_play(now), Some(Command::Load(id(1))));
        s.apply_event(WebPlayerEvent::Playing(id(1), ms(0)), now);
        let again = s.take_radio_request().expect("a new pass asks again");
        assert_eq!(again.seed, id(2));

        // Also after the radio had nothing new, even by the fallback seed.
        let (mut s, now) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        s.finish_radio(request, [id(50)], now);
        s.apply_event(WebPlayerEvent::Stopped, now);
        s.apply_event(WebPlayerEvent::Playing(id(50), ms(0)), now);
        let more = s.take_radio_request().unwrap();
        s.finish_radio(more, [id(2), id(50)], now);
        let fallback = s.take_radio_request().unwrap();
        assert_eq!(fallback.seed, id(50));
        s.finish_radio(fallback, [id(2), id(50)], now);
        assert_eq!(s.take_radio_request(), None, "used up");
        s.apply_event(WebPlayerEvent::Stopped, now);
        s.toggle_play(now);
        s.apply_event(WebPlayerEvent::Playing(id(1), ms(0)), now);
        assert_eq!(s.take_radio_request().unwrap().seed, id(2));
    }

    #[test]
    fn a_radio_that_started_late_is_refilled_like_any_other() {
        let (mut s, t0) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        s.apply_event(WebPlayerEvent::Stopped, t0);
        let t1 = t0 + Duration::from_secs(3);
        assert_eq!(
            s.finish_radio(request, [id(50), id(51)], t1),
            Some(Command::Load(id(50)))
        );
        s.apply_event(WebPlayerEvent::Playing(id(50), ms(0)), t1);
        // The rewind forgot the seed, the request that arrived late knew it.
        let more = s.take_radio_request().expect("two items to come");
        assert_eq!(more.seed, id(2));
    }

    #[test]
    fn an_answer_from_before_a_rewind_does_not_spoil_the_next_pass() {
        // Failing late.
        let (mut s, t0) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        s.apply_event(WebPlayerEvent::Stopped, t0);
        s.fail_radio(request);
        assert_eq!(s.toggle_play(t0), Some(Command::Load(id(1))));
        s.apply_event(WebPlayerEvent::Playing(id(1), ms(0)), t0);
        assert_eq!(s.take_radio_request().unwrap().seed, id(2));

        // Having nothing new, late.
        let (mut s, t0) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        s.apply_event(WebPlayerEvent::Stopped, t0);
        let late = t0 + Duration::from_secs(10);
        assert_eq!(s.finish_radio(request, [id(1), id(2)], late), None);
        s.toggle_play(late);
        s.apply_event(WebPlayerEvent::Playing(id(1), ms(0)), late);
        assert_eq!(s.take_radio_request().unwrap().seed, id(2));
    }

    #[test]
    fn a_late_radio_does_not_start_after_the_user_did_something_in_the_window() {
        type Action = fn(&mut PlaybackState);
        let actions: [(&str, Action); 4] = [
            ("add to queue", |s| s.add_to_queue(id(100))),
            ("toggle shuffle", |s| s.toggle_shuffle()),
            ("cycle repeat", |s| s.cycle_repeat()),
            ("a context is loading", |s| s.cancel_late_radio()),
        ];
        for (name, action) in actions {
            let (mut s, t0) = playing_last(2);
            let request = s.take_radio_request().unwrap();
            s.apply_event(WebPlayerEvent::Stopped, t0);
            assert_eq!(s.status(), Status::Stopped);
            action(&mut s);
            let t1 = t0 + Duration::from_secs(1);
            assert_eq!(
                s.finish_radio(request, [id(50), id(51)], t1),
                None,
                "{name}"
            );
            assert_eq!(s.status(), Status::Stopped, "{name}");
            assert_eq!(s.current_id(), Some(id(1)), "{name}");
        }

        // Without any of them it starts, as before.
        let (mut s, t0) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        s.apply_event(WebPlayerEvent::Stopped, t0);
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(
            s.finish_radio(request, [id(50)], t1),
            Some(Command::Load(id(50)))
        );
    }

    #[test]
    fn a_late_radio_never_jumps_ahead_of_the_user_queue() {
        let (mut s, t0) = playing_last(2);
        let request = s.take_radio_request().unwrap();
        s.apply_event(WebPlayerEvent::Stopped, t0);
        // Whatever put an item on the user queue.
        s.queue.add_to_queue(id(100));
        let command = s.finish_radio(request, [id(50)], t0 + Duration::from_secs(1));
        assert_eq!(command, None);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.current_id(), Some(id(1)));
    }

    #[test]
    fn shuffle_and_repeat_changes_after_the_radio_was_appended() {
        let (mut s, now) = playing(4);
        let request = s.take_radio_request().unwrap();
        assert_eq!(request.seed, id(4));
        s.finish_radio(request, [id(50), id(51)], now);

        // Shuffling reorders the context and leaves the radio last.
        s.toggle_shuffle();
        let upcoming = s.queue().upcoming(10);
        assert_eq!(upcoming.len(), 5);
        assert_eq!(upcoming[3..], [id(50), id(51)]);
        assert!(!upcoming.contains(&id(1)), "the current item stays out");
        assert_eq!(s.take_radio_request(), None, "five items to come");
        s.toggle_shuffle();
        assert_eq!(s.queue().upcoming(10)[3..], [id(50), id(51)]);

        // Repeat all plays the context over without the radio, and asks for
        // nothing meanwhile.
        s.cycle_repeat();
        assert_eq!(s.repeat(), Repeat::All);
        assert_eq!(s.take_radio_request(), None);
        for _ in 0..3 {
            s.apply_event(WebPlayerEvent::Stopped, now);
            s.apply_event(WebPlayerEvent::Playing(s.current_id().unwrap(), ms(0)), now);
        }
        assert_eq!(s.current_id(), Some(id(4)));
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(outcome.command, Some(Command::Load(id(1))));
        assert!(!s.queue().is_autoplay_item(id(50)), "the radio was dropped");
        s.apply_event(WebPlayerEvent::Playing(id(1), ms(0)), now);

        // Back to repeat off, the queue asks for its radio again, from the
        // context's last item as at the start.
        s.cycle_repeat();
        s.cycle_repeat();
        assert_eq!(s.repeat(), Repeat::Off);
        let again = s.take_radio_request().expect("three items to come");
        assert_eq!(again.seed, id(4));
        s.finish_radio(again, [id(50), id(52)], now);
        assert_eq!(
            s.queue().upcoming(5),
            vec![id(2), id(3), id(4), id(50), id(52)]
        );

        // Repeat one never reaches the end either.
        s.cycle_repeat();
        s.cycle_repeat();
        assert_eq!(s.repeat(), Repeat::One);
        assert_eq!(s.take_radio_request(), None);
    }

    #[test]
    fn a_restart_the_engine_has_nothing_for_does_not_leave_the_app_loading() {
        // The engine's queue ended (Next past the end) and its Stopped is
        // still on its way: the restart is answered by another one.
        let (mut s, now) = playing(1);
        s.apply_event(WebPlayerEvent::TakenOver(ms(65_000)), now);
        assert_eq!(s.toggle_play(now), Some(Command::Restart(65_000)));
        assert_eq!(s.status(), Status::Loading);
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert!(outcome.changed);
        assert_eq!(outcome.command, None);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(
            s.current_id(),
            Some(id(1)),
            "rewound at the end of the queue"
        );
        assert_eq!(s.toggle_play(now), Some(Command::Load(id(1))));

        // With more to come it stops where it is, and Play starts it.
        let (mut s, now) = playing(3);
        s.apply_event(WebPlayerEvent::TakenOver(ms(65_000)), now);
        s.toggle_play(now);
        s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.current_id(), Some(id(1)));
        assert_eq!(s.toggle_play(now), Some(Command::Load(id(1))));

        // The Stopped of any other load is still stale until it plays.
        let (mut s, now) = playing(3);
        assert_eq!(s.next(now), Some(Command::Load(id(2))));
        assert_eq!(
            s.apply_event(WebPlayerEvent::Stopped, now),
            Outcome::default()
        );
        assert_eq!(s.status(), Status::Loading);
    }

    #[test]
    fn the_engine_playing_again_clears_a_takeover() {
        let (mut s, now) = playing(2);
        s.apply_event(WebPlayerEvent::TakenOver(ms(65_000)), now);
        // The engine says it plays the track (e.g. resumed from elsewhere).
        s.apply_event(WebPlayerEvent::Playing(id(1), ms(66_000)), now);
        assert_eq!(s.toggle_play(now), Some(Command::Pause));
        assert_eq!(s.toggle_play(now), Some(Command::Resume), "not a restart");

        let (mut s, now) = playing(2);
        s.apply_event(WebPlayerEvent::TakenOver(ms(65_000)), now);
        s.apply_event(WebPlayerEvent::Resuming, now);
        assert_eq!(s.status(), Status::Playing);
        assert_eq!(s.toggle_play(now), Some(Command::Pause));
        assert_eq!(s.toggle_play(now), Some(Command::Resume), "not a restart");
    }

    #[test]
    fn a_zero_length_track_has_no_duration() {
        let (mut s, now) = state();
        s.remember([track(1, 0), track(2, 200)]);
        s.start(vec![id(1), id(2)], 0, false, None, now);
        assert_eq!(s.duration_ms(), None);
        s.next(now);
        assert_eq!(s.duration_ms(), Some(200_000));
    }

    #[test]
    fn missing_metadata_lists_what_the_views_need() {
        let (mut s, now) = state();
        s.start((1..=5).map(id).collect(), 0, false, None, now);
        assert_eq!(s.missing_metadata(2), vec![id(1), id(2), id(3)]);
    }

    #[test]
    fn times_format_like_the_player_bar() {
        assert_eq!(format_time(Duration::from_secs(0)), "0:00");
        assert_eq!(format_time(Duration::from_secs(65)), "1:05");
        assert_eq!(format_time(Duration::from_secs(3725)), "1:02:05");
    }
}
