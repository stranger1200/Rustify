use std::sync::Arc;

use druid::{im::Vector, Data, Lens};
use serde::{Deserialize, Deserializer, Serialize};

use crate::data::utils::sanitize_html_string;
use crate::data::{user::PublicUser, Image, Promise, Track, TrackId};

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

#[derive(Clone, Debug, Data, Lens, Deserialize)]
pub struct PlaylistAddTrack {
    pub link: PlaylistLink,
    pub track_id: TrackId,
}

#[derive(Clone, Debug, Data, Lens, Deserialize)]
pub struct PlaylistRemoveTrack {
    pub link: PlaylistLink,
    pub track_uri: Arc<str>,
}

#[derive(Clone, Debug, Data, Lens, Deserialize)]
pub struct Playlist {
    pub id: Arc<str>,
    pub name: Arc<str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<Vector<Image>>,
    #[serde(deserialize_with = "deserialize_description")]
    pub description: Arc<str>,
    // `tracks` is deprecated in favour of `items`; both can be present, so
    // only one of them can be read.
    #[serde(rename = "items")]
    #[serde(deserialize_with = "deserialize_track_count")]
    #[serde(default)]
    pub track_count: Option<usize>,
    pub owner: PublicUser,
    pub collaborative: bool,
    #[serde(rename = "public")]
    pub public: Option<bool>,
}

impl Playlist {
    pub fn link(&self) -> PlaylistLink {
        PlaylistLink {
            id: self.id.clone(),
            name: self.name.clone(),
        }
    }

    pub fn image(&self, width: f64, height: f64) -> Option<&Image> {
        self.images
            .as_ref()
            .and_then(|images| Image::at_least_of_size(images, width, height))
    }

    pub fn url(&self) -> String {
        format!("https://open.spotify.com/playlist/{id}", id = self.id)
    }
}

#[derive(Clone, Debug, Data, Lens)]
pub struct PlaylistTracks {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub tracks: Vector<Arc<Track>>,
    /// The playlist's full length when the source reported it.  It can be
    /// larger than `tracks.len()`: loading stops at the page limit and skips
    /// items that aren't tracks.
    pub total: Option<usize>,
}

impl PlaylistTracks {
    pub fn link(&self) -> PlaylistLink {
        PlaylistLink {
            id: self.id.clone(),
            name: self.name.clone(),
        }
    }
}

#[derive(Clone, Debug, Data, Lens, Eq, PartialEq, Hash, Deserialize, Serialize)]
pub struct PlaylistLink {
    pub id: Arc<str>,
    pub name: Arc<str>,
}

fn deserialize_track_count<'de, D>(deserializer: D) -> Result<Option<usize>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    struct PlaylistTracksRef {
        total: Option<usize>,
    }

    Ok(Option::<PlaylistTracksRef>::deserialize(deserializer)?.and_then(|tracks| tracks.total))
}

fn deserialize_description<'de, D>(deserializer: D) -> Result<Arc<str>, D::Error>
where
    D: Deserializer<'de>,
{
    let description: String = String::deserialize(deserializer)?;
    Ok(sanitize_html_string(&description))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn playlist_json(extra: serde_json::Value) -> Playlist {
        let mut value = json!({
            "id": "p1",
            "name": "Setlist",
            "description": "",
            "owner": { "id": "someone", "display_name": "Someone" },
            "collaborative": false,
            "public": true,
        });
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(value).unwrap()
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

    #[test]
    fn track_count_is_unknown_without_items() {
        // `v1/playlists/{id}` for a playlist the user doesn't own.
        assert_eq!(playlist_json(json!({})).track_count, None);
    }

    #[test]
    fn track_count_comes_from_items_total() {
        let playlist = playlist_json(json!({
            "items": { "href": "https://api.spotify.com/v1/playlists/p1/items", "total": 26 },
            "tracks": { "href": "https://api.spotify.com/v1/playlists/p1/tracks", "total": 26 },
        }));
        assert_eq!(playlist.track_count, Some(26));
    }

    fn detail(track_count: Option<usize>, tracks_id: &str) -> PlaylistDetail {
        detail_with_total(track_count, tracks_id, None)
    }

    fn detail_with_total(
        track_count: Option<usize>,
        tracks_id: &str,
        total: Option<usize>,
    ) -> PlaylistDetail {
        let playlist = Playlist {
            track_count,
            ..playlist_json(json!({}))
        };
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
