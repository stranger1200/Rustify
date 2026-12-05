use std::sync::Arc;

use im::Vector;

use crate::{Album, Artist, Playlist, Show};

/// A home page section: a titled mix of playlists, artists, albums and shows.
#[derive(Clone)]
#[cfg_attr(feature = "druid", derive(druid::Data, druid::Lens))]
pub struct MixedView {
    pub title: Arc<str>,
    pub playlists: Vector<Playlist>,
    pub artists: Vector<Artist>,
    pub albums: Vector<Arc<Album>>,
    pub shows: Vector<Arc<Show>>,
}
