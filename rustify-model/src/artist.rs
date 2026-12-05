use std::sync::Arc;

use im::Vector;
use serde::{Deserialize, Serialize};

use crate::{Album, Image};

#[derive(Clone, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct Artist {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub images: Vector<Image>,
}

impl Artist {
    pub fn image(&self, width: f64, height: f64) -> Option<&Image> {
        Image::at_least_of_size(&self.images, width, height)
    }

    pub fn link(&self) -> ArtistLink {
        ArtistLink {
            id: self.id.clone(),
            name: self.name.clone(),
        }
    }
}

#[derive(Clone)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct ArtistAlbums {
    pub albums: Vector<Arc<Album>>,
    pub singles: Vector<Arc<Album>>,
    pub compilations: Vector<Arc<Album>>,
    pub appears_on: Vector<Arc<Album>>,
}

/// Everything the artist page reads out of a single `queryArtistOverview`
/// response: the info panel and the related artists shown below the albums.
#[derive(Clone)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct ArtistOverview {
    pub info: ArtistInfo,
    pub related: Vector<Artist>,
}

#[derive(Clone)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct ArtistInfo {
    pub main_image: Arc<str>,
    pub stats: ArtistStats,
    pub bio: String,
    pub artist_links: Vector<String>,
}

#[derive(Clone)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct ArtistStats {
    pub followers: i64,
    pub monthly_listeners: i64,
    pub world_rank: i64,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Deserialize, Serialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct ArtistLink {
    pub id: Arc<str>,
    pub name: Arc<str>,
}

impl ArtistLink {
    pub fn url(&self) -> String {
        format!("https://open.spotify.com/artist/{id}", id = self.id)
    }
}
