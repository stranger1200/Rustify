//! Bottom player bar: transport icons, a thin Spotify-style seek bar fed by
//! the playback entity, and a volume slider.

use std::time::Duration;

use gpui::{
    AnyElement, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    ObjectFit, ParentElement, Render, SharedString, Styled, StyledImage as _, Subscription, Window,
    div, img, prelude::FluentBuilder as _, px, relative, rgb,
};
use gpui_base::{
    Slider as BaseSlider, SliderIndicator, SliderThumb, SliderTrack,
    slider::{SliderEvent, SliderState},
};
use gpui_component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit_assets::IconName;

use crate::playback::{Playback, PlaybackGlobal, format_time};

pub const PLAYER_BAR_HEIGHT: f32 = 88.;
const SPOTIFY_GREEN: u32 = 0x1db954;

pub struct PlayerBar {
    playback: Entity<Playback>,
    seek: Entity<SliderState>,
    volume: Entity<SliderState>,
    /// While the user drags the seek bar, engine ticks must not move the thumb
    /// out from under the pointer; this holds the dragged-to position instead.
    dragging_to: Option<Duration>,
    volume_label: SharedString,
    pub seek_changes: u64,
    pub seek_releases: u64,
    _subscriptions: Vec<Subscription>,
}

impl PlayerBar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // App-wide state is reached through a global holding the entity.
        let playback = cx.global::<PlaybackGlobal>().0.clone();
        let duration_ms = playback.read(cx).duration.as_millis() as f32;
        let seek = cx.new(|_| SliderState::new().min(0.).max(duration_ms).step(1000.));
        let volume = cx.new(|_| SliderState::new().min(0.).max(100.).default_value(70.));

        let subscriptions = vec![
            // `SliderState::set_value` takes `&mut Window`, so the bar mirrors
            // playback with `observe_in` (which hands us the window), not `observe`.
            cx.observe_in(&playback, window, |this, playback, window, cx| {
                if this.dragging_to.is_none() {
                    let ms = playback.read(cx).position.as_millis() as f32;
                    this.seek.update(cx, |s, cx| s.set_value(ms, window, cx));
                }
                cx.notify();
            }),
            cx.subscribe_in(&seek, window, |this, _, event: &SliderEvent, _, cx| {
                match event {
                    // Fires on every pointer move while dragging (and on click).
                    SliderEvent::Change(value) => {
                        this.seek_changes += 1;
                        this.dragging_to = Some(Duration::from_millis(value.end() as u64));
                    }
                    // Fires once on mouse-up: only now tell the engine to seek.
                    SliderEvent::Release(value) => {
                        this.seek_releases += 1;
                        this.dragging_to = None;
                        let to = Duration::from_millis(value.end() as u64);
                        eprintln!("seek bar released at {}", format_time(to));
                        this.playback.update(cx, |p, cx| p.seek(to, cx));
                    }
                }
                cx.notify();
            }),
            cx.subscribe_in(&volume, window, |this, _, event: &SliderEvent, _, cx| {
                let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
                this.volume_label = format!("{:.0}%", value.end()).into();
                cx.notify();
            }),
        ];

        Self {
            playback,
            seek,
            volume,
            dragging_to: None,
            volume_label: "70%".into(),
            seek_changes: 0,
            seek_releases: 0,
            _subscriptions: subscriptions,
        }
    }

    pub fn seek_state(&self) -> &Entity<SliderState> {
        &self.seek
    }

    fn icon_button(id: &'static str, icon: IconName) -> Button {
        Button::new(id).ghost().small().icon(Icon::new(icon))
    }
}

/// A thin Spotify-style slider built from gpui-base's headless parts: a 4px
/// track that turns green on hover, and a 12px knob shown only on hover.
///
/// gpui-component's styled `Slider` cannot do this: its 6px track and
/// always-visible 16px thumb are hard-coded.
fn thin_slider(
    group: &'static str,
    state: &Entity<SliderState>,
    pct: f32,
    fg: Hsla,
    track: Hsla,
) -> AnyElement {
    div()
        .group(group)
        .flex_1()
        .child(
            BaseSlider::new(state).w_full().child(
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
                                    .bg(fg)
                                    .group_hover(group, |s| s.bg(rgb(SPOTIFY_GREEN))),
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
                                    .group_hover(group, |s| s.opacity(1.)),
                            ),
                    ),
            ),
        )
        .into_any_element()
}

impl Render for PlayerBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let fg = theme.foreground;
        let track = fg.opacity(0.3);
        let playback = self.playback.read(cx);
        let position = self.dragging_to.unwrap_or(playback.position);
        let playing = playback.playing;

        let now_playing = h_flex()
            .w(px(300.))
            .gap_3()
            .child(
                img(playback.cover_url)
                    .size(px(56.))
                    .rounded(px(4.))
                    .object_fit(ObjectFit::Cover)
                    .with_loading(|| div().size_full().bg(rgb(0x282828)).into_any_element()),
            )
            .child(
                v_flex()
                    .min_w_0()
                    .child(div().text_sm().child(playback.title))
                    .child(div().text_xs().text_color(muted).child(playback.artist)),
            )
            .child(Self::icon_button("like", IconName::Heart));

        let transport = h_flex()
            .gap_2()
            .justify_center()
            .child(Self::icon_button("shuffle", IconName::Shuffle))
            .child(Self::icon_button("prev", IconName::SkipBack))
            .child(
                Button::new("play")
                    .icon(Icon::new(if playing {
                        IconName::Pause
                    } else {
                        IconName::Play
                    }))
                    .rounded(px(999.))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.playback.update(cx, |p, cx| p.toggle_play(cx));
                    })),
            )
            .child(Self::icon_button("next", IconName::SkipForward))
            .child(Self::icon_button("repeat", IconName::Repeat));

        let seek_pct = self.seek.read(cx).percentage().end;
        let volume_pct = self.volume.read(cx).percentage().end;

        let seek_row = h_flex()
            .w_full()
            .gap_2()
            .text_xs()
            .text_color(muted)
            .child(div().w(px(40.)).text_right().child(format_time(position)))
            .child(thin_slider("seek", &self.seek, seek_pct, fg, track))
            .child(div().w(px(40.)).child(format_time(playback.duration)));

        let center = v_flex()
            .flex_1()
            .max_w(px(720.))
            .gap_1()
            .items_center()
            .child(transport)
            .child(seek_row);

        let right = h_flex()
            .w(px(300.))
            .gap_2()
            .justify_end()
            .child(Self::icon_button("volume", IconName::Volume2))
            .child(div().w(px(110.)).child(thin_slider(
                "volume",
                &self.volume,
                volume_pct,
                fg,
                track,
            )))
            .child(
                div()
                    .w(px(36.))
                    .text_xs()
                    .text_color(muted)
                    .child(self.volume_label.clone()),
            );

        h_flex()
            .h(px(PLAYER_BAR_HEIGHT))
            .w_full()
            .flex_none()
            .px_4()
            .justify_between()
            .bg(rgb(0x000000))
            .child(now_playing)
            .child(center)
            .child(right)
            .when(self.dragging_to.is_some(), |this| this.cursor_grabbing())
    }
}
