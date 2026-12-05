use std::sync::OnceLock;

/// Operating System as given by the Rust standard library
pub const OS: &str = std::env::consts::OS;

/// Device ID used for authentication procedures.
/// librespot opts for UUIDv4s instead
pub const DEVICE_ID: &str = "Rustify";

/// Public client ID of Spotify's own desktop ("keymaster") client, the same
/// one librespot uses. It is *not* a developer client ID: Spotify only lets
/// its own client IDs open a playback session (Shannon/Login5/audio keys), so
/// it can't be replaced by the user's developer app.
///
/// If Spotify ever rotates it, set `CLIENT_ID_ENV` instead of rebuilding; see
/// the README section "If playback login breaks" for how to find a new one.
pub const DEFAULT_CLIENT_ID: &str = "65b708073fc0480ea92a077233ca87bd";

/// Environment variable that overrides `DEFAULT_CLIENT_ID`.
pub const CLIENT_ID_ENV: &str = "RUSTIFY_SPOTIFY_CLIENT_ID";

/// Client ID used for the playback session: `CLIENT_ID_ENV` when it is set
/// to a well-formed ID, otherwise `DEFAULT_CLIENT_ID`.
pub fn client_id() -> &'static str {
    static CLIENT_ID: OnceLock<String> = OnceLock::new();
    CLIENT_ID.get_or_init(|| match std::env::var(CLIENT_ID_ENV) {
        Ok(id) if crate::oauth::is_valid_client_id(id.trim()) => {
            log::info!("using playback client ID from {CLIENT_ID_ENV}");
            id.trim().to_string()
        }
        Ok(_) => {
            log::warn!("ignoring {CLIENT_ID_ENV}: expected 32 hexadecimal characters");
            DEFAULT_CLIENT_ID.to_string()
        }
        Err(_) => DEFAULT_CLIENT_ID.to_string(),
    })
}

/// The semantic version of the Spotify desktop client
pub const SPOTIFY_SEMANTIC_VERSION: &str = "1.2.52.442";
