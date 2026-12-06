//! Rustify's GPUI front end.
//!
//! Startup order matters (see `backend.rs`): logging, then the web player
//! helper check, then config/session/Web API, then the window.
//!
//! Module map: `backend` (config, session, Web API), `loader` (data cache; all
//! page data goes through it), `images` (cover art), `nav` (routes, history),
//! `theme` (colours, sizes), `app` (root layout), `views/` (one file per page
//! or panel; `views/mod.rs` explains how to add a page).

mod app;
mod assets;
mod backend;
mod images;
mod loader;
mod nav;
mod playback;
mod theme;
mod views;

use env_logger::{Builder, Env};
use gpui::{
    App, AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px, size,
};
use gpui_component::{Root, Theme, ThemeMode};
use rustify_services::webplayer;

use crate::{app::RustifyApp, loader::Loader, nav::Nav};

const ENV_LOG: &str = "RUSTIFY_LOG";
const ENV_LOG_STYLE: &str = "RUSTIFY_LOG_STYLE";

fn main() {
    Builder::from_env(
        Env::new()
            .filter_or(ENV_LOG, "info")
            .write_style(ENV_LOG_STYLE),
    )
    .init();

    // Run as the web player helper process instead of the app. Its stdout is
    // the protocol channel, so nothing else may run before this.
    webplayer::helper::run_if_requested();

    gpui_platform::application()
        .with_assets(assets::AppAssets)
        .run(|cx: &mut App| {
            // Must run before any gpui-component element is built. It installs
            // the theme in Light mode, so switch to Dark afterwards.
            gpui_component::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);

            backend::init(cx);
            Loader::init(cx);
            Nav::init(cx);
            playback::init(cx);

            let options = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Rustify".into()),
                    // The top bar draws under the traffic lights.
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(20.), px(19.))),
                }),
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1280.), px(800.)),
                    cx,
                ))),
                window_min_size: Some(size(px(900.), px(560.))),
                ..Default::default()
            };

            cx.open_window(options, |window, cx| {
                let view = cx.new(|cx| RustifyApp::new(window, cx));
                // gpui-component overlays (dialogs, popovers, tooltips) need the
                // window's root view to be a `Root` wrapping the app view.
                cx.new(|cx| Root::new(view, window, cx))
            })
            .expect("failed to open window");

            cx.activate(true);
            log::info!("window opened");
        });
}
