use std::sync::Arc;

use im::Vector;
use serde::{Deserialize, Deserializer, Serialize};

use crate::{utils::sanitize_html_string, Image, PublicUser, Track, TrackId};

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct PlaylistAddTrack {
    pub link: PlaylistLink,
    pub track_id: TrackId,
}

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct PlaylistRemoveTrack {
    pub link: PlaylistLink,
    pub track_uri: Arc<str>,
}

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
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

#[derive(Clone, Debug)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct PlaylistTracks {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub tracks: Vector<Arc<Track>>,
    /// The playlist's full length, set only when loading stopped at the page
    /// limit before the end.  `None` means `tracks` is the whole playlist
    /// (minus items that aren't tracks, which are skipped).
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

#[derive(Clone, Debug, Eq, PartialEq, Hash, Deserialize, Serialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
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
}
