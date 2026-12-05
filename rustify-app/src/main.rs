//! GPUI preview of the Rustify UI (capabilities spike).
//!
//! Fake data only; no Spotify login or player API. Exercises a 10,000-row
//! track table, thin seek/volume sliders, remote cover art, live playback
//! updates from a background thread and Lucide icons.
//!
//! `RUSTIFY_SELFTEST=1` drives the app by itself, prints timings and quits
//! (see `selftest.rs`). `RUSTIFY_HTTP_LOG=1` logs every HTTP request.

mod assets;
mod covers;
mod http;
mod playback;
mod player_bar;
mod selftest;
mod tracks;

use std::sync::Arc;

use gpui::{
    App, AppContext, Bounds, Context, Entity, IntoElement, ParentElement, Render, SharedString,
    Styled, TitlebarOptions, Window, WindowBounds, WindowOptions, canvas, div, px, rgb, size,
};
use gpui_component::{
    ActiveTheme, Icon, Root, Theme, ThemeMode,
    button::{Button, ButtonVariants},
    h_flex, v_flex,
};
use gpui_kit_assets::IconName;

use crate::{
    covers::HomeView,
    player_bar::PlayerBar,
    selftest::{Handles, SelfTest},
    tracks::TrackListView,
};

const SIDEBAR_WIDTH: f32 = 280.;

/// The page shown in the main column. A real app would keep a history of
/// these for back/forward (see the report on `NavStack`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    Home,
    Tracks,
}

struct RustifyApp {
    route: Route,
    home: Entity<HomeView>,
    tracks: Entity<TrackListView>,
    player_bar: Entity<PlayerBar>,
    selftest: Option<SelfTest>,
}

impl RustifyApp {
    fn nav_button(
        &self,
        id: &'static str,
        icon: IconName,
        label: &'static str,
        route: Route,
        cx: &mut Context<Self>,
    ) -> Button {
        let button = Button::new(id)
            .icon(Icon::new(icon))
            .label(label)
            .w_full()
            .justify_start()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.route = route;
                cx.notify();
            }));
        if self.route == route {
            button.primary()
        } else {
            button.ghost()
        }
    }
}

impl Render for RustifyApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(test) = self.selftest.as_mut() {
            test.frame_start = Some(std::time::Instant::now());
            self.route = test.step(self.route, window, cx);
            window.request_animation_frame();
        }

        let muted = cx.theme().muted_foreground;
        let foreground = cx.theme().foreground;
        let sidebar = v_flex()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex_none()
            .p_2()
            .gap_1()
            .bg(rgb(0x121212))
            .rounded(px(8.))
            .child(self.nav_button("nav-home", IconName::House, "Home", Route::Home, cx))
            .child(self.nav_button(
                "nav-tracks",
                IconName::ListMusic,
                "Liked Songs",
                Route::Tracks,
                cx,
            ))
            .child(
                div()
                    .px_3()
                    .pt_4()
                    .text_sm()
                    .text_color(muted)
                    .child(SharedString::from("Your Library")),
            );

        let content = div()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(rgb(0x121212))
            .rounded(px(8.))
            .overflow_hidden()
            .child(match self.route {
                Route::Home => self.home.clone().into_any_element(),
                Route::Tracks => self.tracks.clone().into_any_element(),
            });

        // Last element painted: lets the self-test time render..paint.
        let entity = cx.entity();
        let paint_probe = canvas(
            |_, _, _| {},
            move |_, _, _, cx| {
                entity.update(cx, |this, _| {
                    if let Some(test) = this.selftest.as_mut() {
                        test.record_paint();
                    }
                })
            },
        )
        .absolute()
        .size_0();

        v_flex()
            .size_full()
            .bg(rgb(0x000000))
            .text_color(foreground)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p_2()
                    .gap_2()
                    .child(sidebar)
                    .child(content),
            )
            .child(self.player_bar.clone())
            .child(paint_probe)
    }
}

fn main() {
    let selftest = std::env::var_os("RUSTIFY_SELFTEST").is_some();
    let log_http = std::env::var_os("RUSTIFY_HTTP_LOG").is_some();
    let reqwest =
        reqwest_client::ReqwestClient::user_agent("Rustify-spike/0.1").expect("http client");
    let (http_client, http_stats) = http::CountingHttpClient::new(Arc::new(reqwest), log_http);

    // `RUSTIFY_HTTP_PROBE=1`: time the cover downloads without a window.
    if std::env::var_os("RUSTIFY_HTTP_PROBE").is_some() {
        http::probe(&http_client);
        // Same downloads, but polled by GPUI's background executor the way
        // `img()` loads them (headless app, no window).
        let client: Arc<dyn gpui::http_client::HttpClient> = Arc::new(http_client);
        gpui_platform::headless().run(move |cx: &mut App| {
            let task = cx.background_executor().spawn(http::probe_async(client));
            cx.spawn(async move |cx| {
                task.await;
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        return;
    }

    gpui_platform::application()
        .with_assets(assets::AppAssets)
        .with_http_client(Arc::new(http_client))
        .run(move |cx: &mut App| {
            // Must run before any gpui-component element is built. It installs
            // the theme in Light mode, so switch to Dark afterwards.
            gpui_component::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);

            let playback = playback::init(cx);

            if selftest {
                // The test advances one step per frame. macOS stops sending
                // frames to a window that cannot be seen (locked screen,
                // other Space), so quit on a wall-clock limit as well.
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(45))
                        .await;
                    eprintln!("SELFTEST: watchdog fired after 45s (window not drawing?), quitting");
                    cx.update(|cx| cx.quit());
                })
                .detach();
            }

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
                let home = cx.new(|_| HomeView::new());
                let tracks = cx.new(|cx| TrackListView::new(window, cx));
                let player_bar = cx.new(|cx| PlayerBar::new(window, cx));
                let selftest = selftest.then(|| {
                    SelfTest::new(Handles {
                        home: home.clone(),
                        tracks: tracks.clone(),
                        player: player_bar.clone(),
                        playback: playback.clone(),
                        http: http_stats.clone(),
                    })
                });
                let view = cx.new(|_| RustifyApp {
                    route: Route::Home,
                    home,
                    tracks,
                    player_bar,
                    selftest,
                });
                // gpui-component overlays (dialogs, popovers, tooltips) need the
                // window's root view to be a `Root` wrapping the app view.
                cx.new(|cx| Root::new(view, window, cx))
            })
            .expect("failed to open window");

            cx.activate(true);
            eprintln!("rustify-app: window opened");
        });
}
