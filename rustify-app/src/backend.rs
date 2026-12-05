//! Process-wide backend setup: config, core session and the Web API client.
//!
//! This mirrors the startup of the druid app (`rustify-gui/src/main.rs`), minus
//! druid. The druid app may be running from the very same config file, so the
//! rules here are strict:
//!
//! * The config is loaded once and then only READ. The GPUI app never calls
//!   `Config::save` with its own copy: a copy loaded at startup would
//!   overwrite whatever the other app saved in the meantime (a rotated token,
//!   changed settings, a log-in).
//! * The one exception is a refreshed Web API token (see [`persist_token`]),
//!   which is written into a freshly re-loaded config, changing only
//!   `webapi_token`.
//! * Nothing here opens a second Spotify session. `SessionService` connects
//!   lazily, and only the Web API's pathfinder fallback and playback ask it to.
//!
//! Tokens, the client id and config values are never logged.

use std::{sync::Arc, thread};

use gpui::{App, Global};
use rustify_core::{oauth::WebApiToken, session::SessionService};
use rustify_model::config::Config;
use rustify_services::webapi::WebApi;

/// What the UI needs to know about the backend. Available as a gpui global:
/// `cx.global::<Backend>()`. The Web API itself is `WebApi::global()`.
pub struct Backend {
    /// The config as it was when the app started. Read-only.
    pub config: Arc<Config>,
    /// The core session. Cheap to clone; connects on first use.
    #[allow(dead_code)] // for the playback code, which is not wired yet
    pub session: SessionService,
}

impl Global for Backend {}

impl Backend {
    /// True when the config holds Spotify credentials plus a Web API token,
    /// i.e. when the druid app has logged in at least once.
    pub fn is_signed_in(&self) -> bool {
        self.config.has_credentials() && self.config.webapi_token_value().is_some()
    }

    /// Short name for the account, for the profile button.
    pub fn username(&self) -> Option<&str> {
        self.config.username()
    }
}

/// Loads the config, builds the session and the global `WebApi`, and installs
/// the [`Backend`] global. Call once, before any window opens.
pub fn init(cx: &mut App) {
    let config = Config::load().unwrap_or_default();

    WebApi::new(
        Config::proxy().as_deref(),
        Config::cache_dir(),
        config.paginated_limit,
    )
    .install_as_global();

    // `session()` panics without credentials, so only configure it when there
    // are some. No connection is opened here.
    let session = if config.has_credentials() {
        SessionService::with_config(config.session())
    } else {
        SessionService::empty()
    };
    let webapi = WebApi::global();
    // Lets the Web API authenticate `api-partner` (pathfinder) calls.
    webapi.set_session(session.clone());
    // An expired access token is fine: `WebApi` refreshes it on first use.
    webapi.set_webapi_credentials(
        config.webapi_client_id_value().map(String::from),
        config.webapi_token_value().cloned(),
    );
    webapi.set_token_listener(on_token_event);

    cx.set_global(Backend {
        config: Arc::new(config),
        session,
    });
}

/// Called by `WebApi` on whatever thread refreshed the token, WHILE it holds
/// its token lock: nothing in here may call back into `WebApi` on this stack
/// (the mutex is not reentrant), so disk work is inline and anything touching
/// `WebApi` is handed to another thread.
fn on_token_event(token: Option<WebApiToken>) {
    match token {
        Some(token) => persist_token(token),
        None => {
            // Spotify rejected the refresh token (`invalid_grant`). The likeliest
            // cause is that the druid app rotated it first, so do NOT write
            // `None` to disk (that would log the druid app out). Re-read what
            // the druid app saved and use that, from another thread because
            // `WebApi` is mid-call on this one.
            log::warn!("web api token was rejected; re-reading it from the config");
            thread::spawn(|| {
                let Some(config) = Config::load() else { return };
                WebApi::global().set_webapi_credentials(
                    config.webapi_client_id_value().map(String::from),
                    config.webapi_token_value().cloned(),
                );
            });
        }
    }
}

/// Stores a refreshed token in the config file without touching anything else.
///
/// A refresh response may carry a NEW refresh token (`WebApiToken::from_response`
/// in rustify-core/src/oauth.rs keeps it whenever one comes back), which can
/// make the previous one useless. Holding it only in memory would then log the
/// druid app out the next time it refreshes. So: re-load the file, replace only
/// `webapi_token`, save. Never save the startup copy.
fn persist_token(token: WebApiToken) {
    match Config::load() {
        Some(mut config) => {
            config.store_webapi_token(token);
            config.save();
        }
        None => log::warn!("config file is gone; not saving the refreshed web api token"),
    }
}
