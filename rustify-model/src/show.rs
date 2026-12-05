use std::{convert::TryFrom, sync::Arc, time::Duration};

use im::Vector;
use rustify_core::item_id::{ItemId, ItemIdType};
use serde::{Deserialize, Serialize};
use time::{macros::format_description, Date};

use crate::{album::DatePrecision, Image};

#[derive(Clone, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct Show {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub images: Vector<Image>,
    #[serde(default)]
    pub publisher: Arc<str>,
    pub description: Arc<str>,
    pub total_episodes: Option<usize>,
}

impl Show {
    pub fn image(&self, width: f64, height: f64) -> Option<&Image> {
        Image::at_least_of_size(&self.images, width, height)
    }

    pub fn link(&self) -> ShowLink {
        ShowLink {
            id: self.id.clone(),
            name: self.name.clone(),
        }
    }
}

#[derive(Clone)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct ShowEpisodes {
    pub show: ShowLink,
    pub episodes: Vector<Arc<Episode>>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Hash, Deserialize, Serialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct ShowLink {
    pub id: Arc<str>,
    pub name: Arc<str>,
}

impl ShowLink {
    pub fn url(&self) -> String {
        format!("https://open.spotify.com/show/{id}", id = self.id)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct Episode {
    pub id: EpisodeId,
    pub name: Arc<str>,
    // Missing from a show's own episode list.
    #[serde(default)]
    pub show: ShowLink,
    pub images: Vector<Image>,
    pub description: Arc<str>,
    pub languages: Vector<Arc<str>>,
    #[serde(rename = "duration_ms")]
    #[serde(deserialize_with = "super::utils::deserialize_millis")]
    pub duration: Duration,
    #[serde(deserialize_with = "super::utils::deserialize_date_option")]
    #[cfg_attr(feature = "druid", data(same_fn = "PartialEq::eq"))]
    pub release_date: Option<Date>,
    #[cfg_attr(feature = "druid", data(same_fn = "PartialEq::eq"))]
    pub release_date_precision: Option<DatePrecision>,
    pub resume_point: Option<ResumePoint>,
}

impl Episode {
    pub fn image(&self, width: f64, height: f64) -> Option<&Image> {
        Image::at_least_of_size(&self.images, width, height)
    }

    pub fn url(&self) -> String {
        format!(
            "https://open.spotify.com/episode/{id}",
            id = self.id.0.to_base62()
        )
    }

    pub fn release(&self) -> String {
        let format = format_description!("[month repr:short] [day], [year]");
        self.release_date
            .as_ref()
            .map(|date| date.format(format).expect("Invalid format"))
            .unwrap_or_else(|| '-'.to_string())
    }
}

/// What is kept of an episode to show it again on the next start.  A single
/// episode cannot be fetched by its id, so its display data is saved instead.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "druid", derive(druid::Data))]
pub struct LastEpisode {
    pub id: EpisodeId,
    pub name: Arc<str>,
    pub show: ShowLink,
    pub images: Vector<Image>,
    pub duration: Duration,
}

impl From<&Episode> for LastEpisode {
    fn from(episode: &Episode) -> Self {
        Self {
            id: episode.id,
            name: episode.name.clone(),
            show: episode.show.clone(),
            images: episode.images.clone(),
            duration: episode.duration,
        }
    }
}

impl From<LastEpisode> for Episode {
    fn from(last: LastEpisode) -> Self {
        Self {
            id: last.id,
            name: last.name,
            show: last.show,
            images: last.images,
            description: "".into(),
            languages: Vector::new(),
            duration: last.duration,
            release_date: None,
            release_date_precision: None,
            resume_point: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct ResumePoint {
    pub fully_played: bool,
    #[serde(rename = "resume_position_ms")]
    #[serde(deserialize_with = "super::utils::deserialize_millis")]
    pub resume_position: Duration,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Hash, Deserialize, Serialize)]
#[serde(try_from = "String")]
#[serde(into = "String")]
pub struct EpisodeId(pub ItemId);

#[cfg(feature = "druid")]
impl druid::Data for EpisodeId {
    fn same(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl TryFrom<String> for EpisodeId {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        ItemId::from_base62(&value, ItemIdType::Podcast)
            .ok_or("Invalid ID")
            .map(Self)
    }
}

impl From<EpisodeId> for String {
    fn from(id: EpisodeId) -> Self {
        id.0.to_base62()
    }
}
