//! `RUSTIFY_SELFTEST=1`: drives the app without input, prints measurements
//! to stderr and quits.
//!
//! It runs one step per frame from the root view's `render`, which requests
//! the next animation frame while the test is running.

use std::{
    process::Command,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use gpui::{App, Entity, Window, point, px};

use crate::{
    Route, covers::HomeView, http::HttpStats, playback::Playback, player_bar::PlayerBar,
    tracks::TrackListView,
};

/// Pixels the track table scrolls per frame (~2,400 px/s at 60 Hz).
const SCROLL_STEP: f32 = 40.;
const SCROLL_FRAMES: usize = 240;
/// Repeated passes over the same rows show whether memory levels off.
const SCROLL_PASSES: u8 = 5;

pub struct Handles {
    pub home: Entity<HomeView>,
    pub tracks: Entity<TrackListView>,
    pub player: Entity<PlayerBar>,
    pub playback: Entity<Playback>,
    pub http: Arc<HttpStats>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    LoadHome,
    HoldHomeScreenshot,
    ScrollHomeDown,
    ScrollHomeUp,
    OpenTracks,
    ScrollTracks { pass: u8, frame: usize },
    TracksBackToTop,
    HoldTracksScreenshot,
    Done,
}

pub struct SelfTest {
    h: Handles,
    start: Instant,
    phase: Phase,
    phase_start: Instant,
    /// Set by the root view at the start of each `render`.
    pub frame_start: Option<Instant>,
    last_frame: Option<Instant>,
    intervals: Vec<f32>,
    cpu: Vec<f32>,
    td_per_frame: Vec<u64>,
    sent_at_mark: usize,
    ticks_at_start: u64,
}

fn rss_mb() -> f32 {
    Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<f32>().ok())
        .map(|kb| kb / 1024.)
        .unwrap_or(-1.)
}

fn stats(values: &mut [f32]) -> String {
    if values.is_empty() {
        return "n/a".into();
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let pick = |q: f32| values[((values.len() - 1) as f32 * q) as usize];
    format!(
        "p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms (n={})",
        pick(0.5),
        pick(0.95),
        values[values.len() - 1],
        values.len()
    )
}

impl SelfTest {
    pub fn new(h: Handles) -> Self {
        eprintln!("SELFTEST: start, rss {:.1} MB", rss_mb());
        let now = Instant::now();
        Self {
            h,
            start: now,
            phase: Phase::LoadHome,
            phase_start: now,
            frame_start: None,
            last_frame: None,
            intervals: Vec::new(),
            cpu: Vec::new(),
            td_per_frame: Vec::new(),
            sent_at_mark: 0,
            ticks_at_start: 0,
        }
    }

    fn enter(&mut self, phase: Phase) {
        self.phase = phase;
        self.phase_start = Instant::now();
    }

    fn in_phase(&self) -> Duration {
        self.phase_start.elapsed()
    }

    fn sent(&self) -> usize {
        self.h.http.sent.load(Ordering::Relaxed)
    }

    /// Called from the paint phase of the last element in the window, so the
    /// time since `frame_start` covers render, layout, prepaint and paint.
    pub fn record_paint(&mut self) {
        if !matches!(self.phase, Phase::ScrollTracks { .. }) {
            return;
        }
        let now = Instant::now();
        if let Some(start) = self.frame_start {
            self.cpu.push((now - start).as_secs_f32() * 1000.);
        }
        if let Some(last) = self.last_frame {
            self.intervals.push((now - last).as_secs_f32() * 1000.);
        }
        self.last_frame = Some(now);
    }

    /// Advances the test by one frame. Returns the route to show.
    pub fn step(&mut self, route: Route, window: &mut Window, cx: &mut App) -> Route {
        let mut route = route;
        match self.phase {
            Phase::LoadHome => {
                let responded = self.h.http.responded.load(Ordering::Relaxed);
                // 50 cards + the now-playing cover.
                if responded >= 51 || self.in_phase() > Duration::from_secs(10) {
                    eprintln!(
                        "SELFTEST: home covers: {} requests sent, {} responded after {} ms, rss {:.1} MB",
                        self.sent(),
                        responded,
                        self.in_phase().as_millis(),
                        rss_mb()
                    );
                    eprintln!("SELFTEST: SCREENSHOT home");
                    self.enter(Phase::HoldHomeScreenshot);
                }
            }
            Phase::HoldHomeScreenshot => {
                if self.in_phase() > Duration::from_millis(3000) {
                    self.sent_at_mark = self.sent();
                    self.enter(Phase::ScrollHomeDown);
                }
            }
            Phase::ScrollHomeDown => {
                let scroll = self.h.home.read(cx).scroll.clone();
                scroll.set_offset(point(px(0.), -scroll.max_offset().y));
                if self.in_phase() > Duration::from_millis(700) {
                    self.enter(Phase::ScrollHomeUp);
                }
            }
            Phase::ScrollHomeUp => {
                let scroll = self.h.home.read(cx).scroll.clone();
                scroll.set_offset(point(px(0.), px(0.)));
                if self.in_phase() > Duration::from_millis(700) {
                    eprintln!(
                        "SELFTEST: home scrolled to bottom and back: {} new requests (0 = cached)",
                        self.sent() - self.sent_at_mark
                    );
                    route = Route::Tracks;
                    self.enter(Phase::OpenTracks);
                }
            }
            Phase::OpenTracks => {
                if self.in_phase() > Duration::from_millis(800) {
                    self.drive_seek_bar(window, cx);
                    let table = self.h.tracks.read(cx).table.clone();
                    table.update(cx, |t, cx| t.set_selected_row(2, cx));
                    self.ticks_at_start = self.h.playback.read(cx).ticks;
                    self.sent_at_mark = self.sent();
                    eprintln!("SELFTEST: scroll pass 1 start, rss {:.1} MB", rss_mb());
                    self.h.tracks.read(cx).td_calls.set(0);
                    self.enter(Phase::ScrollTracks { pass: 1, frame: 0 });
                }
            }
            Phase::ScrollTracks { pass, frame } => {
                let tracks = self.h.tracks.read(cx);
                let td = tracks.td_calls.replace(0);
                if frame > 0 {
                    self.td_per_frame.push(td);
                }
                let table = tracks.table.clone();
                let handle = table
                    .read(cx)
                    .vertical_scroll_handle
                    .0
                    .borrow()
                    .base_handle
                    .clone();
                let y = (frame as f32 * SCROLL_STEP).min(-handle.max_offset().y.as_f32());
                handle.set_offset(point(px(0.), px(-y)));
                table.update(cx, |_, cx| cx.notify());
                if frame + 1 < SCROLL_FRAMES {
                    self.enter(Phase::ScrollTracks {
                        pass,
                        frame: frame + 1,
                    });
                } else {
                    self.report_scroll(pass, cx);
                    handle.set_offset(point(px(0.), px(0.)));
                    if pass < SCROLL_PASSES {
                        self.enter(Phase::ScrollTracks {
                            pass: pass + 1,
                            frame: 0,
                        });
                    } else {
                        self.sent_at_mark = self.sent();
                        self.enter(Phase::TracksBackToTop);
                    }
                }
            }
            Phase::TracksBackToTop => {
                if self.in_phase() > Duration::from_millis(1500) {
                    eprintln!(
                        "SELFTEST: track list back at top: {} new requests (0 = cached)",
                        self.sent() - self.sent_at_mark
                    );
                    // Slider events are emitted as effects and delivered after
                    // the update that caused them, so read the counters now,
                    // not right after driving the slider.
                    let player = self.h.player.read(cx);
                    eprintln!(
                        "SELFTEST: seek drag: {} Change events, {} Release events, engine seeks {}",
                        player.seek_changes,
                        player.seek_releases,
                        self.h.playback.read(cx).seeks,
                    );
                    let ticks = self.h.playback.read(cx).ticks - self.ticks_at_start;
                    let secs = self.start.elapsed().as_secs_f32();
                    eprintln!(
                        "SELFTEST: playback ticks during scrolling+wait: {ticks}; total run {secs:.1}s; position {:?}",
                        self.h.playback.read(cx).position
                    );
                    eprintln!("SELFTEST: SCREENSHOT tracks");
                    self.enter(Phase::HoldTracksScreenshot);
                }
            }
            Phase::HoldTracksScreenshot => {
                if self.in_phase() > Duration::from_millis(3500) {
                    eprintln!(
                        "SELFTEST: done after {:.1}s, http sent {}, rss {:.1} MB",
                        self.start.elapsed().as_secs_f32(),
                        self.sent(),
                        rss_mb()
                    );
                    self.enter(Phase::Done);
                    cx.quit();
                }
            }
            Phase::Done => {}
        }
        route
    }

    /// Simulates a drag on the seek bar: three moves, then mouse-up. This
    /// calls `SliderState`'s (doc-hidden) pointer handlers directly; it is
    /// not a real OS pointer drag.
    fn drive_seek_bar(&mut self, window: &mut Window, cx: &mut App) {
        let seek = self.h.player.read(cx).seek_state().clone();
        let seeks_before = self.h.playback.read(cx).seeks;
        let bounds = seek.read(cx).bounds();
        for pct in [0.3, 0.5, 0.7] {
            let pos = point(
                bounds.left() + bounds.size.width * pct,
                bounds.top() + bounds.size.height / 2.,
            );
            seek.update(cx, |s, cx| {
                s.update_value_by_position(gpui::Axis::Horizontal, pos, false, window, cx)
            });
        }
        seek.update(cx, |s, cx| s.handle_release(cx));
        eprintln!(
            "SELFTEST: seek drag driven at 30/50/70% then released (bar {:?}, engine seeks before: {seeks_before})",
            bounds.size
        );
    }

    fn report_scroll(&mut self, pass: u8, cx: &App) {
        let td = std::mem::take(&mut self.td_per_frame);
        let avg_td = td.iter().sum::<u64>() as f32 / td.len().max(1) as f32;
        let max_td = td.iter().max().copied().unwrap_or(0);
        eprintln!("SELFTEST: scroll pass {pass}: {SCROLL_FRAMES} frames at {SCROLL_STEP}px/frame");
        eprintln!(
            "SELFTEST:   frame interval {}",
            stats(&mut std::mem::take(&mut self.intervals))
        );
        eprintln!(
            "SELFTEST:   frame CPU (render..paint) {}",
            stats(&mut std::mem::take(&mut self.cpu))
        );
        eprintln!(
            "SELFTEST:   cells rendered per frame: avg {avg_td:.1}, max {max_td} (of {} total)",
            crate::tracks::TRACK_COUNT * 5
        );
        eprintln!(
            "SELFTEST:   rss {:.1} MB, http sent so far {}, playback ticks {}",
            rss_mb(),
            self.sent(),
            self.h.playback.read(cx).ticks
        );
        self.last_frame = None;
    }
}
