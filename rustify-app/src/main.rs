//! GPUI preview of the Rustify UI.
//!
//! A static layout skeleton used to check that a GPUI / gpui-component app can
//! live in the same workspace as the druid-based `rustify-gui`. No Spotify
//! calls are made.

use gpui::{
    App, AppContext, Bounds, Context, IntoElement, ParentElement, Render, SharedString, Styled,
    TitlebarOptions, Window, WindowBounds, WindowOptions, div, px, size,
};
use gpui_component::{
    ActiveTheme, Root, Theme, ThemeMode,
    button::{Button, ButtonVariants},
    h_flex, v_flex,
};

const SIDEBAR_WIDTH: f32 = 280.;
const NOW_PLAYING_WIDTH: f32 = 300.;
const PLAYER_BAR_HEIGHT: f32 = 72.;

struct RustifyApp;

impl RustifyApp {
    fn panel_heading(text: impl Into<SharedString>) -> impl IntoElement {
        div().text_xl().font_weight(gpui::FontWeight::BOLD).child(text.into())
    }
}

impl Render for RustifyApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();

        let sidebar = v_flex()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex_none()
            .p_4()
            .gap_3()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            .child(Self::panel_heading("Your Library"))
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Playlists will appear here."),
            );

        let content = v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .p_6()
            .gap_3()
            .child(div().text_3xl().font_weight(gpui::FontWeight::BOLD).child("Good evening"))
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Home feed placeholder."),
            );

        let now_playing = v_flex()
            .w(px(NOW_PLAYING_WIDTH))
            .h_full()
            .flex_none()
            .p_4()
            .gap_3()
            .bg(theme.sidebar)
            .border_l_1()
            .border_color(theme.border)
            .child(Self::panel_heading("Now playing"))
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Nothing playing."),
            );

        let player_bar = h_flex()
            .h(px(PLAYER_BAR_HEIGHT))
            .w_full()
            .flex_none()
            .px_4()
            .gap_2()
            .justify_center()
            .bg(theme.secondary)
            .border_t_1()
            .border_color(theme.border)
            .child(Button::new("previous").label("Previous"))
            .child(Button::new("play").primary().label("Play"))
            .child(Button::new("next").label("Next"));

        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(sidebar)
                    .child(content)
                    .child(now_playing),
            )
            .child(player_bar)
    }
}

fn main() {
    gpui_platform::application().run(|cx: &mut App| {
        // Must run before any gpui-component element is built. It installs
        // the theme in Light mode, so switch to Dark afterwards.
        gpui_component::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);

        let options = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("Rustify (GPUI preview)".into()),
                ..Default::default()
            }),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1280.), px(800.)),
                cx,
            ))),
            ..Default::default()
        };

        cx.open_window(options, |window, cx| {
            let view = cx.new(|_| RustifyApp);
            // gpui-component overlays (dialogs, popovers, tooltips) need the
            // window's root view to be a `Root` wrapping the app view.
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("failed to open window");

        cx.activate(true);
        eprintln!("rustify-app: window opened");
    });
}
