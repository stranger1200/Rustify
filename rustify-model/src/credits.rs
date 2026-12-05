use std::sync::Arc;

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
#[serde(rename_all = "camelCase")]
pub struct TrackCredits {
    pub track_uri: String,
    pub track_title: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub role_credits: Arc<Vec<RoleCredit>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extended_credits: Arc<Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub source_names: Arc<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct RoleCredit {
    #[serde(rename = "roleTitle")]
    pub role_title: String,
    pub artists: Arc<Vec<CreditArtist>>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct CreditArtist {
    pub uri: Option<String>,
    pub name: String,
    #[serde(rename = "imageUri")]
    pub image_uri: Option<String>,
    #[serde(rename = "externalUrl")]
    pub external_url: Option<String>,
    #[serde(rename = "creatorUri")]
    pub creator_uri: Option<String>,
    #[serde(default)]
    pub subroles: Arc<Vec<String>>,
    #[serde(default)]
    pub weight: f64,
}
