use std::{
    env::{self, VarError},
    fs::{self, File, OpenOptions},
    io::{self, BufReader, BufWriter, Write as _},
    path::{Path, PathBuf},
    time::Duration,
};

#[cfg(target_family = "unix")]
use std::os::unix::fs::OpenOptionsExt;

use platform_dirs::AppDirs;
use rustify_core::{
    cache::mkdir_if_not_exists, connection::Credentials, oauth::WebApiToken,
    player::PlaybackConfig, session::SessionConfig,
};
use serde::{Deserialize, Serialize};

use crate::{LastEpisode, Nav, SliderScrollScale, TrackId};

const APP_NAME: &str = "Rustify";
const CONFIG_FILENAME: &str = "config.json";
const PROXY_ENV_VAR: &str = "SOCKS_PROXY";

/// Serializes `value` to `dir/filename` through a temporary file in the same
/// directory (same file system, so the rename is atomic) that is private to the
/// owner on unix, like the config always was. A temp file left by a failed
/// write is removed.
fn write_json_atomically(value: &impl Serialize, dir: &Path, filename: &str) -> io::Result<()> {
    let path = dir.join(filename);
    // The process id keeps two Rustify processes from sharing a temp file.
    let tmp = dir.join(format!("{filename}.{}.tmp", std::process::id()));

    let write = || -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(target_family = "unix")]
        options.mode(0o600);

        let mut writer = BufWriter::new(options.open(&tmp)?);
        serde_json::to_writer_pretty(&mut writer, value)?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        drop(writer);
        fs::rename(&tmp, &path)
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
#[serde(default)]
pub struct Config {
    #[cfg_attr(feature = "druid", data(ignore))]
    credentials: Option<Credentials>,
    pub audio_quality: AudioQuality,
    pub playback_engine: PlaybackEngine,
    pub theme: Theme,
    pub volume: f64,
    pub last_route: Option<Nav>,
    pub last_track: Option<TrackId>,
    pub last_episode: Option<LastEpisode>,
    pub last_position: Duration,
    pub queue_behavior: QueueBehavior,
    pub show_track_cover: bool,
    pub window_size: WindowSize,
    pub slider_scroll_scale: SliderScrollScale,
    pub sort_order: SortOrder,
    pub sort_criteria: SortCriteria,
    pub paginated_limit: usize,
    pub seek_duration: usize,
    pub lastfm_session_key: Option<String>,
    pub lastfm_api_key: Option<String>,
    pub lastfm_api_secret: Option<String>,
    pub lastfm_enable: bool,
    /// User-provided Spotify Developer Client ID for Web API calls.
    /// Register one at https://developer.spotify.com/dashboard
    pub webapi_client_id: Option<String>,
    /// Cached Web API OAuth token (access + refresh + expiry).
    #[cfg_attr(feature = "druid", data(ignore))]
    webapi_token: Option<WebApiToken>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            credentials: Default::default(),
            audio_quality: Default::default(),
            playback_engine: Default::default(),
            theme: Default::default(),
            volume: 1.0,
            last_route: Default::default(),
            last_track: Default::default(),
            last_episode: Default::default(),
            last_position: Default::default(),
            queue_behavior: Default::default(),
            show_track_cover: Default::default(),
            window_size: WindowSize::DEFAULT,
            slider_scroll_scale: Default::default(),
            sort_order: Default::default(),
            sort_criteria: Default::default(),
            paginated_limit: 500,
            seek_duration: 10,
            lastfm_session_key: None,
            lastfm_api_key: None,
            lastfm_api_secret: None,
            lastfm_enable: false,
            webapi_client_id: None,
            webapi_token: None,
        }
    }
}

impl Config {
    fn app_dirs() -> Option<AppDirs> {
        const USE_XDG_ON_MACOS: bool = false;

        AppDirs::new(Some(APP_NAME), USE_XDG_ON_MACOS)
    }

    pub fn spotify_local_files_file(username: &str) -> Option<PathBuf> {
        AppDirs::new(Some("spotify"), false).map(|dir| {
            let path = format!("Users/{username}-user/local-files.bnk");
            dir.config_dir.join(path)
        })
    }

    pub fn cache_dir() -> Option<PathBuf> {
        Self::app_dirs().map(|dirs| dirs.cache_dir)
    }

    pub fn config_dir() -> Option<PathBuf> {
        Self::app_dirs().map(|dirs| dirs.config_dir)
    }

    fn config_path() -> Option<PathBuf> {
        Self::config_dir().map(|dir| dir.join(CONFIG_FILENAME))
    }

    pub fn load() -> Option<Config> {
        let path = Self::config_path().expect("Failed to get config path");
        if let Ok(file) = File::open(&path) {
            log::info!("loading config: {:?}", path);
            let reader = BufReader::new(file);
            Some(serde_json::from_reader(reader).expect("Failed to read config"))
        } else {
            None
        }
    }

    /// Writes the config file, panicking when that fails. See [`Config::try_save`].
    pub fn save(&self) {
        self.try_save().expect("Failed to save config");
    }

    /// Writes the config file. The file is replaced atomically (written next to
    /// it, then renamed over it), so another process sharing it (the druid and
    /// the GPUI app) never reads a half-written file.
    pub fn try_save(&self) -> io::Result<()> {
        let dir = Self::config_dir()
            .ok_or_else(|| io::Error::other("failed to get the config directory"))?;
        mkdir_if_not_exists(&dir)?;
        write_json_atomically(self, &dir, CONFIG_FILENAME)?;
        log::info!("saved config: {:?}", dir.join(CONFIG_FILENAME));
        Ok(())
    }

    pub fn has_credentials(&self) -> bool {
        self.credentials.is_some()
    }

    pub fn store_credentials(&mut self, credentials: Credentials) {
        self.credentials = Some(credentials);
    }

    pub fn clear_credentials(&mut self) {
        self.credentials = Default::default();
    }

    pub fn username(&self) -> Option<&str> {
        self.credentials
            .as_ref()
            .and_then(|c| c.username.as_deref())
    }

    pub fn session(&self) -> SessionConfig {
        SessionConfig {
            login_creds: self.credentials.clone().expect("Missing credentials"),
            proxy_url: Config::proxy(),
        }
    }

    pub fn webapi_client_id_value(&self) -> Option<&str> {
        self.webapi_client_id.as_deref().filter(|s| !s.is_empty())
    }

    pub fn webapi_token_value(&self) -> Option<&WebApiToken> {
        self.webapi_token.as_ref()
    }

    pub fn store_webapi_token(&mut self, token: WebApiToken) {
        self.webapi_token = Some(token);
    }

    pub fn clear_webapi_token(&mut self) {
        self.webapi_token = None;
    }

    pub fn playback(&self) -> PlaybackConfig {
        PlaybackConfig {
            bitrate: self.audio_quality.as_bitrate(),
            ..PlaybackConfig::default()
        }
    }

    pub fn proxy() -> Option<String> {
        env::var(PROXY_ENV_VAR).map_or_else(
            |err| match err {
                VarError::NotPresent => None,
                VarError::NotUnicode(_) => {
                    log::error!("proxy URL is not a valid unicode");
                    None
                }
            },
            Some,
        )
    }
}

/// Size of the main window, in logical pixels.
///
/// Serializes exactly like `druid::Size` (`{"width": .., "height": ..}`),
/// which is what config files written before this type existed contain.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data))]
pub struct WindowSize {
    pub width: f64,
    pub height: f64,
}

impl WindowSize {
    /// 80 x 100 grid units of 8 px (rustify-gui's `ui::theme::grid`).
    pub const DEFAULT: Self = Self {
        width: 640.0,
        height: 800.0,
    };
}

impl Default for WindowSize {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[cfg(feature = "druid")]
impl From<WindowSize> for druid::Size {
    fn from(size: WindowSize) -> Self {
        druid::Size::new(size.width, size.height)
    }
}

#[cfg(feature = "druid")]
impl From<druid::Size> for WindowSize {
    fn from(size: druid::Size) -> Self {
        Self {
            width: size.width,
            height: size.height,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "druid", derive(druid::Data))]
pub enum AudioQuality {
    Low,
    Normal,
    #[default]
    High,
}

impl AudioQuality {
    fn as_bitrate(self) -> usize {
        match self {
            AudioQuality::Low => 96,
            AudioQuality::Normal => 160,
            AudioQuality::High => 320,
        }
    }
}

/// How audio is played.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data))]
pub enum PlaybackEngine {
    /// Spotify's Web Playback SDK in a hidden web view (see rustify-gui's
    /// `webplayer`).
    /// Works for accounts that Spotify no longer gives audio keys to.
    WebPlayer,
    /// The built-in librespot-style player. Needs audio keys from Spotify,
    /// which many accounts no longer get, but plays local files and offers
    /// the audio quality setting.
    BuiltIn,
}

impl PlaybackEngine {
    /// Whether this platform can run the web player. The `web-player`
    /// feature is this crate's, turned on by rustify-gui's feature of the
    /// same name.
    pub const WEB_PLAYER_SUPPORTED: bool = cfg!(all(
        feature = "web-player",
        any(target_os = "macos", target_os = "windows")
    ));
}

impl Default for PlaybackEngine {
    fn default() -> Self {
        if Self::WEB_PLAYER_SUPPORTED {
            Self::WebPlayer
        } else {
            Self::BuiltIn
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "druid", derive(druid::Data))]
pub enum Theme {
    #[default]
    Light,
    Dark,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "druid", derive(druid::Data))]
pub enum SortOrder {
    #[default]
    Ascending,
    Descending,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "druid", derive(druid::Data))]
pub enum SortCriteria {
    Title,
    Artist,
    Album,
    Duration,
    #[default]
    DateAdded,
}

#[derive(Default, Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data))]
pub enum QueueBehavior {
    #[default]
    Sequential,
    Random,
    LoopTrack,
    LoopAll,
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    /// The shape of a real `config.json`, with every string replaced by "x"
    /// (or a public ID where an ID is required) and every number by 0.
    const FIXTURE: &str = include_str!("testdata/saved_config.json");

    /// Fails if a field of `saved` was ignored or read differently, which
    /// `#[serde(default)]` would otherwise hide by using the default.
    fn assert_every_field_kept(saved: &Value, config: &Config) {
        let reserialized = serde_json::to_value(config).unwrap();
        for (key, value) in saved.as_object().unwrap() {
            assert_eq!(
                reserialized.get(key),
                Some(value),
                "config field `{key}` did not round-trip"
            );
        }
    }

    #[test]
    fn existing_config_file_loads() {
        let saved: Value = serde_json::from_str(FIXTURE).unwrap();
        let config: Config = serde_json::from_value(saved.clone()).unwrap();
        assert_every_field_kept(&saved, &config);
        assert!(config.has_credentials());
        assert_eq!(config.webapi_client_id.as_deref(), Some("x"));
        assert!(config.webapi_token_value().is_some());
        assert_eq!(
            config.window_size,
            WindowSize {
                width: 0.0,
                height: 0.0
            }
        );
    }

    #[test]
    fn config_with_every_optional_field_set_loads() {
        let saved = json!({
            "credentials": { "username": "x", "auth_data": "x", "auth_type": 1 },
            "audio_quality": "Normal",
            "playback_engine": "BuiltIn",
            "theme": "Dark",
            "volume": 0.5,
            "last_route": {
                "AlbumDetail": [
                    { "id": "x", "name": "x", "images": [{ "url": "x", "width": 64, "height": null }] },
                    "4uLU6hMCjMI75M1A2tKUQC"
                ]
            },
            "last_track": "4uLU6hMCjMI75M1A2tKUQC",
            "last_episode": {
                "id": "4uLU6hMCjMI75M1A2tKUQC",
                "name": "x",
                "show": { "id": "x", "name": "x" },
                "images": [],
                "duration": { "secs": 61, "nanos": 0 }
            },
            "last_position": { "secs": 12, "nanos": 500 },
            "queue_behavior": "LoopAll",
            "show_track_cover": true,
            "window_size": { "width": 1024.5, "height": 768.0 },
            "slider_scroll_scale": { "scale": 2.0, "y": 3.0, "x": 1.0 },
            "sort_order": "Descending",
            "sort_criteria": "Title",
            "paginated_limit": 100,
            "seek_duration": 15,
            "lastfm_session_key": "x",
            "lastfm_api_key": "x",
            "lastfm_api_secret": "x",
            "lastfm_enable": true,
            "webapi_client_id": "x",
            "webapi_token": { "access_token": "x", "refresh_token": null, "expires_at": 1 }
        });
        let config: Config = serde_json::from_value(saved.clone()).unwrap();
        assert_every_field_kept(&saved, &config);
        assert_eq!(
            config.window_size,
            WindowSize {
                width: 1024.5,
                height: 768.0
            }
        );
    }

    #[test]
    fn default_config_round_trips() {
        let saved = serde_json::to_value(Config::default()).unwrap();
        let config: Config = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(serde_json::to_value(config).unwrap(), saved);
    }

    #[cfg(feature = "druid")]
    #[test]
    fn window_size_serializes_like_druid_size() {
        use druid::Size;

        let size = WindowSize {
            width: 640.0,
            height: 800.5,
        };
        let druid_size = Size::new(640.0, 800.5);
        assert_eq!(
            serde_json::to_value(size).unwrap(),
            serde_json::to_value(druid_size).unwrap()
        );
        let read_back: Size = serde_json::from_value(serde_json::to_value(size).unwrap()).unwrap();
        assert_eq!(read_back, druid_size);
    }

    #[test]
    fn atomic_write_replaces_the_file_and_leaves_no_temp_file() {
        let dir = env::temp_dir().join(format!("rustify-config-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        write_json_atomically(&json!({"a": 1}), &dir, "c.json").unwrap();
        write_json_atomically(&json!({"a": 2, "b": [true]}), &dir, "c.json").unwrap();

        let read: Value = serde_json::from_slice(&fs::read(dir.join("c.json")).unwrap()).unwrap();
        assert_eq!(read, json!({"a": 2, "b": [true]}));
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["c.json"]);
        #[cfg(target_family = "unix")]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join("c.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn atomic_write_failure_keeps_the_old_file() {
        struct Fails;
        impl Serialize for Fails {
            fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
                Err(serde::ser::Error::custom("nope"))
            }
        }
        let dir = env::temp_dir().join(format!("rustify-config-test-fail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        write_json_atomically(&json!({"a": 1}), &dir, "c.json").unwrap();
        assert!(write_json_atomically(&Fails, &dir, "c.json").is_err());

        let read: Value = serde_json::from_slice(&fs::read(dir.join("c.json")).unwrap()).unwrap();
        assert_eq!(read, json!({"a": 1}));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }
}
