//! The bottom player bar: what is playing, transport controls, the progress
//! bar and the volume. It reads the global [`PlaybackState`] and calls the
//! functions in `playback` for every action.
//!
//! The position is extrapolated by the state's clock, so the bar only needs to
//! redraw a few times a second while playing; a small task does that.
//!
//! The thin sliders are gpui-base's headless slider parts. Their own value is
//! only used for input: what is drawn comes from the playback state (or from
//! the drag in progress), so the engine's reports and the user's drag never
//! fight over the thumb.

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, Div, Entity, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div, px, relative, rgb,
};
use gpui::{AppContext as _, prelude::FluentBuilder as _};
use gpui_base::{
    Slider as BaseSlider, SliderIndicator, SliderThumb, SliderTrack,
    slider::{SliderEvent, SliderState},
};
use gpui_component::{Icon, h_flex, v_flex};
use gpui_kit_assets::IconName;
use rustify_core::item_id::ItemId;

use super::{
    PanelMode, PanelState,
    player_parts::{CoverCache, artist_links, cover_url},
};
use crate::{
    playback::{self, EngineState, PlaybackState, Repeat, Status, format_time},
    theme,
};

/// How often the progress bar and elapsed time redraw while playing.
const TICK: Duration = Duration::from_millis(250);
/// The seek slider's resolution (permille of the track).
const SEEK_STEPS: f32 = 1000.;
const ART_SIZE: f32 = 56.;
/// While playing, a position this far before the one shown is a jump (a seek
/// back); less is jitter between the engine's reports and our extrapolation.
const BACK_SLACK_MS: u64 = 300;
/// A position this far past the one shown is a jump (a seek forward). More
/// than a second, because the position normally runs ahead until the label
/// rolls over.
const FORWARD_SLACK_MS: u64 = 1_500;

/// The position the seek bar and the elapsed-time label show.
///
/// The exact position is used whenever it jumps (seek, resume, pause, a new
/// track). While playing it moves only when the label's whole second does, and
/// then jumps to the exact position, so bar and label change on the same frame.
#[derive(Default)]
struct ShownPosition {
    ms: u64,
    item: Option<ItemId>,
    running: bool,
}

impl ShownPosition {
    /// Takes the exact `position` and returns what to show.
    fn update(&mut self, item: Option<ItemId>, running: bool, position: u64) -> u64 {
        let jumped = self.item != item
            || self.running != running
            || !running
            || position + BACK_SLACK_MS < self.ms
            || position > self.ms + FORWARD_SLACK_MS;
        let rolled_over = position / 1000 > self.ms / 1000;
        if jumped || rolled_over {
            self.ms = position;
        }
        self.item = item;
        self.running = running;
        self.ms
    }

    /// The next update shows the exact position (after the user seeked).
    fn reset(&mut self) {
        self.item = None;
    }
}

pub struct PlayerBar {
    playback: Entity<PlaybackState>,
    panel: Entity<PanelState>,
    seek: Entity<SliderState>,
    volume: Entity<SliderState>,
    /// Where the user has dragged the seek thumb (0..=SEEK_STEPS) on which
    /// item, until they let go and the seek is sent. The slider only reports
    /// the release while it is enabled, so a drag that outlives its item or
    /// the bar's seekability is dropped in `render`.
    seek_drag: Option<(ItemId, f32)>,
    shown: ShownPosition,
    covers: CoverCache,
    _subscriptions: Vec<Subscription>,
}

impl PlayerBar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let playback = playback::state(cx);
        let panel = PanelState::global(cx);
        let volume_now = playback.read(cx).volume() as f32;
        let seek = cx.new(|_| SliderState::new().min(0.).max(SEEK_STEPS).default_value(0.));
        let volume = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(100.)
                .default_value(volume_now * 100.)
        });

        let subscriptions = vec![
            cx.observe(&playback, |_, _, cx| cx.notify()),
            cx.observe(&panel, |_, _, cx| cx.notify()),
            cx.subscribe(&seek, |this, _, event: &SliderEvent, cx| match event {
                SliderEvent::Change(value) => {
                    let item = this.playback.read(cx).current_id();
                    this.seek_drag = item.map(|item| (item, value.end()));
                    cx.notify();
                }
                SliderEvent::Release(value) => {
                    // A drag for another item was dropped already.
                    let current = this.playback.read(cx).current_id();
                    if let Some((item, _)) = this.seek_drag.take()
                        && Some(item) == current
                    {
                        this.shown.reset();
                        playback::seek_fraction(f64::from(value.end() / SEEK_STEPS), cx);
                    }
                    cx.notify();
                }
            }),
            cx.subscribe(&volume, |_, _, event: &SliderEvent, cx| {
                if let SliderEvent::Change(value) = event {
                    playback::set_volume(f64::from(value.end() / 100.), cx);
                }
            }),
        ];

        // Redraw while the position moves.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let alive = this.update(cx, |bar, cx| {
                    if bar.playback.read(cx).is_ticking() && bar.seek_drag.is_none() {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        Self {
            playback,
            panel,
            seek,
            volume,
            seek_drag: None,
            shown: ShownPosition::default(),
            covers: CoverCache::default(),
            _subscriptions: subscriptions,
        }
    }
}

/// A round 32px icon button. Muted, white on hover, accent when `active`;
/// dim and inert when not `enabled`. The caller adds the click handler.
fn control(id: &'static str, icon: IconName, active: bool, enabled: bool) -> Stateful<Div> {
    let color = if active {
        theme::ACCENT
    } else {
        theme::TEXT_MUTED
    };
    div()
        .id(id)
        .size(px(32.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .text_color(rgb(color))
        .when(enabled, |d| {
            d.cursor_pointer().hover(move |s| {
                s.text_color(rgb(if active {
                    theme::ACCENT_HOVER
                } else {
                    theme::TEXT
                }))
            })
        })
        .when(!enabled, |d| d.opacity(0.4))
        .child(Icon::new(icon).size_4())
}

/// A thin Spotify-style slider built from gpui-base's headless parts: a 4px
/// track whose fill turns accent-coloured on hover, and a 12px knob shown only
/// on hover. gpui-component's styled `Slider` cannot do this (its track is 6px
/// and its thumb always visible).
fn thin_slider(
    group: &'static str,
    state: &Entity<SliderState>,
    fraction: f32,
    enabled: bool,
) -> AnyElement {
    let track: Hsla = rgb(theme::ELEVATED_HOVER).into();
    let pct = fraction.clamp(0., 1.);
    div()
        .group(group)
        .flex_1()
        .child(
            BaseSlider::new(state).w_full().disabled(!enabled).child(
                SliderTrack::new(state)
                    // Taller hit area than the visible 4px bar.
                    .h(px(16.))
                    .w_full()
                    .flex()
                    .items_center()
                    .child(
                        SliderIndicator::new(state)
                            .relative()
                            .w_full()
                            .h(px(4.))
                            .rounded_full()
                            .bg(track)
                            .child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .h_full()
                                    .w(relative(pct))
                                    .rounded_full()
                                    .bg(rgb(theme::TEXT))
                                    .when(enabled, |d| {
                                        d.group_hover(group, |s| s.bg(rgb(theme::ACCENT)))
                                    }),
                            )
                            .child(
                                SliderThumb::new(state)
                                    .absolute()
                                    .top(px(-4.))
                                    .left(relative(pct))
                                    .ml(px(-6.))
                                    .size(px(12.))
                                    .rounded_full()
                                    .bg(gpui::white())
                                    .opacity(0.)
                                    .when(enabled, |d| d.group_hover(group, |s| s.opacity(1.))),
                            ),
                    ),
            ),
        )
        .into_any_element()
}

fn toggle_panel(mode: PanelMode, cx: &mut App) {
    PanelState::global(cx).update(cx, |panel, cx| panel.toggle(mode, cx));
}

impl Render for PlayerBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let panel_mode = self.panel.read(cx).mode();

        // Everything the bar shows, copied out so the rest can borrow `self`.
        let (
            track,
            has_item,
            status,
            shuffle,
            repeat,
            volume,
            muted,
            error,
            engine,
            position,
            duration,
            item,
            ticking,
        ) = {
            let state = self.playback.read(cx);
            (
                state.current_track().cloned(),
                state.current_id().is_some(),
                state.status(),
                state.shuffle(),
                state.repeat(),
                state.volume(),
                state.is_muted(),
                state.error().map(str::to_owned),
                state.engine(),
                state.position_ms(now),
                state.duration_ms(),
                state.current_id(),
                state.is_ticking(),
            )
        };

        // --- Left: what is playing -----------------------------------------
        let art: AnyElement = {
            let url = track.as_ref().and_then(|t| cover_url(t, ART_SIZE));
            match self.covers.get(url, px(ART_SIZE), cx) {
                Some(cover) => cover.into_any_element(),
                None => div()
                    .size(px(ART_SIZE))
                    .flex_none()
                    .rounded(px(4.))
                    .bg(rgb(theme::ELEVATED))
                    .into_any_element(),
            }
        };
        let (title, subtitle): (SharedString, AnyElement) = match (&track, has_item) {
            (Some(track), _) => {
                let subtitle = match (&error, status) {
                    (Some(message), Status::Stopped) => muted_line(message, theme::ERROR),
                    _ => artist_links(track, "bar-artist", px(11.), theme::TEXT_MUTED, theme::TEXT)
                        .into_any_element(),
                };
                (track.name.to_string().into(), subtitle)
            }
            (None, true) => ("Loading\u{2026}".into(), muted_line("", theme::TEXT_MUTED)),
            (None, false) => match (engine, &error) {
                (EngineState::NotConnected(reason), _) => (
                    "Not connected".into(),
                    muted_line(reason, theme::TEXT_FAINT),
                ),
                (_, Some(message)) => ("Nothing playing".into(), muted_line(message, theme::ERROR)),
                _ => ("Nothing playing".into(), muted_line("", theme::TEXT_MUTED)),
            },
        };
        let title_color = if has_item {
            theme::TEXT
        } else {
            theme::TEXT_MUTED
        };
        let now_playing = h_flex()
            .w(theme::SIDE_PANEL_WIDTH)
            .flex_none()
            .gap_3()
            .items_center()
            .child(art)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(title_color))
                            .truncate()
                            .child(title),
                    )
                    .child(subtitle),
            )
            .when(track.is_some(), |d| {
                // Shows the "not saved" state only: the app does not write to
                // the library from here yet, and has no "is saved" lookup.
                d.child(
                    div()
                        .id("bar-save")
                        .size(px(32.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(Icon::new(IconName::Plus).size_4()),
                )
            });

        // --- Middle: transport and progress --------------------------------
        let playing = matches!(status, Status::Playing | Status::Loading);
        // Nothing to toggle while the engine is still starting the track.
        let can_toggle = has_item && status != Status::Loading;
        let repeat_icon = if repeat == Repeat::One {
            IconName::Repeat1
        } else {
            IconName::Repeat
        };
        let transport = h_flex()
            .gap_2()
            .items_center()
            .justify_center()
            .child(
                control("shuffle", IconName::Shuffle, shuffle, has_item)
                    .on_click(|_, _, cx| playback::toggle_shuffle(cx)),
            )
            .child(
                control("prev", IconName::SkipBack, false, has_item)
                    .on_click(|_, _, cx| playback::previous(cx)),
            )
            .child(
                div()
                    .id("play")
                    .size(px(32.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(rgb(theme::TEXT))
                    .text_color(rgb(0x000000))
                    .when(can_toggle, |d| {
                        d.cursor_pointer().hover(|s| s.bg(rgb(theme::TEXT_MUTED)))
                    })
                    .when(!can_toggle, |d| d.opacity(0.4))
                    .on_click(|_, _, cx| playback::toggle_play_pause(cx))
                    .child(
                        Icon::new(if playing {
                            IconName::Pause
                        } else {
                            IconName::Play
                        })
                        .size_4(),
                    ),
            )
            .child(
                control("next", IconName::SkipForward, false, has_item)
                    .on_click(|_, _, cx| playback::next(cx)),
            )
            .child(
                control("repeat", repeat_icon, repeat != Repeat::Off, has_item)
                    .on_click(|_, _, cx| playback::cycle_repeat(cx)),
            );

        let seekable = duration.is_some() && matches!(status, Status::Playing | Status::Paused);
        if self
            .seek_drag
            .is_some_and(|(dragged, _)| Some(dragged) != item || !seekable)
        {
            self.seek_drag = None;
        }
        let (shown_ms, fraction) = match (duration, self.seek_drag) {
            (Some(total), Some((_, drag))) if total > 0 => {
                let fraction = drag / SEEK_STEPS;
                ((total as f32 * fraction) as u64, fraction)
            }
            // Moves with the elapsed time beside it, not on every redraw.
            (Some(total), None) if total > 0 => {
                let shown = self.shown.update(item, ticking, position);
                (shown, shown as f32 / total as f32)
            }
            _ => (0, 0.),
        };
        let time = |ms: u64| format_time(Duration::from_millis(ms));
        let seek_row = h_flex()
            .w_full()
            .gap_2()
            .items_center()
            .text_size(px(11.))
            .text_color(rgb(theme::TEXT_MUTED))
            .child(div().w(px(40.)).text_right().child(time(shown_ms)))
            .child(thin_slider("seek", &self.seek, fraction, seekable))
            .child(
                div()
                    .w(px(40.))
                    .child(duration.map_or_else(|| "0:00".to_string(), time)),
            );

        let center = v_flex()
            .flex_1()
            .min_w_0()
            .max_w(px(720.))
            .items_center()
            .child(transport)
            .child(seek_row);

        // --- Right: panels, mute, volume -----------------------------------
        let volume_icon = if muted || volume <= 0. {
            IconName::VolumeX
        } else {
            IconName::Volume2
        };
        let right = h_flex()
            .w(theme::SIDE_PANEL_WIDTH)
            .flex_none()
            .gap_1()
            .items_center()
            .justify_end()
            .child(
                control(
                    "now-playing-view",
                    IconName::PanelRight,
                    panel_mode == PanelMode::NowPlaying,
                    true,
                )
                .on_click(|_, _, cx| toggle_panel(PanelMode::NowPlaying, cx)),
            )
            .child(
                control(
                    "queue",
                    IconName::ListMusic,
                    panel_mode == PanelMode::Queue,
                    true,
                )
                .on_click(|_, _, cx| toggle_panel(PanelMode::Queue, cx)),
            )
            .child(
                control(
                    "connect",
                    IconName::MonitorSpeaker,
                    panel_mode == PanelMode::Connect,
                    true,
                )
                .on_click(|_, _, cx| toggle_panel(PanelMode::Connect, cx)),
            )
            .child(
                control("mute", volume_icon, false, true)
                    .on_click(|_, _, cx| playback::toggle_mute(cx)),
            )
            .child(div().w(px(100.)).child(thin_slider(
                "volume",
                &self.volume,
                volume as f32,
                true,
            )));

        h_flex()
            .h(theme::PLAYER_BAR_HEIGHT)
            .w_full()
            .flex_none()
            .px_4()
            .items_center()
            .justify_between()
            .child(now_playing)
            .child(center)
            .child(right)
    }
}

/// A one-line secondary text under the title.
fn muted_line(text: &str, color: u32) -> AnyElement {
    div()
        .text_size(px(11.))
        .text_color(rgb(color))
        .truncate()
        .child(SharedString::from(text.to_string()))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use rustify_core::item_id::ItemIdType;

    use super::*;

    fn track(n: u128) -> Option<ItemId> {
        Some(ItemId::new(n, ItemIdType::Track))
    }

    #[test]
    fn the_bar_holds_still_until_the_second_rolls_over() {
        let mut shown = ShownPosition::default();
        // A seek to 83.6 s while playing shows exactly that.
        assert_eq!(shown.update(track(1), true, 83_600), 83_600);
        // Redraws within the second change nothing, even though time passes.
        assert_eq!(shown.update(track(1), true, 83_850), 83_600);
        assert_eq!(shown.update(track(1), true, 83_990), 83_600);
        // At the rollover the bar catches up to the exact position.
        assert_eq!(shown.update(track(1), true, 84_020), 84_020);
        assert_eq!(shown.update(track(1), true, 84_900), 84_020);
        assert_eq!(shown.update(track(1), true, 85_010), 85_010);
    }

    #[test]
    fn jumps_show_the_exact_position() {
        let mut shown = ShownPosition::default();
        shown.update(track(1), true, 10_200);
        // Report jitter backwards is not a jump.
        assert_eq!(shown.update(track(1), true, 10_050), 10_200);
        // A seek back, a long seek forward, and a seek within the second.
        assert_eq!(shown.update(track(1), true, 4_300), 4_300);
        assert_eq!(shown.update(track(1), true, 61_900), 61_900);
        // Pausing and resuming.
        assert_eq!(shown.update(track(1), false, 62_450), 62_450);
        assert_eq!(shown.update(track(1), true, 62_450), 62_450);
        assert_eq!(shown.update(track(1), true, 62_700), 62_450);
        // A new track starts at its own position.
        assert_eq!(shown.update(track(2), true, 150), 150);
        // After the user's own seek the next update is exact.
        shown.reset();
        assert_eq!(shown.update(track(2), true, 900), 900);
    }
}
