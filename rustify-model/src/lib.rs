//! Rustify's data model: tracks, albums, artists, playlists, shows, search
//! results, track credits, the persisted `Config` and the Web API `Error`,
//! shared by the druid UI (rustify-gui) and the GPUI UI (rustify-app).
//!
//! Nothing here depends on a UI toolkit. The `druid` feature adds druid's
//! `Data` and `Lens` impls, which rustify-gui needs.

pub mod album;
pub mod artist;
pub mod config;
pub mod credits;
pub mod error;
pub mod home;
pub mod nav;
pub mod playlist;
pub mod recommend;
pub mod search;
pub mod show;
pub mod slider_scroll_scale;
pub mod spotify_url;
pub mod track;
pub mod user;
pub mod utils;

pub use crate::{
    album::{Album, AlbumLink, AlbumType, Copyright, CopyrightType, DatePrecision},
    artist::{Artist, ArtistAlbums, ArtistInfo, ArtistLink, ArtistOverview, ArtistStats},
    config::{
        AudioQuality, Config, PlaybackEngine, QueueBehavior, SortCriteria, SortOrder, Theme,
        WindowSize,
    },
    credits::{CreditArtist, RoleCredit, TrackCredits},
    error::Error,
    home::MixedView,
    nav::{Nav, Route},
    playlist::{Playlist, PlaylistAddTrack, PlaylistLink, PlaylistRemoveTrack, PlaylistTracks},
    recommend::{
        Range, Recommendations, RecommendationsKnobs, RecommendationsParams,
        RecommendationsRequest, RecommendationsSeed, RecommendationsSeedType, Toggled,
    },
    search::{SearchResults, SearchTopic},
    show::{Episode, EpisodeId, LastEpisode, ResumePoint, Show, ShowEpisodes, ShowLink},
    slider_scroll_scale::SliderScrollScale,
    spotify_url::SpotifyUrl,
    track::{AudioAnalysis, AudioSegment, TimeInterval, Track, TrackId, TrackLines},
    user::{PublicUser, UserProfile},
    utils::{Cached, Float64, Image, Page},
};
