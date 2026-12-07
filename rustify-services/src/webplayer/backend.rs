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
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossbeam_channel::{select, unbounded, Receiver, Sender};
use rustify_core::{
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
/// Wake-up interval for timeouts.
const TICK: Duration = Duration::from_millis(500);
/// How long states for a track we just left (replaced, adopted away from,
/// stopped) are ignored: the SDK reports late and twice.
const LEFT_TRACK_TTL: Duration = Duration::from_secs(3);
/// How long to ignore SDK states that predate a local pause, resume or seek.
const SETTLE_TIMEOUT: Duration = Duration::from_millis(2_000);
/// How close a reported position must be to a requested seek to count as done.
const SEEK_TOLERANCE_MS: u64 = 1_500;
/// How long the device may report no track at all in the middle of ours before
/// that counts as another client having taken it (one such state alone can be
/// the SDK reconnecting).
const DEVICE_LOST_GRACE: Duration = Duration::from_secs(2);
/// How long after a resume the SDK may take to report our track playing. After
/// that the device is taken to have gone inactive (another client had it, and
/// kept reporting our track paused), and the track is started again through
/// the Web API, which activates the device.
const RESUME_CONFIRM_TIMEOUT: Duration = Duration::from_millis(2_500);
/// How the helper's error for a failed resume starts (see `player.html`).
const RESUME_FAILED: &str = "resume failed";
/// Foreign states this soon after our track started are late ones for what
/// played before (the other client's track from before a restart): not a
/// takeover.
const START_GRACE: Duration = Duration::from_millis(1_500);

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
    /// Another Spotify client took the device in the middle of our track (or
    /// the device stopped reporting anything for a while). The player let go:
    /// it sent nothing to the device, played nothing and forgot the track, so
    /// the owner must not load anything on its own either. The position is
    /// where our track had got to. The engine's queue is untouched:
    /// [`PlayerCommand::Resume`] (and [`PlayerCommand::PauseOrResume`]) then
    /// start its current item again from that position, a seek moves it, and
    /// anything that loads replaces it.
    TakenOver(Duration),
    /// Something went wrong; the message is for the user.
    LoadFailed(String),
    /// Spotify couldn't play this item.
    Unplayable(ItemId),
}

/// Start the web player. `on_event` is called on the player's thread for
/// everything it reports. Returns the command sender (same type the built-in
/// player uses) and the thread running it.
pub fn start(
    on_event: impl Fn(WebPlayerEvent) + Send + 'static,
) -> (Sender<PlayerEvent>, JoinHandle<()>) {
    let (cmd_tx, cmd_rx) = unbounded();
    let thread = thread::Builder::new()
        .name("web-player".into())
        .spawn(move || {
            let mut engine = Engine::new(Ui {
                on_event: Box::new(on_event),
            });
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
    /// The track URI the SDK last reported for it, which differs from `uri`
    /// when Spotify relinked the track for the user's market.
    reported_uri: Option<String>,
    /// Whether the SDK has reported this track playing yet.
    started: bool,
    /// When it was first reported playing (`None` for tracks that were
    /// already playing when we met them, and before it started).
    started_at: Option<Instant>,
    /// When a resume was sent for it that the SDK has not confirmed with an
    /// unpaused state yet: see [`RESUME_CONFIRM_TIMEOUT`].
    resume_sent_at: Option<Instant>,
    paused: bool,
    position_ms: u64,
    duration_ms: u64,
    /// Since when the device has reported no track at all, in the middle of
    /// this one: see [`DEVICE_LOST_GRACE`]. Cleared by any state for it.
    lost_since: Option<Instant>,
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

    /// The track was last seen within `END_OF_TRACK_MARGIN_MS` of its end, so
    /// the device moving on is it ending and not someone taking the device.
    fn is_near_end(&self) -> bool {
        self.duration_ms > 0 && self.position_ms + END_OF_TRACK_MARGIN_MS >= self.duration_ms
    }

    /// The track has played and is not at its end: the device leaving it now
    /// is someone else taking the device.
    fn is_mid_track(&self) -> bool {
        self.started && !self.is_near_end()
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
    /// Set when another client took the device ([`WebPlayerEvent::TakenOver`]):
    /// the position our track had reached. `current` is `None` and the queue
    /// still holds the track, which a resume restarts from there.
    released: Option<u64>,
    /// Track waiting for the device to become ready, with a start position.
    pending: Option<(PlaybackItem, u64)>,
    volume: f64,
    /// Tracks we just left, whose late or duplicate states are ignored.
    left: Vec<(String, Instant)>,
    /// Starts one track on the device through the Web API: device id, track
    /// URI, position in milliseconds. A field so that tests can replace it.
    play_request: Box<dyn Fn(&str, &str, u64) -> Result<(), String> + Send>,
    /// Everything sent to the helper, for tests (there is none to receive it).
    #[cfg(test)]
    sent: Vec<ToHelper>,
    /// What the Web API was asked to play, for tests: URI and position.
    #[cfg(test)]
    played: Vec<(String, u64)>,
}

impl Engine {
    fn new(ui: Ui) -> Self {
        Self {
            left: Vec::new(),
            play_request: Box::new(|device_id, uri, position_ms| {
                WebApi::global()
                    .play_on_device(device_id, &[uri.to_string()], position_ms)
                    .map_err(|err| err.to_string())
            }),
            #[cfg(test)]
            sent: Vec::new(),
            #[cfg(test)]
            played: Vec::new(),
            ui,
            helper: None,
            helper_started_at: None,
            device_id: None,
            queue: Queue::new(),
            current: None,
            released: None,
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
        // Tests have no helper to spawn: a device id says there is one.
        #[cfg(test)]
        if self.device_id.is_some() {
            return true;
        }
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
            self.helper_gone();
        }
    }

    fn helper_gone(&mut self) {
        self.device_id = None;
        self.helper_started_at = None;
        if let Some(current) = self.current.take() {
            // Retry the track once the helper is back.
            self.pending = Some((current.item, current.position_ms));
            self.ui.send(WebPlayerEvent::Pausing);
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
        #[cfg(test)]
        self.sent.push(msg.clone());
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
                let position = match (&self.current, self.released) {
                    (Some(current), _) => Some(current.position()),
                    (None, released) => released.map(Duration::from_millis),
                };
                let near_start = position.is_some_and(|p| p < PREVIOUS_TRACK_THRESHOLD);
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
        if self.released.is_some() && self.current.is_none() {
            // Whatever plays on the device now is someone else's.
            return;
        }
        if let Some(current) = &mut self.current {
            if current.started && !current.paused {
                current.paused = true;
                current.resume_sent_at = None;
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
                // The SDK may report our track paused after the device went
                // inactive, and do nothing for a resume: if it has not said
                // it plays soon, `check_timeouts` starts the track again.
                current.resume_sent_at = Some(Instant::now());
                current.expect(Some(false), None);
                self.ui.send(WebPlayerEvent::Resuming);
            }
            self.send_helper(ToHelper::Resume);
        } else if let Some(&item) = self.queue.get_current() {
            // After another client took the device, from where we were.
            self.play_item(item, self.released.unwrap_or(0));
        } else {
            // Nothing is loaded and nothing is queued (it ended, or was
            // stopped, while the owner's request to resume was on its way): say
            // so, or an owner that began loading waits for it for good.
            self.ui.send(WebPlayerEvent::Stopped);
        }
    }

    /// Starts `current` again from where it was through the Web API, which
    /// also activates the device when it had gone inactive.
    fn reload_current(&mut self) {
        let Some(current) = &self.current else { return };
        let (item, position_ms) = (current.item, current.position_ms);
        log::warn!("web player: the device did not resume; starting the track again");
        self.play_item(item, position_ms);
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
        } else if let Some(released) = &mut self.released {
            *released = position_ms;
            // The owner shows the track paused at the old position; tell it
            // the new one.
            self.ui
                .send(WebPlayerEvent::Progress(Duration::from_millis(position_ms)));
        }
    }

    fn stop(&mut self) {
        if let Some(current) = self.current.take() {
            self.leave(&current);
            self.send_helper(ToHelper::Pause);
        }
        self.pending = None;
        self.released = None;
        self.queue.clear();
        self.ui.send(WebPlayerEvent::Stopped);
    }

    /// Remembers that `current` was left, so that the SDK's late or duplicate
    /// states for it are not taken for the device moving on (or someone taking
    /// it).
    fn leave(&mut self, current: &Current) {
        self.remember_left(&current.uri);
        if let Some(uri) = &current.reported_uri {
            self.remember_left(uri);
        }
    }

    /// Remembers `uri` as one whose states are ignored for [`LEFT_TRACK_TTL`]
    /// from now.
    fn remember_left(&mut self, uri: &str) {
        let now = Instant::now();
        self.left
            .retain(|(known, at)| known != uri && now.duration_since(*at) < LEFT_TRACK_TTL);
        self.left.push((uri.to_string(), now));
    }

    /// The tracks a foreign state is about, so that a late state for them
    /// after a restart is not taken for another takeover.
    fn leave_foreign(&mut self, state: &PlayerState) {
        for uri in [&state.track_uri, &state.linked_from_uri]
            .into_iter()
            .flatten()
        {
            self.remember_left(uri);
        }
    }

    /// The state is for a track we left a moment ago.
    fn is_left(&self, state: &PlayerState) -> bool {
        self.left.iter().any(|(uri, at)| {
            at.elapsed() < LEFT_TRACK_TTL
                && (state.track_uri.as_deref() == Some(uri.as_str())
                    || state.linked_from_uri.as_deref() == Some(uri.as_str()))
        })
    }

    fn play_current(&mut self, position_ms: u64) {
        match self.queue.get_current() {
            Some(&item) => self.play_item(item, position_ms),
            None => self.stop(),
        }
    }

    /// Loading something forgets a takeover. The track it replaces is
    /// remembered as left.
    fn reset_for_load(&mut self) {
        if let Some(current) = self.current.take() {
            self.leave(&current);
            self.current = Some(current);
        }
        self.released = None;
    }

    fn play_item(&mut self, item: PlaybackItem, position_ms: u64) {
        self.reset_for_load();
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
        #[cfg(test)]
        self.played.push((uri.clone(), position_ms));
        match (self.play_request)(device_id, &uri, position_ms) {
            Ok(()) => {
                self.current = Some(Current {
                    item,
                    uri,
                    requested_at,
                    request_time: requested_at.elapsed(),
                    expected: None,
                    reported_uri: None,
                    started: false,
                    started_at: None,
                    resume_sent_at: None,
                    paused: false,
                    position_ms,
                    duration_ms: 0,
                    lost_since: None,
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
                    self.device_offline();
                }
            }
            FromHelper::State(state) => self.handle_state(state),
            FromHelper::Error { kind, message } => self.handle_error(&kind, &message),
        }
    }

    /// Our Connect device went offline. A track that plays on it is lost like
    /// in a takeover (the device comes back under another id, and Play then
    /// starts the track on that one); one that is still loading is tried again
    /// when it is back.
    fn device_offline(&mut self) {
        let Some(current) = &self.current else { return };
        if current.started {
            self.taken_over();
        } else if let Some(current) = self.current.take() {
            self.pending = Some((current.item, current.position_ms));
        }
    }

    fn handle_error(&mut self, kind: &str, message: &str) {
        // A resume the helper could not carry out: the device has gone
        // inactive. Start the track again instead of telling the user.
        if kind == "helper"
            && message.starts_with(RESUME_FAILED)
            && self
                .current
                .as_ref()
                .is_some_and(|c| c.resume_sent_at.is_some())
        {
            log::warn!("web player: {kind}: {message}");
            self.reload_current();
            return;
        }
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
            self.playback_error();
        }
        self.ui.send(WebPlayerEvent::LoadFailed(format!(
            "{explanation} ({message})"
        )));
    }

    /// Spotify could not play the track: it is unplayable.
    fn playback_error(&mut self) {
        if let Some(current) = self.current.take() {
            self.leave(&current);
            self.ui
                .send(WebPlayerEvent::Unplayable(current.item.item_id));
        }
    }

    fn handle_state(&mut self, state: PlayerState) {
        log::debug!(
            "web player: state {:?} (linked from {:?}) paused={} at {}/{} ms",
            state.track_uri,
            state.linked_from_uri,
            state.paused,
            state.position_ms,
            state.duration_ms,
        );
        let Some(current) = &mut self.current else {
            if self.released.is_some() {
                // Theirs. A late state of it must not count against a track we
                // start again.
                self.leave_foreign(&state);
            }
            return;
        };
        if !current.is_ours(&state) {
            // Something else is playing on the device, e.g. Spotify's autoplay
            // after our track ended, or another app took over the device.
            if current.started && state.track_uri.is_some() {
                let just_started = current
                    .started_at
                    .is_some_and(|at| at.elapsed() < START_GRACE);
                if just_started || self.is_left(&state) {
                    log::debug!("web player: ignoring a late state for a track we left");
                    return;
                }
                log::info!("web player: device moved to another track");
                self.device_moved(&state);
            } else if current.is_mid_track() {
                // The device reports nothing: it may be idle or playing for
                // someone else without telling us. `check_timeouts` decides
                // if that lasts.
                current.lost_since.get_or_insert_with(Instant::now);
            }
            return;
        }
        current.lost_since = None;
        if !state.paused {
            current.resume_sent_at = None;
        }
        if current.reported_uri.as_deref() != state.track_uri.as_deref() {
            current.reported_uri.clone_from(&state.track_uri);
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
            current.started_at = Some(Instant::now());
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
            self.track_finished(false);
            return;
        }

        // Skip states from before a local pause, resume or seek so the UI
        // doesn't flick back to the old value.
        if let Some(expected) = current.expected {
            // A resume the SDK has not confirmed is waited for until
            // `check_timeouts` gives up on it: its paused states are not news.
            let settled =
                expected.at.elapsed() > SETTLE_TIMEOUT && current.resume_sent_at.is_none();
            if expected.is_met_by(&state) || settled {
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

    /// The device left our track for another. In the middle of our track that
    /// is another client taking the device; near its end it is Spotify's own
    /// autoplay, which the player does not follow: our track is over.
    fn device_moved(&mut self, state: &PlayerState) {
        if !self.current.as_ref().is_some_and(Current::is_near_end) {
            log::info!("web player: the device left our track before its end");
            self.leave_foreign(state);
            self.taken_over();
            return;
        }
        self.track_finished(true);
    }

    /// Another client took the device in the middle of our track. Let go: the
    /// device is theirs, so nothing is sent to it (a pause would stop what the
    /// user just started), nothing is loaded and the queue stays as it is. The
    /// owner is told where we were; a resume starts the track again from there.
    /// Further states are ignored, as nothing is current.
    fn taken_over(&mut self) {
        let Some(current) = self.current.take() else {
            return;
        };
        self.leave(&current);
        self.pending = None;
        self.released = Some(current.position_ms);
        log::info!(
            "web player: taken over at {} ms; letting go of the device",
            current.position_ms
        );
        self.ui.send(WebPlayerEvent::TakenOver(current.position()));
    }

    /// Our track is over: either the device parked it (`moved_on` is false) or
    /// it already went on to another track. Plays the next item of the engine's
    /// queue, else stops.
    fn track_finished(&mut self, moved_on: bool) {
        log::info!("web player: track over (moved on: {moved_on})");
        if let Some(ended) = self.current.take() {
            self.leave(&ended);
        }
        self.queue.skip_to_following();
        if self.queue.get_current().is_some() {
            self.play_current(0);
            return;
        }
        self.end_playback();
    }

    /// Nothing is playing and nothing will: park the device and tell the UI.
    fn end_playback(&mut self) {
        if let Some(current) = self.current.take() {
            self.leave(&current);
        }
        self.released = None;
        self.send_helper(ToHelper::Pause);
        self.queue.clear();
        self.ui.send(WebPlayerEvent::Stopped);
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
        let resume_unconfirmed = self.current.as_ref().is_some_and(|c| {
            c.resume_sent_at
                .is_some_and(|at| at.elapsed() >= RESUME_CONFIRM_TIMEOUT)
        });
        if resume_unconfirmed {
            log::info!("web player: no state for our track playing after a resume");
            self.reload_current();
            return;
        }
        let device_lost = self.current.as_ref().is_some_and(|c| {
            c.is_mid_track()
                && c.lost_since
                    .is_some_and(|since| since.elapsed() >= DEVICE_LOST_GRACE)
        });
        if device_lost {
            log::info!("web player: the device reports no track any more");
            self.taken_over();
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

    use rustify_core::audio::normalize::NormalizationLevel;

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
                norm_level: NormalizationLevel::Track,
            },
            uri: uri.to_string(),
            requested_at: Instant::now(),
            request_time: Duration::ZERO,
            expected: None,
            reported_uri: None,
            started: true,
            started_at: None,
            resume_sent_at: None,
            paused: false,
            position_ms: 0,
            duration_ms: 200_000,
            lost_since: None,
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
    /// Where `OURS` was last seen: within the margin of its 200 s end.
    const NEAR_END: u64 = 198_500;

    type Events = Arc<Mutex<Vec<WebPlayerEvent>>>;

    fn id(uri: &str) -> ItemId {
        ItemId::from_uri(uri).unwrap()
    }

    /// An engine with no helper, reporting into the returned list. It already
    /// plays `OURS`, started and near its end. What it sends the helper is in
    /// `sent`.
    fn new_engine() -> (Engine, Events) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let mut engine = Engine::new(Ui {
            on_event: Box::new(move |event| sink.lock().unwrap().push(event)),
        });
        // Starting a track succeeds without a Web API (see `played`).
        engine.play_request = Box::new(|_, _, _| Ok(()));
        let mut ours = current(OURS);
        ours.position_ms = NEAR_END;
        engine.current = Some(ours);
        (engine, events)
    }

    fn take(events: &Events) -> Vec<WebPlayerEvent> {
        std::mem::take(&mut *events.lock().unwrap())
    }

    fn sent(engine: &mut Engine) -> Vec<ToHelper> {
        std::mem::take(&mut engine.sent)
    }

    fn at(position_ms: u64) -> Duration {
        Duration::from_millis(position_ms)
    }

    fn ago(seconds: u64) -> Instant {
        Instant::now()
            .checked_sub(Duration::from_secs(seconds))
            .expect("the machine has been up for a few seconds")
    }

    #[test]
    fn a_foreign_track_after_ours_stops_playback() {
        let (mut engine, events) = new_engine();
        engine.handle_state(state(AUTO_1, 0, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
        assert!(engine.current.is_none());
        // Nothing to adopt: a resume says nothing plays, and Next past the end
        // stops.
        engine.handle_command(PlayerCommand::Resume);
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
        engine.current = Some(current(OURS));
        engine.handle_command(PlayerCommand::Next);
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
    }

    #[test]
    fn stopping_with_nothing_on_the_device_sends_nothing() {
        let (mut engine, _) = new_engine();
        engine.current = None;
        engine.handle_command(PlayerCommand::Stop);
        assert!(sent(&mut engine).is_empty());
    }

    #[test]
    fn loading_remembers_the_track_it_replaces() {
        let (mut engine, _) = new_engine();
        engine.reset_for_load();
        assert!(engine.is_left(&state(OURS, 0, true)));
        assert!(!engine.is_left(&state(AUTO_1, 0, true)));
        assert!(engine.current.is_some(), "the load replaces it later");
    }
    #[test]
    fn a_parked_track_stops_at_once() {
        let (mut engine, events) = new_engine();
        engine.current.as_mut().unwrap().position_ms = 199_000;
        engine.handle_state(state(OURS, 0, true));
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

    // E1: late and duplicate states for a track we left.

    #[test]
    fn a_late_state_for_a_replaced_track_is_ignored_for_a_while() {
        let (mut engine, events) = new_engine();
        engine.reset_for_load();
        engine.current = Some(current(AUTO_1));
        engine.handle_state(state(OURS, 150_000, false));
        assert!(take(&events).is_empty());
        assert!(sent(&mut engine).is_empty());
        assert_eq!(engine.current.as_ref().unwrap().uri, AUTO_1);

        // Also when Spotify relinked it, whichever field names the old URI.
        let mut relinked = state(AUTO_2, 0, true);
        relinked.linked_from_uri = Some(OURS.into());
        engine.handle_state(relinked);
        assert!(take(&events).is_empty());

        // The memory is short: much later the same state is a real move.
        for (_, at) in &mut engine.left {
            *at = ago(4);
        }
        engine.handle_state(state(OURS, 0, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::TakenOver(at(0))]);
    }

    // E4: only a real track end is the end of our track.

    #[test]
    fn a_foreign_track_in_the_middle_of_ours_is_not_its_end() {
        let (mut engine, events) = new_engine();
        engine.current.as_mut().unwrap().position_ms = 5_000;
        engine.handle_state(state(AUTO_1, 0, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::TakenOver(at(5_000))]);
        assert!(engine.current.is_none());
        assert!(sent(&mut engine).is_empty(), "no pause: it is their track");

        // The edge of the margin, and a duration that is not known yet.
        let (mut engine, events) = new_engine();
        engine.current.as_mut().unwrap().position_ms = 200_000 - END_OF_TRACK_MARGIN_MS - 1;
        engine.handle_state(state(AUTO_1, 0, false));
        assert_eq!(
            take(&events),
            vec![WebPlayerEvent::TakenOver(at(200_000
                - END_OF_TRACK_MARGIN_MS
                - 1))]
        );
        let (mut engine, events) = new_engine();
        engine.current.as_mut().unwrap().position_ms = 200_000 - END_OF_TRACK_MARGIN_MS;
        engine.handle_state(state(AUTO_1, 0, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
        let (mut engine, events) = new_engine();
        let ours = engine.current.as_mut().unwrap();
        ours.duration_ms = 0;
        ours.position_ms = 1;
        engine.handle_state(state(AUTO_1, 0, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::TakenOver(at(1))]);
    }
    // Another client takes the device.

    /// An engine whose queue holds `OURS`, which
    /// plays at `position_ms` of its 200 s.
    fn engine_playing_at(position_ms: u64) -> (Engine, Events) {
        let (mut engine, events) = new_engine();
        engine.queue.fill(
            vec![PlaybackItem {
                item_id: id(OURS),
                norm_level: NormalizationLevel::Track,
            }],
            0,
        );
        engine.current.as_mut().unwrap().position_ms = position_ms;
        (engine, events)
    }

    #[test]
    fn a_foreign_track_mid_track_is_a_takeover_that_lets_go() {
        let (mut engine, events) = engine_playing_at(65_000);
        engine.handle_state(state(AUTO_1, 0, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::TakenOver(at(65_000))]);
        assert!(sent(&mut engine).is_empty(), "nothing is paused or played");
        assert!(engine.current.is_none());
        assert!(engine.pending.is_none());
        assert_eq!(engine.released, Some(65_000));
        assert!(
            engine.queue.get_current().is_some(),
            "the queue is left alone"
        );

        // Everything else the device reports is theirs: ignored.
        engine.handle_state(state(AUTO_1, 1_000, false));
        engine.handle_state(state(AUTO_2, 0, false));
        engine.handle_state(state(OURS, 66_000, false));
        assert!(take(&events).is_empty());
        assert!(sent(&mut engine).is_empty());

        // A pause has nothing of ours to pause, and must not pause theirs.
        engine.handle_command(PlayerCommand::Pause);
        assert!(!sent(&mut engine).contains(&ToHelper::Pause));
        assert!(take(&events).is_empty());

        // A seek moves the place a resume would start at.
        engine.handle_command(PlayerCommand::Seek {
            position: at(30_000),
        });
        assert_eq!(engine.released, Some(30_000));
        assert!(sent(&mut engine).is_empty());
        assert_eq!(
            take(&events),
            vec![WebPlayerEvent::Progress(at(30_000))],
            "the owner shows where a resume will start"
        );
    }

    #[test]
    fn a_foreign_track_near_the_end_is_still_our_track_ending() {
        let (mut engine, events) = engine_playing_at(NEAR_END);
        engine.handle_state(state(AUTO_1, 0, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
        assert_eq!(sent(&mut engine), vec![ToHelper::Pause]);
        assert!(engine.current.is_none());
        assert!(engine.released.is_none());
        assert!(engine.queue.get_current().is_none(), "the queue ended");
    }

    #[test]
    fn a_track_that_is_not_started_yet_cannot_be_taken_over() {
        let (mut engine, events) = engine_playing_at(0);
        let ours = engine.current.as_mut().unwrap();
        ours.started = false;
        engine.handle_state(state(AUTO_1, 0, false));
        engine.handle_state(PlayerState {
            track_uri: None,
            linked_from_uri: None,
            position_ms: 0,
            duration_ms: 0,
            paused: true,
        });
        engine.check_timeouts();
        assert!(take(&events).is_empty());
        assert!(engine.current.as_ref().unwrap().lost_since.is_none());
    }

    fn no_track() -> PlayerState {
        PlayerState {
            track_uri: None,
            linked_from_uri: None,
            position_ms: 0,
            duration_ms: 0,
            paused: true,
        }
    }

    #[test]
    fn a_device_that_stays_without_a_track_mid_track_is_a_takeover() {
        let (mut engine, events) = engine_playing_at(65_000);
        engine.handle_state(no_track());
        engine.check_timeouts();
        assert!(take(&events).is_empty(), "one state is not enough");
        // More of them do not restart the wait.
        engine.current.as_mut().unwrap().lost_since = Some(ago(3));
        engine.handle_state(no_track());
        engine.check_timeouts();
        assert_eq!(take(&events), vec![WebPlayerEvent::TakenOver(at(65_000))]);
        assert!(sent(&mut engine).is_empty());
        assert!(engine.current.is_none());
        assert_eq!(engine.released, Some(65_000));
    }

    #[test]
    fn a_transient_state_without_a_track_does_nothing_when_the_device_recovers() {
        let (mut engine, events) = engine_playing_at(65_000);
        // What the helper sends: the state without a track, then (it polls
        // for a few seconds after something that was playing) the same again
        // every second, which must not restart the wait.
        engine.handle_state(no_track());
        let first = engine.current.as_ref().unwrap().lost_since;
        assert!(first.is_some());
        engine.handle_state(no_track());
        assert_eq!(engine.current.as_ref().unwrap().lost_since, first);
        engine.check_timeouts();
        assert!(take(&events).is_empty(), "within the grace period");
        // Our track reports again before the wait is over, polled.
        engine.handle_state(state(OURS, 66_000, false));
        assert!(engine.current.as_ref().unwrap().lost_since.is_none());
        take(&events);
        engine.check_timeouts();
        assert!(take(&events).is_empty());
        assert!(engine.current.is_some());
        assert!(sent(&mut engine).is_empty());
    }

    #[test]
    fn no_track_near_the_end_is_not_a_takeover() {
        let (mut engine, events) = engine_playing_at(NEAR_END);
        engine.handle_state(no_track());
        assert!(engine.current.as_ref().unwrap().lost_since.is_none());
        engine.check_timeouts();
        assert!(take(&events).is_empty());
    }

    #[test]
    fn a_foreign_track_after_no_track_is_a_takeover_at_once() {
        let (mut engine, events) = engine_playing_at(65_000);
        engine.handle_state(no_track());
        engine.handle_state(state(AUTO_1, 0, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::TakenOver(at(65_000))]);
        assert!(sent(&mut engine).is_empty());
    }

    // After the device went inactive.

    /// `engine_playing_at`, with a device (so that starting a track does not
    /// try to spawn the helper) and our track paused at `position_ms`, which
    /// is what the SDK reports after a transfer away.
    fn engine_paused_at(position_ms: u64) -> (Engine, Events) {
        let (mut engine, events) = engine_playing_at(position_ms);
        engine.device_id = Some("device".into());
        engine.handle_state(state(OURS, position_ms, true));
        take(&events);
        let current = engine.current.as_ref().unwrap();
        assert!(current.paused, "the SDK's state paused it");
        (engine, events)
    }

    #[test]
    fn a_resume_the_sdk_never_confirms_starts_the_track_again() {
        let (mut engine, events) = engine_paused_at(65_000);
        engine.handle_command(PlayerCommand::Resume);
        assert_eq!(take(&events), vec![WebPlayerEvent::Resuming]);
        assert_eq!(sent(&mut engine), vec![ToHelper::Resume]);

        // Still paused states (the SDK's own) do not confirm it, and within
        // the time allowed nothing is reloaded. Nor do they flip the owner
        // back to paused, however long the resume has been out.
        engine
            .current
            .as_mut()
            .unwrap()
            .expected
            .as_mut()
            .unwrap()
            .at = ago(3);
        engine.handle_state(state(OURS, 65_000, true));
        engine.check_timeouts();
        assert!(engine.played.is_empty());
        assert!(take(&events).is_empty());

        engine.current.as_mut().unwrap().resume_sent_at = Some(ago(3));
        engine.check_timeouts();
        assert_eq!(engine.played, vec![(OURS.to_string(), 65_000)]);
        assert_eq!(take(&events), vec![WebPlayerEvent::Loading(id(OURS))]);
        // It is a new load, which the SDK confirms like any other.
        let current = engine.current.as_ref().unwrap();
        assert!(!current.started && current.resume_sent_at.is_none());
        engine.handle_state(state(OURS, 65_300, false));
        assert_eq!(
            take(&events),
            vec![WebPlayerEvent::Playing(id(OURS), at(65_300))]
        );
        // And only once.
        engine.check_timeouts();
        assert_eq!(engine.played.len(), 1);
    }

    #[test]
    fn a_resume_the_sdk_confirms_is_left_alone() {
        let (mut engine, events) = engine_paused_at(65_000);
        engine.handle_command(PlayerCommand::Resume);
        take(&events);
        engine.handle_state(state(OURS, 65_500, false));
        assert!(engine.current.as_ref().unwrap().resume_sent_at.is_none());
        engine.current.as_mut().unwrap().expected = None;
        engine.check_timeouts();
        assert!(engine.played.is_empty());

        // A pause right after the resume cancels the wait too.
        let (mut engine, events) = engine_paused_at(65_000);
        engine.handle_command(PlayerCommand::Resume);
        engine.handle_command(PlayerCommand::Pause);
        take(&events);
        engine.current.as_mut().unwrap().resume_sent_at = None;
        engine.check_timeouts();
        assert!(engine.played.is_empty());
    }

    #[test]
    fn a_failed_resume_starts_the_track_again_without_an_error() {
        let (mut engine, events) = engine_paused_at(65_000);
        engine.handle_command(PlayerCommand::Resume);
        take(&events);
        engine.handle_error("helper", "resume failed: Error: no list");
        assert_eq!(engine.played, vec![(OURS.to_string(), 65_000)]);
        assert_eq!(
            take(&events),
            vec![WebPlayerEvent::Loading(id(OURS))],
            "no LoadFailed"
        );

        // Any other helper error, or one with no resume out, is reported.
        let (mut engine, events) = engine_paused_at(65_000);
        engine.handle_error("helper", "resume failed: Error: no list");
        assert!(engine.played.is_empty());
        assert!(matches!(
            take(&events).as_slice(),
            [WebPlayerEvent::LoadFailed(_)]
        ));
    }

    #[test]
    fn a_reload_that_the_web_api_refuses_reports_the_failure() {
        let (mut engine, events) = engine_paused_at(65_000);
        engine.play_request = Box::new(|_, _, _| Err("no active device".into()));
        engine.handle_command(PlayerCommand::Resume);
        take(&events);
        engine.current.as_mut().unwrap().resume_sent_at = Some(ago(3));
        engine.check_timeouts();
        let reported = take(&events);
        assert_eq!(reported[0], WebPlayerEvent::Loading(id(OURS)));
        assert!(matches!(reported[1], WebPlayerEvent::LoadFailed(_)));
        assert!(engine.current.is_none());
    }

    #[test]
    fn the_device_going_offline_mid_track_is_a_takeover() {
        let (mut engine, events) = engine_playing_at(65_000);
        engine.device_id = Some("device".into());
        engine.handle_helper(FromHelper::NotReady {
            device_id: "other".into(),
        });
        assert!(take(&events).is_empty(), "not our device");
        engine.handle_helper(FromHelper::NotReady {
            device_id: "device".into(),
        });
        assert_eq!(take(&events), vec![WebPlayerEvent::TakenOver(at(65_000))]);
        assert_eq!(engine.released, Some(65_000));
        assert!(engine.current.is_none());
        assert!(engine.device_id.is_none());

        // A track still loading is tried again when the device is back.
        let (mut engine, events) = engine_playing_at(0);
        engine.device_id = Some("device".into());
        engine.current.as_mut().unwrap().started = false;
        engine.handle_helper(FromHelper::NotReady {
            device_id: "device".into(),
        });
        assert!(take(&events).is_empty());
        assert!(engine.current.is_none());
        assert!(engine.pending.is_some());
        engine.handle_helper(FromHelper::Ready {
            device_id: "new".into(),
        });
        assert_eq!(engine.played, vec![(OURS.to_string(), 0)]);
    }

    #[test]
    fn a_resume_after_the_device_went_offline_waits_for_the_new_device() {
        let (mut engine, events) = engine_playing_at(65_000);
        engine.device_id = Some("device".into());
        engine.handle_helper(FromHelper::NotReady {
            device_id: "device".into(),
        });
        take(&events);
        engine.handle_helper(FromHelper::Ready {
            device_id: "new".into(),
        });
        engine.handle_command(PlayerCommand::Resume);
        assert_eq!(take(&events), vec![WebPlayerEvent::Loading(id(OURS))]);
        assert_eq!(engine.played, vec![(OURS.to_string(), 65_000)]);
    }

    // A resume with nothing to play.

    #[test]
    fn a_resume_with_nothing_loaded_or_queued_says_so() {
        // The engine stopped (queue cleared, released forgotten) while the
        // owner's restart was on its way.
        let (mut engine, events) = engine_playing_at(65_000);
        engine.handle_state(state(AUTO_1, 0, false));
        take(&events);
        engine.handle_command(PlayerCommand::Stop);
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
        engine.handle_command(PlayerCommand::Seek {
            position: at(65_000),
        });
        engine.handle_command(PlayerCommand::Resume);
        assert_eq!(take(&events), vec![WebPlayerEvent::Stopped]);
        assert!(engine.played.is_empty());
        assert!(sent(&mut engine).is_empty());
    }

    // Late states of the other client's track after a restart.

    #[test]
    fn a_late_state_of_the_track_that_took_the_device_is_no_new_takeover() {
        let (mut engine, events) = engine_playing_at(65_000);
        engine.device_id = Some("device".into());
        engine.handle_state(state(AUTO_1, 0, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::TakenOver(at(65_000))]);

        // Play: our track starts again...
        engine.handle_command(PlayerCommand::Resume);
        assert_eq!(take(&events), vec![WebPlayerEvent::Loading(id(OURS))]);
        engine.handle_state(state(OURS, 65_300, false));
        assert_eq!(
            take(&events),
            vec![WebPlayerEvent::Playing(id(OURS), at(65_300))]
        );
        // ...and one late state of theirs arrives.
        engine.handle_state(state(AUTO_1, 12_000, false));
        assert!(take(&events).is_empty());
        assert!(engine.current.is_some());
        assert!(engine.released.is_none());
    }

    #[test]
    fn foreign_tracks_seen_while_released_are_remembered_too() {
        let (mut engine, events) = engine_playing_at(65_000);
        engine.device_id = Some("device".into());
        engine.handle_state(state(AUTO_1, 0, false));
        take(&events);
        // They moved on to another track while we were released.
        engine.handle_state(state(AUTO_2, 0, false));
        engine.handle_command(PlayerCommand::Resume);
        engine.handle_state(state(OURS, 65_300, false));
        engine.current.as_mut().unwrap().started_at = None;
        take(&events);
        engine.handle_state(state(AUTO_2, 2_000, false));
        assert!(take(&events).is_empty(), "AUTO_2 was theirs, too");
    }

    #[test]
    fn foreign_states_just_after_our_track_started_are_ignored() {
        let (mut engine, events) = engine_playing_at(0);
        engine.current.as_mut().unwrap().started = false;
        engine.handle_state(state(OURS, 0, false));
        assert!(engine.current.as_ref().unwrap().started_at.is_some());
        take(&events);
        // Nothing marks AUTO_1 as left: only the time since the start does.
        engine.current.as_mut().unwrap().position_ms = 5_000;
        engine.handle_state(state(AUTO_1, 0, false));
        assert!(take(&events).is_empty());
        assert!(engine.current.is_some());

        // A real takeover after that.
        engine.current.as_mut().unwrap().started_at = Some(ago(2));
        engine.handle_state(state(AUTO_1, 0, false));
        assert_eq!(take(&events), vec![WebPlayerEvent::TakenOver(at(5_000))]);
    }

    // E5: helper exit and playback errors.

    #[test]
    fn the_helper_exiting_retries_the_track() {
        let (mut engine, events) = new_engine();
        engine.helper_gone();
        assert_eq!(take(&events), vec![WebPlayerEvent::Pausing]);
        assert!(engine.pending.is_some());
        assert!(engine.current.is_none());
    }

    #[test]
    fn a_playback_error_makes_the_track_unplayable() {
        let (mut engine, events) = new_engine();
        engine.handle_error("playback_error", "boom");
        let reported = take(&events);
        assert_eq!(reported.len(), 2);
        assert_eq!(reported[0], WebPlayerEvent::Unplayable(id(OURS)));
        assert!(matches!(reported[1], WebPlayerEvent::LoadFailed(_)));
        assert!(engine.current.is_none());
        assert!(sent(&mut engine).is_empty());
    }
}
