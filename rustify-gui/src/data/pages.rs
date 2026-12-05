//! Loading state of the detail, search and recommendation pages: model
//! types from `rustify_model` wrapped in the GUI's `Promise`.

use std::sync::Arc;

use druid::{Data, Lens};

use crate::data::{
    Album, AlbumLink, Artist, ArtistAlbums, ArtistLink, ArtistOverview, Cached, Playlist,
    PlaylistLink, PlaylistTracks, Promise, Recommendations, RecommendationsKnobs,
    RecommendationsRequest, SearchResults, SearchTopic, Show, ShowEpisodes, ShowLink,
};

#[derive(Clone, Data, Lens)]
pub struct AlbumDetail {
    pub album: Promise<Cached<Arc<Album>>, AlbumLink>,
}

#[derive(Clone, Data, Lens)]
pub struct ArtistDetail {
    pub artist: Promise<Artist, ArtistLink>,
    pub albums: Promise<ArtistAlbums, ArtistLink>,
    pub overview: Promise<Cached<ArtistOverview>, ArtistLink>,
}

#[derive(Clone, Debug, Data, Lens)]
pub struct PlaylistDetail {
    pub playlist: Promise<Playlist, PlaylistLink>,
    pub tracks: Promise<PlaylistTracks, PlaylistLink>,
}

impl PlaylistDetail {
    /// Spotify leaves the track total out of `v1/playlists/{id}` for
    /// playlists the user doesn't own, so take it from the track load: the
    /// total pathfinder reported, or else the number of tracks loaded.
    /// Call after either half of the detail has loaded.
    pub fn fill_missing_track_count(&mut self) {
        if let (Promise::Resolved { val: playlist, .. }, Promise::Resolved { val: tracks, .. }) =
            (&mut self.playlist, &self.tracks)
        {
            if playlist.track_count.is_none() && playlist.id == tracks.id {
                playlist.track_count = Some(tracks.total.unwrap_or(tracks.tracks.len()));
            }
        }
    }
}

#[derive(Clone, Data, Lens)]
pub struct ShowDetail {
    pub show: Promise<Arc<Show>, ShowLink>,
    pub episodes: Promise<ShowEpisodes, ShowLink>,
}

#[derive(Clone, Data, Lens)]
pub struct Search {
    pub input: String,
    pub topic: Option<SearchTopic>,
    pub results: Promise<SearchResults, (Arc<str>, Option<SearchTopic>)>,
}

#[derive(Clone, Data, Lens)]
pub struct Recommend {
    pub knobs: Arc<RecommendationsKnobs>,
    pub results: Promise<Recommendations, Arc<RecommendationsRequest>>,
}

#[cfg(test)]
mod tests {
    use druid::im::Vector;
    use serde_json::json;

    use super::*;
    use crate::data::Track;

    fn playlist(track_count: Option<usize>) -> Playlist {
        let playlist: Playlist = serde_json::from_value(json!({
            "id": "p1",
            "name": "Setlist",
            "description": "",
            "owner": { "id": "someone", "display_name": "Someone" },
            "collaborative": false,
            "public": true,
        }))
        .unwrap();
        Playlist {
            track_count,
            ..playlist
        }
    }

    fn track(id: &str) -> Arc<Track> {
        Arc::new(
            serde_json::from_value(json!({
                "id": id,
                "name": id,
                "artists": [],
                "duration_ms": 1000,
                "disc_number": 1,
                "track_number": 1,
                "explicit": false,
                "is_local": false,
            }))
            .unwrap(),
        )
    }

    fn detail(track_count: Option<usize>, tracks_id: &str) -> PlaylistDetail {
        detail_with_total(track_count, tracks_id, None)
    }

    fn detail_with_total(
        track_count: Option<usize>,
        tracks_id: &str,
        total: Option<usize>,
    ) -> PlaylistDetail {
        let playlist = playlist(track_count);
        let link = playlist.link();
        let tracks = PlaylistTracks {
            id: tracks_id.into(),
            name: "Setlist".into(),
            tracks: Vector::from(vec![
                track("4uLU6hMCjMI75M1A2tKUQC"),
                track("0VjIjW4GlUZAMYd2vXMi3b"),
            ]),
            total,
        };
        PlaylistDetail {
            playlist: Promise::Resolved {
                def: link.clone(),
                val: playlist,
            },
            tracks: Promise::Resolved {
                def: link,
                val: tracks,
            },
        }
    }

    fn count(detail: &PlaylistDetail) -> Option<usize> {
        detail.playlist.resolved().unwrap().track_count
    }

    #[test]
    fn missing_track_count_is_filled_from_loaded_tracks() {
        let mut detail = detail(None, "p1");
        detail.fill_missing_track_count();
        assert_eq!(count(&detail), Some(2));
    }

    #[test]
    fn reported_total_beats_the_loaded_length() {
        // Loading stopped at the page limit, or skipped episodes.
        let mut detail = detail_with_total(None, "p1", Some(1000));
        detail.fill_missing_track_count();
        assert_eq!(count(&detail), Some(1000));
    }

    #[test]
    fn known_track_count_is_kept() {
        let mut detail = detail(Some(30), "p1");
        detail.fill_missing_track_count();
        assert_eq!(count(&detail), Some(30));
    }

    #[test]
    fn tracks_of_another_playlist_are_ignored() {
        let mut detail = detail(None, "other");
        detail.fill_missing_track_count();
        assert_eq!(count(&detail), None);
    }

    #[test]
    fn nothing_is_filled_while_tracks_are_loading() {
        let mut detail = detail(None, "p1");
        detail.tracks = Promise::Deferred {
            def: detail.playlist.deferred().unwrap().clone(),
        };
        detail.fill_missing_track_count();
        assert_eq!(count(&detail), None);
    }
}
