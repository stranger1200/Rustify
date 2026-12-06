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
//!   `webapi_token`. `Config::save` replaces the file atomically, so the druid
//!   app never reads a half-written one.
//! * Nothing here opens a second Spotify session. `SessionService` connects
//!   lazily, and only the Web API's pathfinder fallback and playback ask it to.
//!
//! Tokens, the client id and config values are never logged.

use std::{
    sync::{Arc, Mutex, PoisonError},
    thread,
};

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

/// The Web API token this process last handed to `WebApi` (the one from the
/// config at startup, or a refreshed one). When Spotify rejects the token this
/// is the rejected one, which tells a genuinely newer token on disk from the
/// same dead one.
static ACTIVE_TOKEN: Mutex<Option<WebApiToken>> = Mutex::new(None);

fn set_active_token(token: Option<WebApiToken>) {
    *ACTIVE_TOKEN.lock().unwrap_or_else(PoisonError::into_inner) = token;
}

/// Whether `saved` is a different token from `active` (compared by value, never
/// logged). Mirrors `newer_saved_webapi_token` in rustify-gui/src/delegate.rs.
fn is_different_token(active: Option<&WebApiToken>, saved: &WebApiToken) -> bool {
    active.is_none_or(|active| {
        active.refresh_token != saved.refresh_token || active.access_token != saved.access_token
    })
}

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
    // Lets the Web API authenticate `api-partner` (pathfinder) calls. Without
    // credentials there is nothing to authenticate with, and an empty session
    // would panic in Login5; leaving it unset makes those calls fail with an
    // error instead.
    if config.has_credentials() {
        webapi.set_session(session.clone());
    }
    set_active_token(config.webapi_token_value().cloned());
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
        Some(token) => {
            set_active_token(Some(token.clone()));
            persist_token(token);
        }
        None => {
            // Spotify rejected the refresh token (`invalid_grant`). The likeliest
            // cause is that the druid app rotated it first, so do NOT write
            // `None` to disk (that would log the druid app out). Re-read what
            // the druid app saved and use it, from another thread because
            // `WebApi` is mid-call on this one. Only a token that differs from
            // the rejected one is worth trying: the same one would be rejected
            // again, and every call would hit Spotify's token endpoint for
            // nothing.
            log::warn!("web api token was rejected; looking for a newer one in the config");
            thread::spawn(|| {
                let Some(config) = Config::load() else { return };
                let Some(saved) = config.webapi_token_value() else {
                    return;
                };
                let rejected = ACTIVE_TOKEN
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                if !is_different_token(rejected.as_ref(), saved) {
                    log::warn!(
                        "the config holds the same rejected web api token; sign in again \
                         with the Rustify (druid) app"
                    );
                    return;
                }
                set_active_token(Some(saved.clone()));
                WebApi::global().set_webapi_credentials(
                    config.webapi_client_id_value().map(String::from),
                    Some(saved.clone()),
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
            if let Err(err) = config.try_save() {
                log::error!("could not save the refreshed web api token: {err}");
            }
        }
        None => log::warn!("config file is gone; not saving the refreshed web api token"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(access: &str, refresh: Option<&str>) -> WebApiToken {
        WebApiToken {
            access_token: access.into(),
            refresh_token: refresh.map(String::from),
            expires_at: 0,
        }
    }

    #[test]
    fn the_rejected_token_itself_is_not_restored() {
        let rejected = token("a", Some("r"));
        assert!(!is_different_token(Some(&rejected), &token("a", Some("r"))));
    }

    #[test]
    fn a_rotated_token_is_restored() {
        let rejected = token("a", Some("r"));
        assert!(is_different_token(Some(&rejected), &token("a", Some("r2"))));
        assert!(is_different_token(Some(&rejected), &token("a2", Some("r"))));
        assert!(is_different_token(Some(&rejected), &token("a", None)));
    }

    #[test]
    fn any_saved_token_is_new_when_none_was_active() {
        assert!(is_different_token(None, &token("a", None)));
    }
}
