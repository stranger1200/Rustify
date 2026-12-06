//! Messages between Rustify and its web player helper process.
//!
//! The helper (`rustify --web-player`) hosts Spotify's Web Playback SDK in an
//! invisible embedded web view. The SDK registers a Spotify Connect device
//! whose audio is decrypted by the web engine's DRM, which works for accounts
//! that Spotify no longer gives audio keys to.
//!
//! Transport: one JSON object per line. Rustify writes [`ToHelper`] to the
//! helper's stdin; the helper writes [`FromHelper`] to its stdout. The helper
//! logs to stderr, which Rustify passes through.

use serde::{Deserialize, Serialize};

/// Command-line flag that starts the `rustify` binary as the helper.
pub const HELPER_FLAG: &str = "--web-player";

/// Name of the Spotify Connect device the helper registers.
#[cfg_attr(not(feature = "web-player"), allow(dead_code))]
pub const DEVICE_NAME: &str = "Rustify";

/// Rustify -> helper.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToHelper {
    /// A Web API access token with the `streaming` scope. Sent once at start
    /// and again in reply to every [`FromHelper::NeedToken`].
    Token {
        access_token: String,
    },
    Pause,
    Resume,
    /// Skip to the next track in the device's own queue, which at the end of
    /// what Rustify loaded is Spotify's autoplay (when the account has it on).
    NextTrack,
    Seek {
        position_ms: u64,
    },
    /// Volume in the 0.0..=1.0 range.
    Volume {
        volume: f64,
    },
    /// Disconnect the SDK player and exit.
    Shutdown,
}

/// Helper -> Rustify.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromHelper {
    /// The SDK wants a (fresh) token; reply with [`ToHelper::Token`].
    NeedToken,
    /// The Connect device is online. The id changes on every reconnect, so
    /// always target the latest one.
    Ready { device_id: String },
    /// The Connect device went offline.
    NotReady { device_id: String },
    /// Playback state. Sent on every SDK state change and about once a second
    /// while playing.
    State(PlayerState),
    /// SDK or helper error. `kind` is the SDK error name
    /// (`initialization_error`, `authentication_error`, `account_error`,
    /// `playback_error`) or `helper` for problems in the helper itself.
    Error { kind: String, message: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlayerState {
    /// URI of the current track, e.g. `spotify:track:...`; `None` when the
    /// device has no playback state: idle, or another Spotify client is
    /// playing elsewhere (the SDK reports no state then). After something
    /// that was playing the helper keeps asking the SDK for about 5 s, so
    /// such a state repeats every second until the device recovers or it
    /// gives up; otherwise it is sent once and polling stops until the SDK
    /// reports again. A paused device is polled every 5 s.
    pub track_uri: Option<String>,
    /// URI the track was requested as. Spotify can relink a track to another
    /// URI for the user's market; this keeps the requested one when known.
    pub linked_from_uri: Option<String>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub paused: bool,
}

/// Encode one message as a protocol line (without the trailing newline).
pub fn encode<T: Serialize>(msg: &T) -> String {
    serde_json::to_string(msg).expect("protocol messages always serialize")
}

/// Decode one protocol line.
pub fn decode<'a, T: Deserialize<'a>>(line: &'a str) -> Result<T, serde_json::Error> {
    serde_json::from_str(line.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let msgs = vec![
            FromHelper::NeedToken,
            FromHelper::Ready {
                device_id: "abc".into(),
            },
            FromHelper::State(PlayerState {
                track_uri: Some("spotify:track:1".into()),
                linked_from_uri: None,
                position_ms: 1500,
                duration_ms: 200_000,
                paused: false,
            }),
        ];
        for msg in msgs {
            assert_eq!(decode::<FromHelper>(&encode(&msg)).unwrap(), msg);
        }
        assert_eq!(
            encode(&ToHelper::Seek { position_ms: 42 }),
            r#"{"type":"seek","position_ms":42}"#
        );
        assert_eq!(encode(&ToHelper::Pause), r#"{"type":"pause"}"#);
        assert_eq!(encode(&ToHelper::NextTrack), r#"{"type":"next_track"}"#);
    }

    #[test]
    fn state_is_flattened_with_type_tag() {
        let line = r#"{"type":"state","track_uri":null,"linked_from_uri":null,"position_ms":0,"duration_ms":0,"paused":true}"#;
        assert!(matches!(
            decode::<FromHelper>(line).unwrap(),
            FromHelper::State(PlayerState { paused: true, .. })
        ));
    }
}
