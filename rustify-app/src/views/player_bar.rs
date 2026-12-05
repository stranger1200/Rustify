//! The bottom player bar. Static this round: nothing is playing and the
//! buttons do nothing. The thin sliders are live (they move when dragged) so
//! the final look can be judged; playback wiring comes later.

use gpui::{
    AnyElement, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window, div, px, relative, rgb,
};
use gpui_base::{
    Slider as BaseSlider, SliderIndicator, SliderThumb, SliderTrack, slider::SliderState,
};
use gpui_component::{
    Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit_assets::IconName;

use crate::theme;

pub struct PlayerBar {
    seek: Entity<SliderState>,
    volume: Entity<SliderState>,
    _subscriptions: Vec<Subscription>,
}

impl PlayerBar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let seek = cx.new(|_| SliderState::new().min(0.).max(100.).default_value(0.));
        let volume = cx.new(|_| SliderState::new().min(0.).max(100.).default_value(70.));
        // Re-render when a slider moves, so the fill follows the thumb.
        let subscriptions = vec![
            cx.observe(&seek, |_, _, cx| cx.notify()),
            cx.observe(&volume, |_, _, cx| cx.notify()),
        ];
        Self {
            seek,
            volume,
            _subscriptions: subscriptions,
        }
    }

    fn icon_button(id: &'static str, icon: IconName) -> Button {
        Button::new(id).ghost().small().icon(Icon::new(icon))
    }
}

/// A thin Spotify-style slider built from gpui-base's headless parts: a 4px
/// track whose fill turns accent-coloured on hover, and a 12px knob shown only
/// on hover. gpui-component's styled `Slider` cannot do this (its track is 6px
/// and its thumb always visible).
fn thin_slider(group: &'static str, state: &Entity<SliderState>, pct: f32) -> AnyElement {
    let track: Hsla = rgb(theme::ELEVATED_HOVER).into();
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
                                    .bg(rgb(theme::TEXT))
                                    .group_hover(group, |s| s.bg(rgb(theme::ACCENT))),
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
        let muted = rgb(theme::TEXT_MUTED);

        let now_playing = h_flex()
            .w(theme::SIDE_PANEL_WIDTH)
            .flex_none()
            .gap_3()
            .child(div().size(px(56.)).rounded(px(4.)).bg(rgb(theme::ELEVATED)))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(muted)
                    .child("Nothing playing"),
            );

        let transport = h_flex()
            .gap_2()
            .items_center()
            .justify_center()
            .child(Self::icon_button("shuffle", IconName::Shuffle))
            .child(Self::icon_button("prev", IconName::SkipBack))
            .child(
                div()
                    .id("play")
                    .size(px(32.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(rgb(theme::TEXT))
                    .text_color(rgb(0x000000))
                    .child(Icon::new(IconName::Play).size_4()),
            )
            .child(Self::icon_button("next", IconName::SkipForward))
            .child(Self::icon_button("repeat", IconName::Repeat));

        let seek_pct = self.seek.read(cx).percentage().end;
        let volume_pct = self.volume.read(cx).percentage().end;

        let seek_row = h_flex()
            .w_full()
            .gap_2()
            .items_center()
            .text_size(px(11.))
            .text_color(muted)
            .child(div().w(px(40.)).text_right().child("0:00"))
            .child(thin_slider("seek", &self.seek, seek_pct))
            .child(div().w(px(40.)).child("0:00"));

        let center = v_flex()
            .flex_1()
            .min_w_0()
            .max_w(px(720.))
            .items_center()
            .child(transport)
            .child(seek_row);

        let right = h_flex()
            .w(theme::SIDE_PANEL_WIDTH)
            .flex_none()
            .gap_2()
            .items_center()
            .justify_end()
            .child(Self::icon_button("volume", IconName::Volume2))
            .child(
                div()
                    .w(px(110.))
                    .child(thin_slider("volume", &self.volume, volume_pct)),
            );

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
