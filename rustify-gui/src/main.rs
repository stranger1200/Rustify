#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(clippy::new_without_default, clippy::type_complexity)]

mod cmd;
mod controller;
mod data;
mod delegate;
mod ui;
mod webplayer;
mod widget;

use druid::{AppLauncher, Target};
use env_logger::{Builder, Env};
use webapi::WebApi;

use rustify_core::cache::Cache;
// The Web API error lives in the model; `crate::error::Error` still resolves.
use rustify_model::error;
// The Web API client lives in rustify-services; `crate::webapi` paths still
// resolve.
use rustify_services::webapi;

use crate::{
    data::{AppState, Config},
    delegate::Delegate,
};

const ENV_LOG: &str = "RUSTIFY_LOG";
const ENV_LOG_STYLE: &str = "RUSTIFY_LOG_STYLE";

fn main() {
    // Setup logging from the env variables, with defaults.
    Builder::from_env(
        Env::new()
            .filter_or(ENV_LOG, "info")
            .write_style(ENV_LOG_STYLE),
    )
    .init();

    // Run as the web player helper process instead of the app. Its stdout is
    // the protocol channel, so nothing else may run here (logging goes to stderr).
    if std::env::args().any(|arg| arg == webplayer::protocol::HELPER_FLAG) {
        if let Err(err) = webplayer::helper::run() {
            log::error!("web player: {err}");
            std::process::exit(1);
        }
        std::process::exit(0);
    }

    // Load configuration
    let config = Config::load().unwrap_or_default();

    let paginated_limit = config.paginated_limit;
    let mut state = AppState::default_with_config(config.clone());

    if let Some(cache_dir) = Config::cache_dir() {
        match Cache::new(cache_dir) {
            Ok(cache) => {
                state.preferences.cache = Some(cache);
            }
            Err(err) => {
                log::error!("Failed to create cache: {err}");
            }
        }
    }

    WebApi::new(
        Config::proxy().as_deref(),
        Config::cache_dir(),
        paginated_limit,
    )
    .install_as_global();

    // Share the core session so the WebApi can authenticate `api-partner`
    // (pathfinder GraphQL) calls with first-party tokens.
    WebApi::global().set_session(state.session.clone());

    // An expired access token is fine here; `WebApi` refreshes it on first use.
    WebApi::global().set_webapi_credentials(
        state.config.webapi_client_id_value().map(String::from),
        state.config.webapi_token_value().cloned(),
    );

    let delegate;
    let launcher;
    // Nearly every view needs the Web API, so log in again without a token.
    if state.config.has_credentials() && state.config.webapi_token_value().is_some() {
        let window = ui::main_window(&state.config);
        delegate = Delegate::with_main(window.id);
        launcher = AppLauncher::with_window(window).configure_env(ui::theme::setup);

        // Load user's local tracks for the WebApi.
        WebApi::global().load_local_tracks(state.config.username().unwrap());
    } else {
        // No configured credentials, open the account setup.
        let window = ui::account_setup_window();
        delegate = Delegate::with_preferences(window.id);
        launcher = AppLauncher::with_window(window).configure_env(ui::theme::setup);
    };
    let event_sink = launcher.get_external_handle();
    WebApi::global().set_token_listener(move |token| {
        let _ = event_sink.submit_command(cmd::STORE_WEBAPI_TOKEN, token, Target::Global);
    });

    launcher
        .delegate(delegate)
        .launch(state)
        .expect("Application launch");
}
