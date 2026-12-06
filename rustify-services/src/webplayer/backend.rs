//! Rustify-side web player: takes the same `PlayerEvent` commands as the
//! built-in `rustify_core::player::Player`, plays the queue through the web
//! player helper, and reports progress as `WebPlayerEvent`s, which the UI maps
//! onto the same updates the built-in player causes, so the rest of the app
//! doesn't care which engine is in use.
//!
//! Tracks are played one at a time: the Web API starts a single URI on the
//! helper's Connect device, and the next one is started when the SDK reports
//! that the current one finished. Queue order, shuffle and repeat stay with
//! Rustify's own queue.

use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossbeam_channel::{select, unbounded, Receiver, Sender};
use rustify_core::{
    audio::normalize::NormalizationLevel,
    item_id::{ItemId, ItemIdType},
    player::{item::PlaybackItem, queue::Queue, PlayerCommand, PlayerEvent},
};

use super::protocol::{self, FromHelper, PlayerState, ToHelper, HELPER_FLAG};
use crate::webapi::WebApi;

/// Like the built-in player: "previous" restarts the track after this point.
const PREVIOUS_TRACK_THRESHOLD: Duration = Duration::from_secs(3);
/// A track counts as finished when it was last seen this close to its end.
const END_OF_TRACK_MARGIN_MS: u64 = 3_000;
/// How long to wait for the helper's Connect device before giving up.
const READY_TIMEOUT: Duration = Duration::from_secs(30);
/// Give up on a track that hasn't started playing after this long.
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a user "next" past the end of the queue waits for the device to
/// move on to an autoplay track before concluding that Autoplay is off.
const NEXT_TRACK_TIMEOUT: Duration = Duration::from_secs(3);
/// How long after our track ended (and parked) the device is given to move on
/// to an autoplay track by itself.
const ENDED_GRACE: Duration = Duration::from_secs(2);
/// Wake-up interval for timeouts.
const TICK: Duration = Duration::from_millis(500);
/// How long to ignore SDK states that predate a local pause, resume or seek.
const SETTLE_TIMEOUT: Duration = Duration::from_millis(2_000);
/// How close a reported position must be to a requested seek to count as done.
const SEEK_TOLERANCE_MS: u64 = 1_500;

/// What the web player reports to the UI. Each one corresponds to an update
/// the built-in player causes, with the same payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebPlayerEvent {
    /// Started loading this item.
    Loading(ItemId),
    /// This item is playing, from the given position.
    Playing(ItemId, Duration),
    /// The playback position changed.
    Progress(Duration),
    Pausing,
    Resuming,
    /// Nothing is playing any more.
    Stopped,
    /// Something went wrong; the message is for the user.
    LoadFailed(String),
    /// Spotify couldn't play this item.
    Unplayable(ItemId),
    /// Only with [`Options::follow_autoplay`]: our track ended and the device
    /// moved on to this autoplay track, which is paused and held back. Send
    /// [`PlayerCommand::Resume`] to play it (reported as
    /// [`WebPlayerEvent::Autoplaying`]); any load or stop drops it.
    AutoplayOffered(ItemId),
    /// Only with [`Options::follow_autoplay`]: the device is playing this
    /// autoplay item, from the given position.
    Autoplaying(ItemId, Duration),
}

/// Settings for [`start_with`].
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Whether to follow Spotify's autoplay: when the queue the player was
    /// given runs out and the account has Autoplay on, report the tracks the
    /// device moves on to ([`WebPlayerEvent::AutoplayOffered`],
    /// [`WebPlayerEvent::Autoplaying`]) instead of stopping. Off, the player
    /// stops when its queue ends. The default is off for good.
    pub follow_autoplay: AutoplayFollow,
}

/// A switch for following Spotify's autoplay that the owner of the player can
/// flip while it runs. The player reads it whenever a track ends, so it tells
/// the truth about the end of the queue: an owner that hands the player one
/// track at a time turns it on only while the track it handed over is the last
/// it will play. Clones share the switch.
#[derive(Clone, Debug, Default)]
pub struct AutoplayFollow(Arc<AtomicBool>);

impl AutoplayFollow {
    pub fn set(&self, follow: bool) {
        self.0.store(follow, Ordering::Relaxed);
    }

    pub fn get(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Start the web player. `on_event` is called on the player's thread for
/// everything it reports. Returns the command sender (same type the built-in
/// player uses) and the thread running it.
pub fn start(
    on_event: impl Fn(WebPlayerEvent) + Send + 'static,
) -> (Sender<PlayerEvent>, JoinHandle<()>) {
    start_with(Options::default(), on_event)
}

/// Like [`start`], with [`Options`].
pub fn start_with(
    options: Options,
    on_event: impl Fn(WebPlayerEvent) + Send + 'static,
) -> (Sender<PlayerEvent>, JoinHandle<()>) {
    let (cmd_tx, cmd_rx) = unbounded();
    let thread = thread::Builder::new()
        .name("web-player".into())
        .spawn(move || {
            let mut engine = Engine::new(
                Ui {
                    on_event: Box::new(on_event),
                },
                options,
            );
            engine.run(cmd_rx);
        })
        .expect("failed to spawn web player thread");
    (cmd_tx, thread)
}

/// Messages from the helper's stdout reader thread.
enum HelperMsg {
    Line(FromHelper),
    Exited,
}

struct Helper {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<HelperMsg>,
}

impl Helper {
    fn spawn() -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut child = Command::new(exe)
            .arg(HELPER_FLAG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("could not start the web player helper: {e}"))?;
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let (tx, rx) = unbounded();
        thread::Builder::new()
            .name("web-player-helper-reader".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if line.trim().is_empty() {
                        continue;
                    }
                    match protocol::decode::<FromHelper>(&line) {
                        Ok(msg) => {
                            if tx.send(HelperMsg::Line(msg)).is_err() {
                                return;
                            }
                        }
                        Err(err) => log::warn!("web player: bad helper message: {err}"),
                    }
                }
                let _ = tx.send(HelperMsg::Exited);
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { child, stdin, rx })
    }

    fn send(&mut self, msg: &ToHelper) -> bool {
        let line = protocol::encode(msg) + "\n";
        match self
            .stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.flush())
        {
            Ok(()) => true,
            Err(err) => {
                log::warn!("web player: could not write to helper: {err}");
                false
            }
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.send(&ToHelper::Shutdown);
        // Give it a moment to disconnect from Spotify, then make sure it's gone.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Reports `WebPlayerEvent`s to whoever started the player.
struct Ui {
    on_event: Box<dyn Fn(WebPlayerEvent) + Send>,
}

impl Ui {
    fn send(&self, event: WebPlayerEvent) {
        (self.on_event)(event);
    }
}

/// The track Rustify asked the helper to play.
struct Current {
    item: PlaybackItem,
    uri: String,
    /// When the Web API play request was sent.
    requested_at: Instant,
    /// How long the Web API play request took.
    request_time: Duration,
    /// A pause, resume or seek that the UI already shows but the SDK hasn't
    /// confirmed yet.
    expected: Option<Expected>,
    /// Whether the SDK has reported this track playing yet.
    started: bool,
    paused: bool,
    position_ms: u64,
    duration_ms: u64,
}

/// The outcome of a local command, shown in the UI before the SDK confirms it.
#[derive(Clone, Copy, Debug)]
struct Expected {
    paused: Option<bool>,
    position_ms: Option<u64>,
    at: Instant,
}

impl Expected {
    fn is_met_by(&self, state: &PlayerState) -> bool {
        self.paused.is_none_or(|paused| paused == state.paused)
            && self
                .position_ms
                .is_none_or(|pos| state.position_ms.abs_diff(pos) < SEEK_TOLERANCE_MS)
    }
}

impl Current {
    fn is_ours(&self, state: &PlayerState) -> bool {
        let uri = Some(self.uri.as_str());
        state.track_uri.as_deref() == uri || state.linked_from_uri.as_deref() == uri
    }

    fn position(&self) -> Duration {
        Duration::from_millis(self.position_ms)
    }

    /// Record the outcome of a local command, merged with any earlier one the
    /// SDK hasn't confirmed yet.
    fn expect(&mut self, paused: Option<bool>, position_ms: Option<u64>) {
        let earlier = self.expected.take();
        self.expected = Some(Expected {
            paused: paused.or(earlier.and_then(|e| e.paused)),
            position_ms: position_ms.or(earlier.and_then(|e| e.position_ms)),
            at: Instant::now(),
        });
    }
}

struct Engine {
    ui: Ui,
    helper: Option<Helper>,
    helper_started_at: Option<Instant>,
    device_id: Option<String>,
    queue: Queue,
    current: Option<Current>,
    /// Track waiting for the device to become ready, with a start position.
    pending: Option<(PlaybackItem, u64)>,
    volume: f64,
    options: Options,
    autoplay: Autoplay,
}

/// Where the engine is with Spotify's autoplay. Only ever anything but `Off`
/// with `Options::follow_autoplay`.
#[derive(Debug, Default)]
enum Autoplay {
    #[default]
    Off,
    /// The queue ran out (or the user skipped past its end) while `current`
    /// still plays or is parked, and the device may move on to an autoplay
    /// track. If it does before `until`, that track is adopted at once when
    /// `adopt` is set (the user asked for it, or autoplay was being followed
    /// already) and offered otherwise. If it doesn't, playback stops.
    Waiting { until: Instant, adopt: bool },
    /// The device moved on after our track ended. The new track is paused and
    /// held until the UI resumes (adopts) it or loads something else.
    /// `current` is `None`.
    Offered(Candidate),
    /// `current` is a track Spotify chose. Further moves of the device are
    /// followed without pausing.
    Following,
}

/// An autoplay track that was paused right after the device moved onto it.
#[derive(Debug)]
struct Candidate {
    item_id: ItemId,
    /// The URI as the SDK reports it, which is what `Current::is_ours` compares.
    uri: String,
    position_ms: u64,
    duration_ms: u64,
    /// When the helper was last asked to pause it.
    paused_at: Instant,
}

/// The track a state is on, when it is one autoplay can be followed to.
fn autoplay_track(state: &PlayerState) -> Option<(ItemId, String)> {
    let uri = state.track_uri.as_deref()?;
    let item_id = ItemId::from_uri(uri).filter(|id| id.id_type == ItemIdType::Track)?;
    Some((item_id, uri.to_string()))
}

impl Engine {
    fn new(ui: Ui, options: Options) -> Self {
        Self {
            options,
            autoplay: Autoplay::Off,
            ui,
            helper: None,
            helper_started_at: None,
            device_id: None,
            queue: Queue::new(),
            current: None,
            pending: None,
            volume: 1.0,
        }
    }

    fn run(&mut self, commands: Receiver<PlayerEvent>) {
        // Start the helper right away so the device is ready by the first play.
        self.ensure_helper();
        loop {
            let helper_rx = self
                .helper
                .as_ref()
                .map(|h| h.rx.clone())
                .unwrap_or_else(crossbeam_channel::never);
            select! {
                recv(commands) -> event => match event {
                    Ok(PlayerEvent::Command(command)) => self.handle_command(command),
                    Ok(_) => {}
                    Err(_) => break, // The controller is gone.
                },
                recv(helper_rx) -> msg => match msg {
                    Ok(HelperMsg::Line(msg)) => self.handle_helper(msg),
                    Ok(HelperMsg::Exited) | Err(_) => self.helper_exited(),
                },
                default(TICK) => {}
            }
            // After every message too: while the helper streams states the
            // wake-up above never fires.
            self.check_timeouts();
        }
        self.helper.take(); // Shuts the helper down.
    }

    // Helper lifecycle.

    fn ensure_helper(&mut self) -> bool {
        if self.helper.is_some() {
            return true;
        }
        match Helper::spawn() {
            Ok(mut helper) => {
                log::info!("web player: helper started");
                if let Some(token) = Self::token() {
                    helper.send(&ToHelper::Token {
                        access_token: token,
                    });
                }
                self.helper = Some(helper);
                self.helper_started_at = Some(Instant::now());
                true
            }
            Err(err) => {
                self.fail(err);
                false
            }
        }
    }

    fn helper_exited(&mut self) {
        if self.helper.take().is_some() {
            log::warn!("web player: helper exited");
            self.device_id = None;
            self.helper_started_at = None;
            self.autoplay = Autoplay::Off;
            if let Some(current) = self.current.take() {
                // Retry the track once the helper is back.
                self.pending = Some((current.item, current.position_ms));
                self.ui.send(WebPlayerEvent::Pausing);
            }
        }
    }

    fn token() -> Option<String> {
        match WebApi::global().streaming_access_token() {
            Ok(token) => Some(token),
            Err(err) => {
                log::warn!("web player: no Web API token: {err}");
                None
            }
        }
    }

    fn send_helper(&mut self, msg: ToHelper) {
        if let Some(helper) = &mut self.helper {
            if !helper.send(&msg) {
                self.helper_exited();
            }
        }
    }

    // Commands from the UI and media keys.

    fn handle_command(&mut self, command: PlayerCommand) {
        match command {
            PlayerCommand::LoadQueue { items, position } => {
                self.queue.fill(items, position);
                self.play_current(0);
            }
            PlayerCommand::LoadAndPlay { item } => self.play_item(item, 0),
            PlayerCommand::Preload { .. } | PlayerCommand::Configure { .. } => {}
            PlayerCommand::Pause => self.pause(),
            PlayerCommand::Resume => self.resume(),
            PlayerCommand::PauseOrResume => match &self.current {
                Some(current) if !current.paused => self.pause(),
                _ => self.resume(),
            },
            PlayerCommand::Previous => {
                let near_start = self
                    .current
                    .as_ref()
                    .is_some_and(|c| c.position() < PREVIOUS_TRACK_THRESHOLD);
                if near_start {
                    self.queue.skip_to_previous();
                    self.play_current(0);
                } else {
                    self.seek(0);
                }
            }
            PlayerCommand::Next => {
                self.queue.skip_to_next();
                if self.queue.get_current().is_some() {
                    self.play_current(0);
                } else if self.follows_autoplay()
                    && self.current.as_ref().is_some_and(|c| c.started)
                {
                    self.skip_into_autoplay();
                } else {
                    self.stop();
                }
            }
            PlayerCommand::Stop => self.stop(),
            PlayerCommand::Seek { position } => self.seek(position.as_millis() as u64),
            PlayerCommand::SetQueueBehavior { behavior } => self.queue.set_behaviour(behavior),
            PlayerCommand::AddToQueue { item } => self.queue.add(item),
            PlayerCommand::SetVolume { volume } => {
                self.volume = volume.clamp(0.0, 1.0);
                self.send_helper(ToHelper::Volume {
                    volume: self.volume,
                });
            }
        }
    }

    // Pause, resume and seek update the UI right away instead of waiting for
    // the SDK's state, which takes a round trip through Spotify's servers.

    fn pause(&mut self) {
        if let Some(current) = &mut self.current {
            if current.started && !current.paused {
                current.paused = true;
                current.expect(Some(true), None);
                self.ui.send(WebPlayerEvent::Pausing);
            }
        }
        self.send_helper(ToHelper::Pause);
    }

    fn resume(&mut self) {
        if let Some(current) = &mut self.current {
            if current.started && current.paused {
                current.paused = false;
                current.expect(Some(false), None);
                self.ui.send(WebPlayerEvent::Resuming);
            }
            self.send_helper(ToHelper::Resume);
        } else if matches!(self.autoplay, Autoplay::Offered(_)) {
            self.adopt_offered();
        } else if let Some(&item) = self.queue.get_current() {
            self.play_item(item, 0);
        }
    }

    fn seek(&mut self, position_ms: u64) {
        if let Some(current) = &mut self.current {
            current.position_ms = position_ms;
            if current.started {
                current.expect(None, Some(position_ms));
                self.ui.send(WebPlayerEvent::Progress(current.position()));
            }
            self.send_helper(ToHelper::Seek { position_ms });
        } else if let Some((_, pending_position)) = &mut self.pending {
            *pending_position = position_ms;
        }
    }

    fn stop(&mut self) {
        if self.current.take().is_some() {
            self.send_helper(ToHelper::Pause);
        }
        self.pending = None;
        self.autoplay = Autoplay::Off;
        self.queue.clear();
        self.ui.send(WebPlayerEvent::Stopped);
    }

    fn play_current(&mut self, position_ms: u64) {
        match self.queue.get_current() {
            Some(&item) => self.play_item(item, position_ms),
            None => self.stop(),
        }
    }

    fn play_item(&mut self, item: PlaybackItem, position_ms: u64) {
        // Loading something drops an offered autoplay track and ends following.
        self.autoplay = Autoplay::Off;
        self.ui.send(WebPlayerEvent::Loading(item.item_id));
        if item.item_id.id_type == ItemIdType::LocalFile {
            self.ui.send(WebPlayerEvent::LoadFailed(
                "Local files can't be played with the web player. Switch the playback engine to \
                 Built-in in Preferences to play them."
                    .to_string(),
            ));
            self.skip_unplayable();
            return;
        }
        if !self.ensure_helper() {
            return;
        }
        match self.device_id.clone() {
            Some(device_id) => self.request_play(&device_id, item, position_ms),
            None => {
                log::info!("web player: waiting for the Connect device");
                self.current = None;
                self.pending = Some((item, position_ms));
            }
        }
    }

    fn request_play(&mut self, device_id: &str, item: PlaybackItem, position_ms: u64) {
        let Some(uri) = item.item_id.to_uri() else {
            self.fail(format!("Can't play {:?} with the web player", item.item_id));
            return;
        };
        // Spotify starts playback on the device and the SDK then reports the
        // state, which is what actually moves the UI to "playing".
        let requested_at = Instant::now();
        match WebApi::global().play_on_device(device_id, std::slice::from_ref(&uri), position_ms) {
            Ok(()) => {
                self.current = Some(Current {
                    item,
                    uri,
                    requested_at,
                    request_time: requested_at.elapsed(),
                    expected: None,
                    started: false,
                    paused: false,
                    position_ms,
                    duration_ms: 0,
                });
            }
            Err(err) => {
                log::warn!("web player: play request failed: {err}");
                self.current = None;
                self.fail(format!(
                    "Spotify didn't start playback on the web player: {err}"
                ));
            }
        }
    }

    fn skip_unplayable(&mut self) {
        // Same as the built-in player: move on rather than stall the queue.
        self.queue.skip_to_following();
        if self.queue.get_current().is_some() {
            self.play_current(0);
        } else {
            self.stop();
        }
    }

    fn fail(&mut self, message: String) {
        log::error!("web player: {message}");
        self.ui.send(WebPlayerEvent::LoadFailed(message));
    }

    // Messages from the helper.

    fn handle_helper(&mut self, msg: FromHelper) {
        match msg {
            FromHelper::NeedToken => match Self::token() {
                Some(token) => self.send_helper(ToHelper::Token {
                    access_token: token,
                }),
                None => self.fail(
                    "The web player needs a Web API login. Re-authorize in Preferences → \
                     Account."
                        .to_string(),
                ),
            },
            FromHelper::Ready { device_id } => {
                log::info!("web player: Connect device ready");
                self.device_id = Some(device_id.clone());
                self.send_helper(ToHelper::Volume {
                    volume: self.volume,
                });
                if let Some((item, position_ms)) = self.pending.take() {
                    self.request_play(&device_id, item, position_ms);
                }
            }
            FromHelper::NotReady { device_id } => {
                if self.device_id.as_deref() == Some(device_id.as_str()) {
                    log::warn!("web player: Connect device went offline");
                    self.device_id = None;
                }
            }
            FromHelper::State(state) => self.handle_state(state),
            FromHelper::Error { kind, message } => self.handle_error(&kind, &message),
        }
    }

    fn handle_error(&mut self, kind: &str, message: &str) {
        let explanation = match kind {
            "initialization_error" => {
                "This system's web engine can't play Spotify (it needs DRM support)."
            }
            "authentication_error" => {
                "Spotify rejected the Web API token for playback. Re-authorize in Preferences → \
                 Account."
            }
            "account_error" => {
                "Spotify says this account can't use web playback (Premium is required)."
            }
            "playback_error" => "Spotify couldn't play this track in the web player.",
            _ => "The web player failed.",
        };
        log::error!("web player: {kind}: {message}");
        if kind == "playback_error" {
            if let Some(current) = self.current.take() {
                self.ui
                    .send(WebPlayerEvent::Unplayable(current.item.item_id));
            }
        }
        self.ui.send(WebPlayerEvent::LoadFailed(format!(
            "{explanation} ({message})"
        )));
    }

    fn handle_state(&mut self, state: PlayerState) {
        let Some(current) = &mut self.current else {
            self.update_offered(&state);
            return;
        };
        if !current.is_ours(&state) {
            // Something else is playing on the device, e.g. Spotify's autoplay
            // after our track ended, or another app took over the device.
            if current.started && state.track_uri.is_some() {
                log::info!("web player: device moved to another track");
                self.device_moved(state);
            }
            return;
        }
        if matches!(self.autoplay, Autoplay::Waiting { adopt: false, .. }) {
            // Our parked track again, while waiting to see if the device
            // moves on.
            return;
        }

        let was_started = current.started;
        let was_paused = current.paused;
        let last_position = current.position_ms;
        let duration = state.duration_ms.max(current.duration_ms);
        current.duration_ms = duration;

        if !was_started {
            if state.paused {
                return; // Still loading.
            }
            current.started = true;
            current.paused = false;
            current.position_ms = state.position_ms;
            log::info!(
                "web player: audio started {} ms after the play request (request took {} ms)",
                current.requested_at.elapsed().as_millis(),
                current.request_time.as_millis()
            );
            let item_id: ItemId = current.item.item_id;
            let position = current.position();
            self.ui.send(WebPlayerEvent::Playing(item_id, position));
            return;
        }

        // Spotify parks a finished single-track request paused at 0.
        let finished = state.paused
            && state.position_ms < 1_000
            && duration > 0
            && last_position + END_OF_TRACK_MARGIN_MS >= duration;
        if finished {
            log::info!("web player: track finished (parked at the start)");
            self.track_finished(None);
            return;
        }

        // Skip states from before a local pause, resume or seek so the UI
        // doesn't flick back to the old value.
        if let Some(expected) = current.expected {
            if expected.is_met_by(&state) || expected.at.elapsed() > SETTLE_TIMEOUT {
                current.expected = None;
            } else {
                return;
            }
        }

        current.position_ms = state.position_ms;
        current.paused = state.paused;
        let position = current.position();
        if state.paused != was_paused {
            if state.paused {
                self.ui.send(WebPlayerEvent::Pausing);
            } else {
                self.ui.send(WebPlayerEvent::Resuming);
            }
        }
        self.ui.send(WebPlayerEvent::Progress(position));
    }

    /// The device left our track for another, which is what Spotify's autoplay
    /// looks like.
    fn device_moved(&mut self, state: PlayerState) {
        if self.follows_autoplay() {
            if let Some((item_id, uri)) = autoplay_track(&state) {
                let adopt = match self.autoplay {
                    Autoplay::Following => true,
                    Autoplay::Waiting { adopt, .. } => adopt,
                    Autoplay::Off | Autoplay::Offered(_) => false,
                };
                if adopt {
                    self.adopt_playing(item_id, uri, &state);
                    return;
                }
            }
        }
        self.track_finished(Some(state));
    }

    /// Our track is over: either the device parked it (`moved_to` is `None`)
    /// or it already went on to the track in `moved_to`. Plays the next item of
    /// the engine's queue, else, when following autoplay, waits for or offers
    /// the track Spotify chose, else stops.
    fn track_finished(&mut self, moved_to: Option<PlayerState>) {
        let ended = self.current.take();
        self.queue.skip_to_following();
        if self.queue.get_current().is_some() {
            self.play_current(0);
            return;
        }
        if self.follows_autoplay() {
            match &moved_to {
                Some(state) => {
                    if let Some((item_id, uri)) = autoplay_track(state) {
                        self.offer(item_id, uri, state);
                        return;
                    }
                }
                None => {
                    // The device may still move on by itself in a moment, and
                    // would play unseen if we had already given up.
                    self.current = ended;
                    if !matches!(self.autoplay, Autoplay::Waiting { .. }) {
                        self.autoplay = Autoplay::Waiting {
                            until: Instant::now() + ENDED_GRACE,
                            adopt: matches!(self.autoplay, Autoplay::Following),
                        };
                    }
                    return;
                }
            }
        }
        self.end_playback();
    }

    /// Nothing is playing and nothing will: park the device and tell the UI.
    fn end_playback(&mut self) {
        self.current = None;
        self.autoplay = Autoplay::Off;
        self.send_helper(ToHelper::Pause);
        self.queue.clear();
        self.ui.send(WebPlayerEvent::Stopped);
    }

    /// The device moved on after our track ended: hold the new track paused
    /// and let the UI decide whether it plays.
    fn offer(&mut self, item_id: ItemId, uri: String, state: &PlayerState) {
        log::info!("web player: offering autoplay track {uri}");
        self.send_helper(ToHelper::Pause);
        self.queue.clear();
        self.autoplay = Autoplay::Offered(Candidate {
            item_id,
            uri,
            position_ms: state.position_ms,
            duration_ms: state.duration_ms,
            paused_at: Instant::now(),
        });
        self.ui.send(WebPlayerEvent::AutoplayOffered(item_id));
    }

    /// Keeps the offered track's position up to date and makes sure it stays
    /// paused.
    fn update_offered(&mut self, state: &PlayerState) {
        let Autoplay::Offered(candidate) = &mut self.autoplay else {
            return;
        };
        if state.track_uri.as_deref() != Some(candidate.uri.as_str()) {
            return;
        }
        candidate.position_ms = state.position_ms;
        candidate.duration_ms = state.duration_ms.max(candidate.duration_ms);
        // The pause may have been sent before the device was playing.
        if !state.paused && candidate.paused_at.elapsed() > SETTLE_TIMEOUT {
            candidate.paused_at = Instant::now();
            self.send_helper(ToHelper::Pause);
        }
    }

    /// The UI wants the offered autoplay track: it becomes the current one.
    fn adopt_offered(&mut self) {
        let candidate = match std::mem::take(&mut self.autoplay) {
            Autoplay::Offered(candidate) => candidate,
            other => {
                self.autoplay = other;
                return;
            }
        };
        let position = Duration::from_millis(candidate.position_ms);
        let item_id = candidate.item_id;
        let mut current = Self::autoplay_current(
            item_id,
            candidate.uri,
            candidate.position_ms,
            candidate.duration_ms,
        );
        // The SDK still reports it paused until the resume has gone through.
        current.expect(Some(false), None);
        self.current = Some(current);
        self.autoplay = Autoplay::Following;
        self.send_helper(ToHelper::Resume);
        self.ui.send(WebPlayerEvent::Autoplaying(item_id, position));
    }

    /// The device went to an autoplay track the UI doesn't need a say in (it
    /// asked for the skip, or was following autoplay already): it becomes the
    /// current one without being paused.
    fn adopt_playing(&mut self, item_id: ItemId, uri: String, state: &PlayerState) {
        log::info!("web player: following autoplay to {uri}");
        let mut current =
            Self::autoplay_current(item_id, uri, state.position_ms, state.duration_ms);
        current.paused = state.paused;
        self.current = Some(current);
        self.autoplay = Autoplay::Following;
        self.queue.clear();
        self.ui.send(WebPlayerEvent::Autoplaying(
            item_id,
            Duration::from_millis(state.position_ms),
        ));
        if state.paused {
            self.ui.send(WebPlayerEvent::Pausing);
        }
    }

    /// A track Spotify chose, already started on the device.
    fn autoplay_current(
        item_id: ItemId,
        uri: String,
        position_ms: u64,
        duration_ms: u64,
    ) -> Current {
        Current {
            item: PlaybackItem {
                item_id,
                norm_level: NormalizationLevel::Track,
            },
            uri,
            requested_at: Instant::now(),
            request_time: Duration::ZERO,
            expected: None,
            started: true,
            paused: false,
            position_ms,
            duration_ms,
        }
    }

    /// Whether the owner wants autoplay followed right now, which it says only
    /// while the track playing is the last one it will play. Read at every
    /// decision: when it is off, a track's end is the old immediate `Stopped`.
    fn follows_autoplay(&self) -> bool {
        self.options.follow_autoplay.get()
    }

    /// The user skipped past the end of what Rustify loaded: ask the device
    /// for its next track, which is the autoplay one when the account has
    /// Autoplay on, and give up if it doesn't move.
    fn skip_into_autoplay(&mut self) {
        self.autoplay = Autoplay::Waiting {
            until: Instant::now() + NEXT_TRACK_TIMEOUT,
            adopt: true,
        };
        self.send_helper(ToHelper::NextTrack);
    }

    fn check_timeouts(&mut self) {
        if self.device_id.is_none() && self.pending.is_some() {
            if let Some(started) = self.helper_started_at {
                if started.elapsed() > READY_TIMEOUT {
                    self.pending = None;
                    self.helper_started_at = None;
                    self.fail(
                        "The web player didn't connect to Spotify. Check your internet \
                         connection and the log for details."
                            .to_string(),
                    );
                }
            }
        }
        // Waiting also ends when the owner has stopped wanting autoplay (it
        // queued something meanwhile): it then takes the old way out.
        let gave_up = match self.autoplay {
            Autoplay::Waiting { until, .. } => Instant::now() >= until || !self.follows_autoplay(),
            _ => false,
        };
        if gave_up {
            log::info!("web player: the device did not move on to an autoplay track");
            self.end_playback();
            return;
        }
        let timed_out = self
            .current
            .as_ref()
            .is_some_and(|c| !c.started && c.requested_at.elapsed() > START_TIMEOUT);
        if timed_out {
            self.current = None;
            self.fail("Spotify didn't start the track on the web player in time.".to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn state(uri: &str, position_ms: u64, paused: bool) -> PlayerState {
        PlayerState {
            track_uri: Some(uri.to_string()),
            linked_from_uri: None,
            position_ms,
            duration_ms: 200_000,
            paused,
        }
    }

    fn current(uri: &str) -> Current {
        Current {
            item: PlaybackItem {
                item_id: ItemId::from_uri("spotify:track:6dgjPGmta3AhHA0kfcaBlQ").unwrap(),
                norm_level: rustify_core::audio::normalize::NormalizationLevel::Track,
            },
            uri: uri.to_string(),
            requested_at: Instant::now(),
            request_time: Duration::ZERO,
            expected: None,
            started: true,
            paused: false,
            position_ms: 0,
            duration_ms: 200_000,
        }
    }

    #[test]
    fn stale_states_do_not_meet_a_local_pause_or_seek() {
        let mut c = current("spotify:track:a");
        c.expect(Some(true), None);
        let expected = c.expected.unwrap();
        assert!(!expected.is_met_by(&state("spotify:track:a", 5_000, false)));
        assert!(expected.is_met_by(&state("spotify:track:a", 5_000, true)));

        // A seek while the pause is unconfirmed keeps both expectations.
        c.expect(None, Some(60_000));
        let expected = c.expected.unwrap();
        assert!(!expected.is_met_by(&state("spotify:track:a", 5_000, true)));
        assert!(!expected.is_met_by(&state("spotify:track:a", 60_000, false)));
        assert!(expected.is_met_by(&state("spotify:track:a", 60_400, true)));
    }

    const OURS: &str = "spotify:track:6dgjPGmta3AhHA0kfcaBlQ";
    const AUTO_1: &str = "spotify:track:4uLU6hMCjMI75M1A2tKUQC";
    const AUTO_2: &str = "spotify:track:0VjIjW4GlUZAMYd2vXMi3b";

    fn id(uri: &str) -> ItemId {
        ItemId::from_uri(uri).unwrap()
    }

    /// An engine with no helper, reporting into the returned list. It already
    /// plays `OURS`, started.
    fn new_engine(follow_autoplay: bool) -> (Engine, Arc<Mutex<Vec<WebPlayerEvent>>>) {
        let switch = AutoplayFollow::default();
        switch.set(follow_autoplay);
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let mut engine = Engine::new(
            Ui {
                on_event: Box::new(move |event| sink.lock().unwrap().push(event)),
            },
            Options {
                follow_autoplay: switch,
            },
        );
        engine.current = Some(current(OURS));
        (engine, events)
    }

    fn take(events: &Arc<Mutex<Vec<WebPlayerEvent>>>) -> Vec<WebPlayerEvent> {
        std::mem::take(&mut *events.lock().unwrap())
    }

    fn at(position_ms: u64) -> Duration {
        Duration::from_millis(position_ms)
    }

    #[test]
    fn without_follow_a_foreign_track_stops_playback() {
        let (mut engine, events) = new_engine(false);
        engine.handle_state(state(AUTO_1, 0, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
        assert!(engine.current.is_none());
        // Nothing to adopt, and Next past the end stops as before.
        engine.handle_command(PlayerCommand::Resume);
        assert!(take(&events).is_empty());
        engine.current = Some(current(OURS));
        engine.handle_command(PlayerCommand::Next);
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
    }

    #[test]
    fn a_foreign_track_after_ours_is_offered_and_adopted_on_resume() {
        let (mut engine, events) = new_engine(true);
        engine.handle_state(state(AUTO_1, 120, false));
        assert_eq!(
            take(&events),
            vec![WebPlayerEvent::AutoplayOffered(id(AUTO_1))]
        );
        assert!(engine.current.is_none(), "held back until the UI decides");

        // The device reports it paused at a slightly later position.
        engine.handle_state(state(AUTO_1, 350, true));
        assert!(take(&events).is_empty());

        engine.handle_command(PlayerCommand::Resume);
        assert_eq!(
            take(&events),
            vec![WebPlayerEvent::Autoplaying(id(AUTO_1), at(350))]
        );
        let current = engine.current.as_ref().unwrap();
        assert!(current.started && !current.paused);
        assert_eq!(current.item.item_id, id(AUTO_1));
        assert!(matches!(engine.autoplay, Autoplay::Following));

        // States from before the resume went through do not flip it to paused.
        engine.handle_state(state(AUTO_1, 350, true));
        assert!(take(&events).is_empty());
        // And it plays like any of our own tracks.
        engine.handle_state(state(AUTO_1, 2_000, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::Progress(at(2_000))]);
    }

    #[test]
    fn loading_or_stopping_drops_the_offer() {
        let (mut engine, events) = new_engine(true);
        engine.handle_state(state(AUTO_1, 0, false));
        take(&events);
        engine.handle_command(PlayerCommand::Stop);
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
        assert!(matches!(engine.autoplay, Autoplay::Off));
        engine.handle_command(PlayerCommand::Resume);
        assert!(take(&events).is_empty(), "nothing left to adopt");

        // Loading something else (here: nothing playable) does too.
        let (mut engine, events) = engine_offering();
        engine.handle_command(PlayerCommand::LoadQueue {
            items: Vec::new(),
            position: 0,
        });
        take(&events);
        assert!(matches!(engine.autoplay, Autoplay::Off));
    }

    fn engine_offering() -> (Engine, Arc<Mutex<Vec<WebPlayerEvent>>>) {
        let (mut engine, events) = new_engine(true);
        engine.handle_state(state(AUTO_1, 0, false));
        assert!(matches!(engine.autoplay, Autoplay::Offered(_)));
        (engine, events)
    }

    #[test]
    fn while_following_the_next_foreign_track_is_adopted_directly() {
        let (mut engine, events) = engine_offering();
        engine.handle_command(PlayerCommand::Resume);
        take(&events);
        engine.handle_state(state(AUTO_1, 1_000, false));
        take(&events);

        engine.handle_state(state(AUTO_2, 0, false));
        assert_eq!(
            take(&events),
            vec![WebPlayerEvent::Autoplaying(id(AUTO_2), at(0))]
        );
        assert_eq!(engine.current.as_ref().unwrap().item.item_id, id(AUTO_2));
    }

    #[test]
    fn next_past_the_end_adopts_the_track_the_device_moves_to() {
        let (mut engine, events) = new_engine(true);
        engine.handle_command(PlayerCommand::Next);
        assert!(take(&events).is_empty(), "waits for the device");
        assert!(matches!(
            engine.autoplay,
            Autoplay::Waiting { adopt: true, .. }
        ));
        // Our track keeps reporting meanwhile.
        engine.handle_state(state(OURS, 5_000, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::Progress(at(5_000))]);

        engine.handle_state(state(AUTO_1, 0, false));
        assert_eq!(
            take(&events),
            vec![WebPlayerEvent::Autoplaying(id(AUTO_1), at(0))]
        );
        assert!(matches!(engine.autoplay, Autoplay::Following));
    }

    #[test]
    fn next_past_the_end_stops_when_the_device_does_not_move() {
        let (mut engine, events) = new_engine(true);
        engine.handle_command(PlayerCommand::Next);
        engine.check_timeouts();
        assert!(take(&events).is_empty(), "still within the time limit");
        engine.autoplay = Autoplay::Waiting {
            until: Instant::now(),
            adopt: true,
        };
        engine.check_timeouts();
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
        assert!(engine.current.is_none());
        assert!(matches!(engine.autoplay, Autoplay::Off));
    }

    #[test]
    fn a_parked_track_gets_a_grace_period_before_stopping() {
        let (mut engine, events) = new_engine(true);
        engine.current.as_mut().unwrap().position_ms = 199_000;
        engine.handle_state(state(OURS, 0, true));
        assert!(take(&events).is_empty());
        assert!(matches!(
            engine.autoplay,
            Autoplay::Waiting { adopt: false, .. }
        ));

        // The parked state repeating changes nothing.
        engine.handle_state(state(OURS, 0, true));
        assert!(take(&events).is_empty());

        // The device then moves on: offered, not adopted.
        engine.handle_state(state(AUTO_1, 0, false));
        assert_eq!(
            take(&events),
            vec![WebPlayerEvent::AutoplayOffered(id(AUTO_1))]
        );

        // Without a move it stops once the grace period is over.
        let (mut engine, events) = new_engine(true);
        engine.current.as_mut().unwrap().position_ms = 199_000;
        engine.handle_state(state(OURS, 0, true));
        engine.autoplay = Autoplay::Waiting {
            until: Instant::now(),
            adopt: false,
        };
        engine.check_timeouts();
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
    }

    #[test]
    fn without_follow_a_parked_track_stops_at_once() {
        let (mut engine, events) = new_engine(false);
        engine.current.as_mut().unwrap().position_ms = 199_000;
        engine.handle_state(state(OURS, 0, true));
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
    }

    #[test]
    fn switching_follow_off_takes_the_old_way_out() {
        // Following, then the owner queues something: the device's next move
        // stops playback (the owner then loads its own track).
        let (mut engine, events) = engine_offering();
        engine.handle_command(PlayerCommand::Resume);
        take(&events);
        engine.options.follow_autoplay.set(false);
        engine.handle_state(state(AUTO_2, 0, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
        assert!(engine.current.is_none());
        assert!(matches!(engine.autoplay, Autoplay::Off));

        // Waiting on a parked track: no grace period once it is off.
        let (mut engine, events) = new_engine(true);
        engine.current.as_mut().unwrap().position_ms = 199_000;
        engine.handle_state(state(OURS, 0, true));
        engine.options.follow_autoplay.set(false);
        engine.check_timeouts();
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);

        // A track that ends while it is off does not even wait.
        let (mut engine, events) = new_engine(true);
        engine.options.follow_autoplay.set(false);
        engine.handle_state(state(AUTO_1, 0, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
    }

    #[test]
    fn only_tracks_are_followed() {
        let (mut engine, events) = new_engine(true);
        engine.handle_state(state("spotify:episode:512ojhOuo1ktJprKbVcKyQ", 0, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
    }

    #[test]
    fn matches_relinked_tracks() {
        let c = current("spotify:track:a");
        assert!(c.is_ours(&state("spotify:track:a", 0, false)));
        let mut relinked = state("spotify:track:b", 0, false);
        assert!(!c.is_ours(&relinked));
        relinked.linked_from_uri = Some("spotify:track:a".into());
        assert!(c.is_ours(&relinked));
    }
}
