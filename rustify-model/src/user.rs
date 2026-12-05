use std::sync::Arc;

use serde::Deserialize;

#[derive(Clone, Deserialize)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct UserProfile {
    pub display_name: Arc<str>,
    #[serde(default)]
    pub email: Arc<str>,
    pub id: Arc<str>,
}

#[derive(Clone, Deserialize, Debug)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct PublicUser {
    pub display_name: Arc<str>,
    pub id: Arc<str>,
}
