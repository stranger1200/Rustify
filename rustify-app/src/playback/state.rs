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
//! The engine follows Spotify's Autoplay (an account setting we cannot read)
//! when our queue has run out: it offers the track the device moved on to
//! (`AutoplayOffered`), which is played with `Resume` unless our own queue has
//! something next, and reports each autoplay track it plays (`Autoplaying`),
//! which joins the queue as its last item. With Autoplay off the engine
//! reports `Stopped` instead, and the queue rewinds to its first item, stopped
//! at 0:00, like Spotify does.
//!
//! [`apply_event`]: PlaybackState::apply_event

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use rustify_core::item_id::ItemId;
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
    Pause,
    Resume,
    Seek(u64),
    /// Skip to what the engine plays after the queue (Spotify's autoplay),
    /// when the user skipped past the last item. The engine answers with
    /// `Autoplaying`, or `Stopped` when Autoplay is off.
    Next,
}

/// The list playback came from, for the "Next from" label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayContext {
    pub uri: String,
    pub name: Option<String>,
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
    /// Consecutive unplayable tracks skipped, so a queue of nothing but
    /// unplayable tracks does not loop forever.
    skipped_in_a_row: usize,
    /// An `Unplayable` was just handled; the `LoadFailed` that follows it
    /// belongs to the skipped track, not to the one now loading.
    failure_handled: bool,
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
            skipped_in_a_row: 0,
            failure_handled: false,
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

    /// The current track is one Spotify's autoplay chose, not from what the
    /// user played or queued: for views to label ("Autoplay").
    #[allow(dead_code)] // for the right panel's labels, which is in another branch
    pub fn is_autoplay_current(&self) -> bool {
        self.queue.is_autoplay_current()
    }

    /// The engine should follow Spotify's Autoplay when the track now playing
    /// ends: it is the last one this queue will play (no user-queued item, no
    /// next item, repeat off). While an autoplay item plays that holds too.
    /// Anywhere else the queue has its own next track, so the engine must just
    /// report the end, with no waiting.
    pub fn should_follow_autoplay(&self) -> bool {
        self.queue.current().is_some() && !self.queue.has_next(self.repeat)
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
    /// the track playing now is still going, so the engine is asked to skip
    /// itself: onto Spotify's autoplay when the account has it on (reported as
    /// `Autoplaying`), else it stops (`Stopped`, which rewinds like any other
    /// end of the queue). Until it answers, nothing here changes.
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
        self.shuffle = !self.shuffle;
        self.queue.set_shuffle(self.shuffle, random_seed());
    }

    pub fn cycle_repeat(&mut self) {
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
        self.queue.add_to_queue(id);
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
                self.clock.set_running(true, now);
                changed
            }
            WebPlayerEvent::Stopped => {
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
            WebPlayerEvent::AutoplayOffered(id) => {
                // Only a track that ended by itself is followed by autoplay;
                // an offer from an older load is stale.
                if self.awaiting_play || self.status != Status::Playing {
                    log::debug!("ignoring an autoplay offer ({id:?})");
                    return Outcome::default();
                }
                if self.queue.has_next(self.repeat) {
                    // Our own next track wins; loading it drops the offer.
                    Outcome {
                        command: self.advance(true, now),
                        changed: true,
                    }
                } else {
                    // The engine holds the track paused; this plays it, and
                    // `Autoplaying` follows.
                    Outcome {
                        command: Some(Command::Resume),
                        changed: false,
                    }
                }
            }
            WebPlayerEvent::Autoplaying(id, position) => {
                if self.awaiting_play {
                    log::debug!("ignoring autoplay of {id:?} after a newer load");
                    return Outcome::default();
                }
                if self.queue.has_next(self.repeat) {
                    // Something was queued meanwhile: play that instead; the
                    // load replaces the autoplay track on the device.
                    return Outcome {
                        command: self.advance(true, now),
                        changed: true,
                    };
                }
                self.queue.append_autoplay(id);
                self.skipped_in_a_row = 0;
                self.error = None;
                self.status = Status::Playing;
                self.clock.set(position.as_millis() as u64, now);
                self.clock.set_running(true, now);
                changed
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
        self.status = Status::Loading;
        self.awaiting_play = true;
        self.failure_handled = false;
        self.error = None;
        self.clock.set_running(false, now);
        self.clock.set(0, now);
        Command::Load(id)
    }

    /// Nothing plays; the current track stays loaded at the start.
    fn stop(&mut self, now: Instant) {
        self.status = Status::Stopped;
        self.awaiting_play = false;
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
    fn next_past_the_end_asks_the_engine_to_skip_and_changes_nothing_yet() {
        let (mut s, now) = playing(2);
        assert_eq!(s.next(now), Some(Command::Load(id(2))));
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        assert_eq!(s.next(now), Some(Command::Next));
        assert_eq!(s.status(), Status::Playing);
        assert_eq!(s.current_id(), Some(id(2)));

        // Autoplay off: the engine stops, which rewinds to the first track.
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
        // Paused on the last item, then Next: the engine finds no autoplay and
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
    fn an_ignored_offer_while_paused_ends_with_the_engines_stopped() {
        // The user paused just before the engine's offer arrived: the offer is
        // not taken (the engine drops it when it gets the pause, and says
        // Stopped), so the app ends up rewound rather than stranded.
        let (mut s, now) = playing(2);
        s.next(now);
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        s.toggle_play(now);
        assert_eq!(
            s.apply_event(WebPlayerEvent::AutoplayOffered(id(50)), now),
            Outcome::default()
        );
        let outcome = s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(outcome.command, None);
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.current_id(), Some(id(1)));
        assert_eq!(s.toggle_play(now), Some(Command::Load(id(1))));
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

    #[test]
    fn an_autoplay_offer_is_declined_when_the_queue_goes_on() {
        let (mut s, now) = playing(2);
        let outcome = s.apply_event(WebPlayerEvent::AutoplayOffered(id(50)), now);
        assert_eq!(outcome.command, Some(Command::Load(id(2))));
        assert_eq!(s.status(), Status::Loading);

        // Repeat all: the queue wraps instead of autoplaying.
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        s.cycle_repeat();
        let outcome = s.apply_event(WebPlayerEvent::AutoplayOffered(id(50)), now);
        assert_eq!(outcome.command, Some(Command::Load(id(1))));
    }

    #[test]
    fn an_autoplay_offer_at_the_end_is_accepted_with_resume() {
        let (mut s, now) = playing(1);
        let outcome = s.apply_event(WebPlayerEvent::AutoplayOffered(id(50)), now);
        assert_eq!(outcome.command, Some(Command::Resume));
        assert!(!outcome.changed);
        assert_eq!(s.status(), Status::Playing);
        assert_eq!(
            s.current_id(),
            Some(id(1)),
            "nothing changes until it plays"
        );
    }

    #[test]
    fn stale_autoplay_events_are_ignored() {
        // A load is in flight: the offer belongs to the track it replaced.
        let (mut s, now) = playing(3);
        s.next(now);
        assert_eq!(
            s.apply_event(WebPlayerEvent::AutoplayOffered(id(50)), now),
            Outcome::default()
        );
        assert_eq!(
            s.apply_event(WebPlayerEvent::Autoplaying(id(50), ms(0)), now),
            Outcome::default()
        );
        assert_eq!(s.current_id(), Some(id(2)));
        assert_eq!(s.status(), Status::Loading);

        // Not playing (paused here): no offer is taken either.
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        s.toggle_play(now);
        assert_eq!(
            s.apply_event(WebPlayerEvent::AutoplayOffered(id(50)), now),
            Outcome::default()
        );
    }

    #[test]
    fn autoplaying_appends_the_item_and_previous_goes_back_through_the_queue() {
        let (mut s, t0) = playing(2);
        s.apply_event(WebPlayerEvent::Stopped, t0);
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), t0);
        s.remember([track(50, 180)]);

        let outcome = s.apply_event(WebPlayerEvent::Autoplaying(id(50), ms(1_500)), t0);
        assert!(outcome.changed);
        assert_eq!(outcome.command, None);
        assert_eq!(s.current_id(), Some(id(50)));
        assert_eq!(s.status(), Status::Playing);
        assert_eq!(s.position_ms(t0), 1_500);
        assert!(s.is_ticking());
        assert_eq!(s.duration_ms(), Some(180_000));
        assert!(s.queue().upcoming(5).is_empty());

        // The engine reports progress for it like for any track.
        s.apply_event(WebPlayerEvent::Progress(ms(4_000)), t0);
        assert_eq!(s.position_ms(t0), 4_000);

        // Late in the track: restart. Early: back to the previous item, which
        // is loaded as one of our own.
        let t1 = t0 + Duration::from_secs(10);
        assert_eq!(s.previous(t1), Some(Command::Seek(0)));
        s.apply_event(WebPlayerEvent::Progress(ms(0)), t1);
        assert_eq!(s.previous(t1), Some(Command::Load(id(2))));
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), t1);
        // And forward again through the autoplay item.
        let outcome = s.apply_event(WebPlayerEvent::Stopped, t1);
        assert_eq!(outcome.command, Some(Command::Load(id(50))));
    }

    #[test]
    fn autoplay_after_next_at_the_end_is_dropped_by_a_later_rewind() {
        let (mut s, now) = playing(2);
        s.next(now);
        s.apply_event(WebPlayerEvent::Playing(id(2), ms(0)), now);
        assert_eq!(s.next(now), Some(Command::Next));
        s.apply_event(WebPlayerEvent::Autoplaying(id(50), ms(0)), now);
        assert_eq!(s.current_id(), Some(id(50)));
        // The next autoplay item follows the same way.
        s.apply_event(WebPlayerEvent::Autoplaying(id(51), ms(0)), now);
        assert_eq!(s.current_id(), Some(id(51)));
        // Nothing more: back to the start, without the autoplay items.
        s.apply_event(WebPlayerEvent::Stopped, now);
        assert_eq!(s.current_id(), Some(id(1)));
        assert_eq!(s.status(), Status::Stopped);
        assert_eq!(s.queue().upcoming(10), vec![id(2)]);
    }

    #[test]
    fn autoplay_is_followed_only_while_the_last_item_plays() {
        let (mut s, now) = state();
        assert!(!s.should_follow_autoplay(), "nothing is loaded");
        s.start((1..=3).map(id).collect(), 0, false, None, now);
        assert!(!s.should_follow_autoplay());
        s.next(now);
        assert!(!s.should_follow_autoplay(), "item 3 is still to come");
        s.next(now);
        assert_eq!(s.current_id(), Some(id(3)));
        assert!(s.should_follow_autoplay());

        // Something queued, or repeat on, means the queue has a next item.
        s.add_to_queue(id(100));
        assert!(!s.should_follow_autoplay());
        s.next(now);
        assert_eq!(s.current_id(), Some(id(100)));
        assert!(s.should_follow_autoplay(), "the queued item is the last");
        s.cycle_repeat();
        assert_eq!(s.repeat(), Repeat::All);
        assert!(!s.should_follow_autoplay());
        s.cycle_repeat();
        assert_eq!(s.repeat(), Repeat::One);
        assert!(!s.should_follow_autoplay());
        s.cycle_repeat();
        assert!(s.should_follow_autoplay());

        // On an autoplay item it is the last one too; going back is not.
        s.apply_event(WebPlayerEvent::Playing(id(100), ms(0)), now);
        s.apply_event(WebPlayerEvent::Autoplaying(id(50), ms(0)), now);
        assert!(s.is_autoplay_current());
        assert!(s.should_follow_autoplay());
        s.previous(now);
        assert!(!s.is_autoplay_current());
        assert!(!s.should_follow_autoplay(), "the autoplay item is next");

        // Single track, shuffled: still the last.
        s.start(vec![id(1)], 0, false, None, now);
        s.toggle_shuffle();
        assert!(s.should_follow_autoplay());
    }

    #[test]
    fn something_queued_while_autoplay_follows_plays_first() {
        let (mut s, now) = playing(1);
        s.apply_event(WebPlayerEvent::AutoplayOffered(id(50)), now);
        s.apply_event(WebPlayerEvent::Autoplaying(id(50), ms(0)), now);
        s.add_to_queue(id(100));
        // The device moves on to the next autoplay track on its own.
        let outcome = s.apply_event(WebPlayerEvent::Autoplaying(id(51), ms(0)), now);
        assert_eq!(outcome.command, Some(Command::Load(id(100))));
        assert_eq!(s.current_id(), Some(id(100)));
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
