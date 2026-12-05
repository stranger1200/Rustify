//! App-wide playback state, fed by a fake "engine" on its own OS thread.
//!
//! The real player (rustify-core) runs on its own threads and reports
//! `PLAYBACK_PROGRESS` every few hundred ms. This mimics that:
//!
//! engine thread --(futures mpsc, Send)--> task on the GPUI main thread
//!     --> `Entity<Playback>::update` + `cx.notify()` --> observers re-render.
//!
//! Commands go the other way over a std channel (`Playback::seek`, `toggle`).
//! Only the channel ends cross threads: `Entity`, `App` and `AsyncApp` are
//! not `Send`, so the engine thread never touches GPUI.

use std::{
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use futures::{StreamExt as _, channel::mpsc::UnboundedSender};
use gpui::{App, AppContext as _, Context, Entity, Global};

const TICK: Duration = Duration::from_millis(250);

/// Messages from the engine thread to the UI.
enum EngineEvent {
    Progress { position: Duration, playing: bool },
}

/// Messages from the UI to the engine thread.
enum EngineCommand {
    Seek(Duration),
    TogglePlay,
}

pub struct Playback {
    pub title: &'static str,
    pub artist: &'static str,
    pub cover_url: &'static str,
    pub position: Duration,
    pub duration: Duration,
    pub playing: bool,
    /// Number of progress ticks applied, for the self-test.
    pub ticks: u64,
    /// Number of seeks sent to the engine, for the self-test.
    pub seeks: u64,
    commands: mpsc::Sender<EngineCommand>,
}

/// Lets any view reach the playback entity with `cx.global::<PlaybackGlobal>()`.
pub struct PlaybackGlobal(pub Entity<Playback>);

impl Global for PlaybackGlobal {}

impl Playback {
    pub fn seek(&mut self, position: Duration, cx: &mut Context<Self>) {
        self.seeks += 1;
        // Show the new position at once rather than waiting for the next tick.
        self.position = position;
        let _ = self.commands.send(EngineCommand::Seek(position));
        cx.notify();
    }

    pub fn toggle_play(&mut self, cx: &mut Context<Self>) {
        self.playing = !self.playing;
        let _ = self.commands.send(EngineCommand::TogglePlay);
        cx.notify();
    }
}

/// Creates the playback entity, starts the engine thread and the task that
/// forwards its events, and stores the entity as a global.
pub fn init(cx: &mut App) -> Entity<Playback> {
    let duration = Duration::from_secs(3 * 60 + 45);
    let (command_tx, command_rx) = mpsc::channel();
    let (event_tx, mut event_rx) = futures::channel::mpsc::unbounded();

    let playback = cx.new(|_| Playback {
        title: "Harder, Better, Faster, Stronger",
        artist: "Daft Punk",
        cover_url: "https://i.scdn.co/image/ab67616d000048511e81bff9807a9e629fce5ade",
        position: Duration::ZERO,
        duration,
        playing: true,
        ticks: 0,
        seeks: 0,
        commands: command_tx,
    });

    thread::Builder::new()
        .name("fake-engine".into())
        .spawn(move || run_engine(duration, command_rx, event_tx))
        .expect("spawn engine thread");

    // Runs on the main thread. `cx.spawn` futures need not be Send; awaiting
    // the channel yields to GPUI's executor rather than blocking the UI.
    let weak = playback.downgrade();
    cx.spawn(async move |cx| {
        while let Some(event) = event_rx.next().await {
            let EngineEvent::Progress { position, playing } = event;
            let updated = weak.update(cx, |playback, cx| {
                playback.position = position;
                playback.playing = playing;
                playback.ticks += 1;
                cx.notify();
            });
            if updated.is_err() {
                break; // entity dropped
            }
        }
    })
    // Dropping the task would cancel the loop.
    .detach();

    cx.set_global(PlaybackGlobal(playback.clone()));
    playback
}

fn run_engine(
    duration: Duration,
    commands: mpsc::Receiver<EngineCommand>,
    events: UnboundedSender<EngineEvent>,
) {
    let mut position = Duration::ZERO;
    let mut playing = true;
    let mut last = Instant::now();
    loop {
        match commands.recv_timeout(TICK) {
            Ok(EngineCommand::Seek(to)) => position = to,
            Ok(EngineCommand::TogglePlay) => playing = !playing,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let now = Instant::now();
        if playing {
            position += now - last;
            if position >= duration {
                position = Duration::ZERO;
            }
        }
        last = now;
        // Fails once the UI side is gone: stop the thread then.
        if events
            .unbounded_send(EngineEvent::Progress { position, playing })
            .is_err()
        {
            return;
        }
    }
}

pub fn format_time(d: Duration) -> String {
    let secs = d.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
}
