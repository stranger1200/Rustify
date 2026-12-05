use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{AlbumLink, ArtistLink, PlaylistLink, RecommendationsRequest, ShowLink, TrackId};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "druid", derive(druid::Data))]
pub enum Route {
    Home,
    Lyrics,
    SavedTracks,
    SavedAlbums,
    Shows,
    SearchResults,
    ArtistDetail,
    AlbumDetail,
    ShowDetail,
    PlaylistDetail,
    Recommendations,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data))]
pub enum Nav {
    #[default]
    Home,
    Lyrics,
    SavedTracks,
    SavedAlbums,
    Shows,
    SearchResults(Arc<str>),
    AlbumDetail(AlbumLink, Option<TrackId>),
    ArtistDetail(ArtistLink),
    PlaylistDetail(PlaylistLink),
    ShowDetail(ShowLink),
    Recommendations(Arc<RecommendationsRequest>),
}

impl Nav {
    pub fn route(&self) -> Route {
        match self {
            Nav::Home => Route::Home,
            Nav::Lyrics => Route::Lyrics,
            Nav::SavedTracks => Route::SavedTracks,
            Nav::SavedAlbums => Route::SavedAlbums,
            Nav::Shows => Route::Shows,
            Nav::SearchResults(_) => Route::SearchResults,
            Nav::AlbumDetail(_, _) => Route::AlbumDetail,
            Nav::ArtistDetail(_) => Route::ArtistDetail,
            Nav::PlaylistDetail(_) => Route::PlaylistDetail,
            Nav::ShowDetail(_) => Route::ShowDetail,
            Nav::Recommendations(_) => Route::Recommendations,
        }
    }

    pub fn title(&self) -> String {
        match self {
            Nav::Home => "Home".to_string(),
            Nav::Lyrics => "Lyrics".to_string(),
            Nav::SavedTracks => "Saved Tracks".to_string(),
            Nav::SavedAlbums => "Saved Albums".to_string(),
            Nav::Shows => "Podcasts".to_string(),
            Nav::SearchResults(query) => query.to_string(),
            Nav::AlbumDetail(link, _) => link.name.to_string(),
            Nav::ArtistDetail(link) => link.name.to_string(),
            Nav::PlaylistDetail(link) => link.name.to_string(),
            Nav::ShowDetail(link) => link.name.to_string(),
            Nav::Recommendations(_) => "Recommended".to_string(),
        }
    }

    pub fn full_title(&self) -> String {
        match self {
            Nav::Home => "Home".to_string(),
            Nav::Lyrics => "Lyrics".to_string(),
            Nav::SavedTracks => "Saved Tracks".to_string(),
            Nav::SavedAlbums => "Saved Albums".to_string(),
            Nav::Shows => "Saved Shows".to_string(),
            Nav::SearchResults(query) => format!("Search \"{query}\""),
            Nav::AlbumDetail(link, _) => format!("Album \"{}\"", link.name),
            Nav::ArtistDetail(link) => format!("Artist \"{}\"", link.name),
            Nav::PlaylistDetail(link) => format!("Playlist \"{}\"", link.name),
            Nav::ShowDetail(link) => format!("Show \"{}\"", link.name),
            Nav::Recommendations(_) => "Recommended".to_string(),
        }
    }
}
