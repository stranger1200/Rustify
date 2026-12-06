//! The Home page: filter chips, a grid of shortcut tiles and shelves of cards.
//!
//! Every shelf is its own `Loader` resource, so shelves appear as they load,
//! one that fails is logged by the loader and simply never shows, and coming
//! back to Home shows everything at once from the cache (`activate` refreshes
//! stale shelves in the background).
//!
//! Where the data comes from:
//!
//! * the editorial shelves (made for you, jump back in, top mixes, ...) are
//!   Spotify "home sections" fetched through `WebApi`'s pathfinder calls;
//! * "Your top artists" and "Your shows" are plain Web API endpoints;
//! * the shortcut tiles are Liked Songs plus the first of "Jump back in"
//!   (what the user played recently), or of the user's own playlists when that
//!   section turned out not to be available.
//!
//! Without a signed-in account the page starts no loads at all (the pathfinder
//! calls need the account's session) and says so instead.

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, canvas, div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::Icon;
use gpui_kit_assets::IconName;
use im::Vector;
use rustify_model::{Artist, MixedView, Show, error::Error};
use rustify_services::webapi::WebApi;

use super::{
    PageView,
    card::{CardItem, Shelf},
    library::MyPlaylists,
};
use crate::{
    backend::Backend,
    images::{Cover, CoverShape},
    loader::{Loader, Resource, Slot},
    nav::{self, Route},
    playback::{self, PlayRequest},
    theme,
};

/// One of Spotify's editorial home sections. Key: the section's short name,
/// see [`HomeSection::fetch`].
struct HomeSection;

impl Resource for HomeSection {
    type Value = MixedView;
    // Editorial sections change a few times a day at most.
    const TTL: Duration = Duration::from_secs(10 * 60);

    fn fetch(key: &str) -> Result<MixedView, Error> {
        let api = WebApi::global();
        match key {
            MADE_FOR_YOU => api.get_made_for_you(),
            JUMP_BACK_IN => api.jump_back_in(),
            TOP_MIXES => api.get_top_mixes(),
            RECOMMENDED_STATIONS => api.recommended_stations(),
            BEST_OF_ARTISTS => api.best_of_artists(),
            SHOWS_YOU_MIGHT_LIKE => api.shows_that_you_might_like(),
            other => Err(Error::WebApiError(format!("unknown home section {other}"))),
        }
    }
}

const MADE_FOR_YOU: &str = "made_for_you";
const JUMP_BACK_IN: &str = "jump_back_in";
const TOP_MIXES: &str = "top_mixes";
const RECOMMENDED_STATIONS: &str = "recommended_stations";
const BEST_OF_ARTISTS: &str = "best_of_artists";
const SHOWS_YOU_MIGHT_LIKE: &str = "shows_you_might_like";

/// The user's top artists. Key: `"me"`.
struct TopArtists;

impl Resource for TopArtists {
    type Value = Vector<Artist>;
    const TTL: Duration = Duration::from_secs(10 * 60);

    fn fetch(_key: &str) -> Result<Self::Value, Error> {
        WebApi::global().get_user_top_artist()
    }
}

/// The shows the user follows. Key: `"me"`.
struct SavedShows;

impl Resource for SavedShows {
    type Value = Vector<Arc<Show>>;
    const TTL: Duration = Duration::from_secs(10 * 60);

    fn fetch(_key: &str) -> Result<Self::Value, Error> {
        WebApi::global().get_saved_shows()
    }
}

/// A section's cards, in the order Spotify's own Home mixes them.
fn section_items(view: &MixedView) -> Vec<CardItem> {
    let playlists = view.playlists.iter().map(CardItem::playlist);
    let albums = view.albums.iter().map(|album| CardItem::album(album));
    let artists = view.artists.iter().map(CardItem::artist);
    let shows = view.shows.iter().map(|show| CardItem::show(show));
    playlists
        .chain(albums)
        .chain(artists)
        .chain(shows)
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Chip {
    All,
    Music,
    Podcasts,
    Audiobooks,
}

impl Chip {
    const ALL: [Chip; 4] = [Chip::All, Chip::Music, Chip::Podcasts, Chip::Audiobooks];

    fn label(self) -> &'static str {
        match self {
            Chip::All => "All",
            Chip::Music => "Music",
            Chip::Podcasts => "Podcasts",
            Chip::Audiobooks => "Audiobooks",
        }
    }
}

struct HomeShelf {
    shelf: Entity<Shelf>,
    /// Shown by the Podcasts chip, hidden by the Music chip.
    podcast: bool,
}

/// How far a shelf's resource got, for the page's empty state.
struct Progress {
    loading: bool,
    failed: bool,
}

enum TileArt {
    Cover(Entity<Cover>),
    /// Liked Songs has no image: a heart on its gradient.
    Liked,
}

struct Tile {
    title: SharedString,
    route: Route,
    /// `None`: the play button is not shown.
    play_uri: Option<String>,
    art: TileArt,
}

type ProgressFn = Box<dyn Fn(&App) -> Progress>;
/// Re-requests one resource from the `Loader`.
type Refresher = Box<dyn Fn(&mut App)>;
/// Turns a loaded value into shelf cards, plus the title the data brings along.
type Convert<R> = fn(&<R as Resource>::Value) -> (Option<Arc<str>>, Vec<CardItem>);

const TILE_ART: f32 = 56.;
const MAX_TILES: usize = 8;
/// The main view is at least this wide for four tile columns; narrower gets two.
const FOUR_COLUMNS_FROM: f32 = 600.;

pub struct HomePage {
    chip: Chip,
    shelves: Vec<HomeShelf>,
    tiles: Vec<Tile>,
    jump_back_in: Entity<Slot<MixedView>>,
    playlists: Entity<Slot<Vector<rustify_model::Playlist>>>,
    /// Width of the page content, as last measured.
    width: Pixels,
    signed_in: bool,
    /// Re-request every resource (stale ones refresh), for `activate`.
    refreshers: Vec<Refresher>,
    progress: Vec<ProgressFn>,
    _subscriptions: Vec<Subscription>,
}

impl HomePage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let signed_in = cx.global::<Backend>().is_signed_in();
        let jump_back_in = Self::slot_for::<HomeSection>(signed_in, JUMP_BACK_IN, cx);
        let playlists = Self::slot_for::<MyPlaylists>(signed_in, "me", cx);
        let mut page = Self {
            chip: Chip::All,
            shelves: Vec::new(),
            tiles: Vec::new(),
            jump_back_in: jump_back_in.clone(),
            playlists: playlists.clone(),
            width: px(0.),
            signed_in,
            refreshers: Vec::new(),
            progress: Vec::new(),
            _subscriptions: Vec::new(),
        };

        page._subscriptions
            .push(cx.observe(&jump_back_in, |this, _, cx| {
                this.rebuild_tiles(cx);
            }));
        page._subscriptions
            .push(cx.observe(&playlists, |this, _, cx| {
                this.rebuild_tiles(cx);
            }));
        page.track::<MyPlaylists>("me");
        page.rebuild_tiles(cx);

        // Order: the order of the shelves on the page. `jump_back_in` is the
        // second shelf but is requested above for the tiles; `Loader::get`
        // returns the same slot.
        for (id, key, title) in [
            ("made-for-you", MADE_FOR_YOU, "Made for you"),
            ("jump-back-in", JUMP_BACK_IN, "Jump back in"),
            ("top-mixes", TOP_MIXES, "Your top mixes"),
            (
                "recommended-stations",
                RECOMMENDED_STATIONS,
                "Recommended stations",
            ),
            ("best-of-artists", BEST_OF_ARTISTS, "Best of artists"),
        ] {
            page.add_shelf::<HomeSection>(id, key, title, false, section_items_with_title, cx);
        }
        page.add_shelf::<TopArtists>(
            "top-artists",
            "me",
            "Your top artists",
            false,
            |artists| {
                (
                    None,
                    artists.iter().map(CardItem::artist).collect::<Vec<_>>(),
                )
            },
            cx,
        );
        page.add_shelf::<SavedShows>(
            "your-shows",
            "me",
            "Your shows",
            true,
            |shows| {
                (
                    None,
                    shows
                        .iter()
                        .map(|show| CardItem::show(show))
                        .collect::<Vec<_>>(),
                )
            },
            cx,
        );
        page.add_shelf::<HomeSection>(
            "shows-you-might-like",
            SHOWS_YOU_MIGHT_LIKE,
            "Shows that you might like",
            true,
            section_items_with_title,
            cx,
        );
        page
    }

    /// The slot for `R`/`key`, loading it only when signed in.
    fn slot_for<R: Resource>(signed_in: bool, key: &str, cx: &mut App) -> Entity<Slot<R::Value>> {
        if signed_in {
            Loader::get::<R>(key, cx)
        } else {
            Loader::peek::<R>(key, cx)
        }
    }

    /// Remembers `R`/`key` for `activate` and the empty state.
    fn track<R: Resource>(&mut self, key: &'static str) {
        self.refreshers.push(Box::new(move |cx| {
            Loader::get::<R>(key, cx);
        }));
    }

    /// A shelf filled from `R`/`key` through `convert`, which also may return
    /// the title the data brings along.
    fn add_shelf<R: Resource>(
        &mut self,
        id: &'static str,
        key: &'static str,
        default_title: &'static str,
        podcast: bool,
        convert: Convert<R>,
        cx: &mut Context<Self>,
    ) {
        let shelf = cx.new(|_| Shelf::new(id, None, default_title));
        let slot = Self::slot_for::<R>(self.signed_in, key, cx);

        let fill = {
            let shelf = shelf.clone();
            move |slot: &Entity<Slot<R::Value>>, cx: &mut App| {
                let Some((title, items)) = slot.read(cx).value().map(convert) else {
                    return;
                };
                shelf.update(cx, |shelf, cx| {
                    if let Some(title) = title.filter(|title| !title.is_empty()) {
                        shelf.set_title(title.to_string(), cx);
                    }
                    shelf.set_items(items, cx);
                });
            }
        };
        fill(&slot, cx);
        self._subscriptions
            .push(cx.observe(&slot, move |_, slot, cx| {
                fill(&slot, cx);
                cx.notify();
            }));

        let watched = slot.clone();
        self.progress.push(Box::new(move |cx| {
            let slot = watched.read(cx);
            Progress {
                loading: slot.is_loading(),
                failed: slot.error().is_some() && slot.value().is_none(),
            }
        }));
        self.track::<R>(key);
        self.shelves.push(HomeShelf { shelf, podcast });
    }

    /// Liked Songs, then up to seven recent items (or the user's playlists).
    fn rebuild_tiles(&mut self, cx: &mut Context<Self>) {
        let (recent, settled) = {
            let slot = self.jump_back_in.read(cx);
            (
                slot.value().map(section_items).unwrap_or_default(),
                // Signed out nothing loads, so there is nothing to wait for.
                !self.signed_in || slot.value().is_some() || slot.error().is_some(),
            )
        };
        let items = tile_source(recent, settled, || {
            self.playlists
                .read(cx)
                .value()
                .map(|playlists| playlists.iter().map(CardItem::playlist).collect())
                .unwrap_or_default()
        });

        let mut tiles = vec![Tile {
            title: "Liked Songs".into(),
            route: Route::LikedSongs,
            play_uri: None,
            art: TileArt::Liked,
        }];
        tiles.extend(items.into_iter().take(MAX_TILES - 1).map(|item| {
            let shape = if item.round {
                CoverShape::Round
            } else {
                CoverShape::Square
            };
            let cover = cx.new(|cx| Cover::new(item.image_url.as_deref(), px(TILE_ART), shape, cx));
            Tile {
                title: item.title,
                route: item.route,
                play_uri: item.play_uri,
                art: TileArt::Cover(cover),
            }
        }));
        self.tiles = tiles;
        cx.notify();
    }

    fn set_width(&mut self, width: Pixels, cx: &mut Context<Self>) {
        if (self.width - width).abs() >= px(0.5) {
            self.width = width;
            cx.notify();
        }
    }

    fn chips(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .gap_2()
            .pt_4()
            .pb_2()
            .children(Chip::ALL.map(|chip| {
                let selected = self.chip == chip;
                div()
                    .id(chip.label())
                    .px_3()
                    .h(px(32.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .rounded_full()
                    .cursor_pointer()
                    .text_size(px(14.))
                    .when(selected, |d| {
                        d.bg(rgb(theme::TEXT)).text_color(rgb(0x000000))
                    })
                    .when(!selected, |d| {
                        d.bg(rgb(theme::ELEVATED))
                            .text_color(rgb(theme::TEXT))
                            .hover(|s| s.bg(rgb(theme::ELEVATED_HOVER)))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.chip = chip;
                        cx.notify();
                    }))
                    .child(chip.label())
            }))
    }

    fn tile(&self, index: usize) -> impl IntoElement {
        let tile = &self.tiles[index];
        let route = tile.route.clone();
        let art = match &tile.art {
            TileArt::Cover(cover) => div().child(cover.clone()),
            TileArt::Liked => div()
                .size(px(TILE_ART))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .bg(linear_gradient(
                    135.,
                    linear_color_stop(rgb(theme::LIKED_GRADIENT.0), 0.),
                    linear_color_stop(rgb(theme::LIKED_GRADIENT.1), 1.),
                ))
                .child(
                    Icon::new(IconName::Heart)
                        .size_5()
                        .text_color(rgb(theme::TEXT)),
                ),
        };
        let play = tile.play_uri.clone().map(|uri| {
            div()
                .id(("tile-play", index))
                .absolute()
                .right(px(8.))
                .top(px((TILE_ART - 40.) / 2.))
                .size(px(40.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(rgb(theme::ACCENT))
                .text_color(rgb(0x000000))
                .shadow_md()
                .opacity(0.)
                .group_hover("tile", |s| s.opacity(1.))
                .hover(|s| s.bg(rgb(theme::ACCENT_HOVER)))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    playback::play(
                        PlayRequest {
                            context_uri: Some(uri.clone()),
                            track_uris: Vec::new(),
                            start_index: 0,
                            shuffle: false,
                        },
                        cx,
                    );
                })
                .child(Icon::new(IconName::Play).size_5())
        });

        div()
            .id(("tile", index))
            .group("tile")
            .relative()
            .min_w_0()
            .flex()
            .items_center()
            .gap_3()
            .h(px(TILE_ART))
            .rounded(px(4.))
            .overflow_hidden()
            .cursor_pointer()
            .bg(rgb(theme::ELEVATED))
            .hover(|s| s.bg(rgb(theme::ELEVATED_HOVER)))
            .on_click(move |_, _, cx| nav::navigate(route.clone(), cx))
            .child(art.flex_none())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pr_2()
                    .line_clamp(2)
                    .text_ellipsis()
                    .text_size(px(14.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT))
                    .child(tile.title.clone()),
            )
            .children(play)
    }

    fn tile_grid(&self) -> impl IntoElement {
        let columns = if self.width >= px(FOUR_COLUMNS_FROM) {
            4
        } else {
            2
        };
        div()
            .grid()
            .grid_cols(columns)
            .gap_2()
            .w_full()
            .pt_2()
            .children((0..self.tiles.len()).map(|index| self.tile(index)))
    }

    /// A line of text standing in for the page body.
    fn status(text: impl Into<SharedString>) -> gpui::AnyElement {
        div()
            .py_8()
            .text_size(px(14.))
            .text_color(rgb(theme::TEXT_MUTED))
            .child(text.into())
            .into_any_element()
    }
}

/// What the tiles after Liked Songs show: the recent items, or, once the
/// "Jump back in" request has settled (loaded or failed) without any, the
/// user's playlists. While it is still loading the tiles wait, so they do not
/// show playlists first and swap them for recent items a moment later.
fn tile_source<T>(recent: Vec<T>, settled: bool, playlists: impl FnOnce() -> Vec<T>) -> Vec<T> {
    if !recent.is_empty() || !settled {
        recent
    } else {
        playlists()
    }
}

/// A section's cards and the title Spotify gave it.
fn section_items_with_title(view: &MixedView) -> (Option<Arc<str>>, Vec<CardItem>) {
    (Some(view.title.clone()), section_items(view))
}

impl PageView for HomePage {
    fn activate(&mut self, cx: &mut Context<Self>) {
        // Signed out: nothing was loaded and nothing may be.
        if !self.signed_in {
            return;
        }
        // Refreshes whatever is stale in the background; the page keeps what
        // it shows.
        for refresh in &self.refreshers {
            refresh(cx);
        }
        // Covers that failed earlier get another try (the Loader keeps its
        // retry backoff).
        for tile in &self.tiles {
            if let TileArt::Cover(cover) = &tile.art {
                cover.update(cx, |cover, cx| cover.retry(cx));
            }
        }
        for home in &self.shelves {
            home.shelf.update(cx, |shelf, cx| shelf.retry_images(cx));
        }
    }
}

impl Render for HomePage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let music = self.chip != Chip::Podcasts;

        let body: gpui::AnyElement = match self.chip {
            _ if !self.signed_in => {
                Self::status("Not signed in. Log in with the Rustify (druid) app first.")
            }
            Chip::Audiobooks => Self::status("Audiobooks are coming soon."),
            chip => {
                let wanted = |podcast: bool| match chip {
                    Chip::Podcasts => podcast,
                    Chip::Music => !podcast,
                    _ => true,
                };
                let shelves: Vec<_> = self
                    .shelves
                    .iter()
                    .filter(|home| wanted(home.podcast) && !home.shelf.read(cx).is_empty())
                    .map(|home| home.shelf.clone())
                    .collect();
                let progress: Vec<Progress> = self.progress.iter().map(|p| p(cx)).collect();
                let waiting = progress.iter().any(|p| p.loading);
                let failed = progress.iter().any(|p| p.failed);

                let mut body = div().flex().flex_col().w_full();
                if music && !self.tiles.is_empty() {
                    body = body.child(self.tile_grid());
                }
                if shelves.is_empty() {
                    body = body.child(if waiting {
                        Self::status("Loading\u{2026}")
                    } else if failed {
                        Self::status("Could not load your Home. See the log for details.")
                    } else {
                        Self::status("Nothing to show here yet.")
                    });
                }
                body.children(shelves).into_any_element()
            }
        };

        div()
            .id("home-scroll")
            .size_full()
            .overflow_y_scroll()
            .bg(linear_gradient(
                180.,
                linear_color_stop(rgb(0x2B1A12), 0.),
                linear_color_stop(rgb(theme::PANEL), 1.),
            ))
            .child(
                div()
                    .relative()
                    .w_full()
                    .px_4()
                    .pb_6()
                    // Measures the content width, which picks the tile columns.
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                this.update(cx, |page, cx| {
                                    page.set_width(bounds.size.width - px(32.), cx);
                                });
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(self.chips(cx))
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::tile_source;

    #[test]
    fn tiles_wait_for_jump_back_in_before_falling_back() {
        // Still loading and nothing yet: no playlists flash up.
        assert_eq!(tile_source(vec![], false, || vec![9]), Vec::<i32>::new());
        // Settled without items (failed or empty): playlists fill in.
        assert_eq!(tile_source(vec![], true, || vec![9]), vec![9]);
        // Recent items win, settled or not (a refresh may still be running).
        assert_eq!(tile_source(vec![1], false, || vec![9]), vec![1]);
        assert_eq!(tile_source(vec![1], true, || vec![9]), vec![1]);
    }
}
