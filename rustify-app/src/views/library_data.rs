//! What the library panel lists, as plain data: one [`Item`] per playlist,
//! artist, album or podcast, plus filtering and sorting. No UI in here, so it
//! can be tested.

use std::sync::Arc;

use gpui::SharedString;
use im::Vector;
use rustify_model::{Album, Artist, Playlist, Show};

use crate::nav::Route;

/// Size of the art to request. Twice the 48 px row art, for sharp covers on
/// high-density screens; the grid view's tiles are about 88 px.
const ART_PX: f64 = 96.;

/// What kind of thing a library row is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// The "Liked Songs" row, always first.
    Liked,
    Playlist,
    Artist,
    Album,
    Podcast,
}

/// The filter chips above the list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Chip {
    Playlists,
    Artists,
    Albums,
    Podcasts,
}

impl Chip {
    pub const ALL: [Chip; 4] = [Chip::Playlists, Chip::Artists, Chip::Albums, Chip::Podcasts];

    pub fn label(self) -> &'static str {
        match self {
            Chip::Playlists => "Playlists",
            Chip::Artists => "Artists",
            Chip::Albums => "Albums",
            Chip::Podcasts => "Podcasts",
        }
    }

    fn matches(self, kind: Kind) -> bool {
        match self {
            // Liked Songs is a playlist as far as the chips are concerned.
            Chip::Playlists => matches!(kind, Kind::Playlist | Kind::Liked),
            Chip::Artists => kind == Kind::Artist,
            Chip::Albums => kind == Kind::Album,
            Chip::Podcasts => kind == Kind::Podcast,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sort {
    /// The order the APIs return things in (see [`Sort::RecentlyAdded`]).
    Recents,
    /// The Web API does not say when something was added, so this is the API
    /// order too. Saved albums and shows come newest first; playlists come in
    /// the order the user arranged them.
    RecentlyAdded,
    Alphabetical,
    /// By owner, artist or publisher, then by name.
    Creator,
}

impl Sort {
    pub const ALL: [Sort; 4] = [
        Sort::Recents,
        Sort::RecentlyAdded,
        Sort::Alphabetical,
        Sort::Creator,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Sort::Recents => "Recents",
            Sort::RecentlyAdded => "Recently added",
            Sort::Alphabetical => "Alphabetical",
            Sort::Creator => "Creator",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewMode {
    List,
    Compact,
    Grid,
}

impl ViewMode {
    pub const ALL: [ViewMode; 3] = [ViewMode::List, ViewMode::Compact, ViewMode::Grid];

    pub fn label(self) -> &'static str {
        match self {
            ViewMode::List => "List",
            ViewMode::Compact => "Compact",
            ViewMode::Grid => "Grid",
        }
    }
}

/// One row of the library.
#[derive(Clone, Debug)]
pub struct Item {
    pub kind: Kind,
    /// Bare Spotify id; empty for Liked Songs.
    pub id: Arc<str>,
    pub title: SharedString,
    /// "Playlist • owner", "Artist", ...
    pub subtitle: SharedString,
    /// Owner, artist or publisher, lowercased, for sorting and searching.
    creator: String,
    /// Lowercased title, for sorting and searching.
    key: String,
    /// Art URL at [`ART_PX`], when there is art.
    pub art: Option<Arc<str>>,
}

impl Item {
    fn new(
        kind: Kind,
        id: Arc<str>,
        title: &str,
        subtitle: String,
        creator: &str,
        art: Option<Arc<str>>,
    ) -> Self {
        Self {
            kind,
            id,
            title: title.to_string().into(),
            subtitle: subtitle.into(),
            creator: creator.to_lowercase(),
            key: title.to_lowercase(),
            art,
        }
    }

    pub fn liked() -> Self {
        Self::new(
            Kind::Liked,
            Arc::from(""),
            "Liked Songs",
            "Playlist".to_string(),
            "",
            None,
        )
    }

    /// The page this row opens.
    pub fn route(&self) -> Route {
        let id = self.id.clone();
        match self.kind {
            Kind::Liked => Route::LikedSongs,
            Kind::Playlist => Route::Playlist(id),
            Kind::Artist => Route::Artist(id),
            Kind::Album => Route::Album(id),
            Kind::Podcast => Route::Show(id),
        }
    }

    /// The Spotify context to play from, or `None` when the row only opens.
    /// This is the one place that decides whether a row is playable: playback
    /// can load playlists, albums and Liked Songs, but has no artist or show
    /// contexts yet, so those rows offer no play button and ignore double
    /// clicks.
    pub fn context_uri(&self) -> Option<String> {
        match self.kind {
            Kind::Liked => Some("spotify:collection:tracks".to_string()),
            Kind::Playlist => Some(format!("spotify:playlist:{}", self.id)),
            Kind::Album => Some(format!("spotify:album:{}", self.id)),
            Kind::Artist | Kind::Podcast => None,
        }
    }
}

/// Every loaded thing, in API order (playlists, albums, artists, podcasts),
/// Liked Songs first.
pub fn build_items(
    playlists: Option<&Vector<Playlist>>,
    albums: Option<&Vector<Arc<Album>>>,
    artists: Option<&Vector<Artist>>,
    shows: Option<&Vector<Arc<Show>>>,
) -> Vec<Item> {
    let mut items = vec![Item::liked()];
    for playlist in playlists.into_iter().flatten() {
        items.push(Item::new(
            Kind::Playlist,
            playlist.id.clone(),
            &playlist.name,
            format!("Playlist \u{2022} {}", playlist.owner.display_name),
            &playlist.owner.display_name,
            playlist
                .image(ART_PX, ART_PX)
                .map(|image| image.url.clone()),
        ));
    }
    for album in albums.into_iter().flatten() {
        let artist = album
            .artists
            .iter()
            .map(|artist| &*artist.name)
            .next()
            .unwrap_or_default();
        items.push(Item::new(
            Kind::Album,
            album.id.clone(),
            &album.name,
            format!("Album \u{2022} {artist}"),
            artist,
            album.image(ART_PX, ART_PX).map(|image| image.url.clone()),
        ));
    }
    for artist in artists.into_iter().flatten() {
        items.push(Item::new(
            Kind::Artist,
            artist.id.clone(),
            &artist.name,
            "Artist".to_string(),
            "",
            artist.image(ART_PX, ART_PX).map(|image| image.url.clone()),
        ));
    }
    for show in shows.into_iter().flatten() {
        items.push(Item::new(
            Kind::Podcast,
            show.id.clone(),
            &show.name,
            format!("Podcast \u{2022} {}", show.publisher),
            &show.publisher,
            show.image(ART_PX, ART_PX).map(|image| image.url.clone()),
        ));
    }
    items
}

/// The indices into `items` to show, in order: Liked Songs first, then the
/// rows that pass the chip and the (case-insensitive) text filter, sorted.
pub fn visible(items: &[Item], chip: Option<Chip>, filter: &str, sort: Sort) -> Vec<usize> {
    let filter = filter.trim().to_lowercase();
    let mut shown: Vec<usize> = (0..items.len())
        .filter(|&i| {
            let item = &items[i];
            chip.is_none_or(|chip| chip.matches(item.kind))
                && (filter.is_empty()
                    || item.key.contains(&filter)
                    || item.creator.contains(&filter))
        })
        .collect();
    match sort {
        Sort::Recents | Sort::RecentlyAdded => {}
        Sort::Alphabetical => shown.sort_by(|&a, &b| items[a].key.cmp(&items[b].key)),
        Sort::Creator => shown.sort_by(|&a, &b| {
            (&items[a].creator, &items[a].key).cmp(&(&items[b].creator, &items[b].key))
        }),
    }
    // Stable, so the chosen order is kept within each group.
    shown.sort_by_key(|&i| items[i].kind != Kind::Liked);
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: Kind, title: &str, creator: &str) -> Item {
        Item::new(kind, Arc::from(title), title, String::new(), creator, None)
    }

    fn sample() -> Vec<Item> {
        vec![
            Item::liked(),
            item(Kind::Playlist, "Zebra mix", "zed"),
            item(Kind::Album, "Alpha", "Mia"),
            item(Kind::Artist, "Beta Band", ""),
            item(Kind::Podcast, "Gamma Show", "Acme"),
        ]
    }

    fn titles(items: &[Item], shown: &[usize]) -> Vec<String> {
        shown.iter().map(|&i| items[i].title.to_string()).collect()
    }

    #[test]
    fn mixed_view_keeps_api_order_with_liked_first() {
        let items = sample();
        let shown = visible(&items, None, "", Sort::Recents);
        assert_eq!(
            titles(&items, &shown),
            [
                "Liked Songs",
                "Zebra mix",
                "Alpha",
                "Beta Band",
                "Gamma Show"
            ]
        );
    }

    #[test]
    fn chips_filter_by_kind_and_playlists_includes_liked() {
        let items = sample();
        let shown = visible(&items, Some(Chip::Playlists), "", Sort::Recents);
        assert_eq!(titles(&items, &shown), ["Liked Songs", "Zebra mix"]);
        let shown = visible(&items, Some(Chip::Artists), "", Sort::Recents);
        assert_eq!(titles(&items, &shown), ["Beta Band"]);
    }

    #[test]
    fn text_filter_matches_title_or_creator_ignoring_case() {
        let items = sample();
        let shown = visible(&items, None, "  ACME ", Sort::Recents);
        assert_eq!(titles(&items, &shown), ["Gamma Show"]);
        let shown = visible(&items, None, "bet", Sort::Recents);
        assert_eq!(titles(&items, &shown), ["Beta Band"]);
    }

    #[test]
    fn alphabetical_and_creator_sorts_keep_liked_first() {
        let items = sample();
        let shown = visible(&items, None, "", Sort::Alphabetical);
        assert_eq!(
            titles(&items, &shown),
            [
                "Liked Songs",
                "Alpha",
                "Beta Band",
                "Gamma Show",
                "Zebra mix"
            ]
        );
        // Creators: "" (Beta Band), acme, mia, zed.
        let shown = visible(&items, None, "", Sort::Creator);
        assert_eq!(
            titles(&items, &shown),
            [
                "Liked Songs",
                "Beta Band",
                "Gamma Show",
                "Alpha",
                "Zebra mix"
            ]
        );
    }

    #[test]
    fn rows_map_to_routes_and_play_contexts() {
        let album = item(Kind::Album, "abc", "x");
        assert_eq!(album.route(), Route::Album(Arc::from("abc")));
        assert_eq!(album.context_uri().as_deref(), Some("spotify:album:abc"));
        assert_eq!(Item::liked().route(), Route::LikedSongs);
        assert_eq!(
            Item::liked().context_uri().as_deref(),
            Some("spotify:collection:tracks")
        );
        let playlist = item(Kind::Playlist, "p1", "x");
        assert_eq!(
            playlist.context_uri().as_deref(),
            Some("spotify:playlist:p1")
        );
        // Playback has no artist or show contexts: these rows only open.
        assert_eq!(item(Kind::Podcast, "s1", "x").context_uri(), None);
        assert_eq!(item(Kind::Artist, "a1", "").context_uri(), None);
    }
}
