//! The search page: "Browse all" for an empty query, results for a query.
//!
//! The route holds the query (`Route::Search(query)`), and `RustifyApp` keeps
//! one page per route, so typing builds a new page for each query. To keep the
//! previous results on screen while the next query loads (a search takes a few
//! seconds), the page falls back to the last results shown, kept in the
//! [`SearchShared`] global (with the query they belong to) together with the
//! selected tab.
//!
//! Results come from one `WebApi::search` call per query (all five types, at
//! most 10 each: Development Mode rejects larger limits, and the call has no
//! offset), cached per query by the `Loader`.

use std::{collections::HashMap, sync::Arc, time::Duration};

use gpui::{
    AnyElement, AppContext as _, ClickEvent, Context, Entity, FontWeight, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, hsla,
    prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{Icon, h_flex, v_flex};
use gpui_kit_assets::IconName;
use im::Vector;
use rustify_model::{SearchResults, SearchTopic, Track, error::Error};
use rustify_services::webapi::{BrowseCategory, WebApi};

use super::PageView;
use crate::{
    images::{Cover, CoverShape},
    loader::{Loader, Resource, Slot},
    nav::{self, Nav, Route},
    playback::{self, PlayRequest},
    theme,
};

/// The most results Spotify allows per type in Development Mode.
const RESULT_LIMIT: usize = 10;
/// Square art in the shelves and grids.
const CARD_ART: f32 = 148.;
const CARD_WIDTH: f32 = 164.;

/// Search results for one query. Key: the query.
pub struct SearchQuery;

impl Resource for SearchQuery {
    type Value = SearchResults;
    const TTL: Duration = Duration::from_secs(10 * 60);

    fn fetch(query: &str) -> Result<SearchResults, Error> {
        WebApi::global().search(query, SearchTopic::all(), RESULT_LIMIT)
    }
}

/// The "Browse all" categories. Key: `"browse"`. Development Mode may refuse
/// the call; the page then shows [`GENRES`] instead.
pub struct Categories;

impl Resource for Categories {
    type Value = Vector<BrowseCategory>;
    const TTL: Duration = Duration::from_secs(60 * 60);

    fn fetch(_key: &str) -> Result<Self::Value, Error> {
        WebApi::global().get_categories()
    }
}

/// Browse tiles used when the categories call is not available: a search for
/// the name runs when one is clicked.
const GENRES: [(&str, u32); 20] = [
    ("Pop", 0x8D67AB),
    ("Hip-Hop", 0xBA5D07),
    ("Rock", 0xE91429),
    ("Dance", 0x1E3264),
    ("Indie", 0x608108),
    ("Latin", 0xE8115B),
    ("Country", 0xB49BC8),
    ("R&B", 0x7D4B32),
    ("Jazz", 0x477D95),
    ("Classical", 0x7D4B32),
    ("Metal", 0x006450),
    ("Chill", 0x477D95),
    ("Workout", 0x777777),
    ("Party", 0xAF2896),
    ("Focus", 0x503750),
    ("Sleep", 0x1E3264),
    ("Soul", 0xDC148C),
    ("K-pop", 0x27856A),
    ("Podcasts", 0x8D67AB),
    ("Film & TV", 0x8C1932),
];

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    All,
    Songs,
    Playlists,
    Albums,
    Artists,
    Shows,
}

impl Tab {
    const ALL: [Tab; 6] = [
        Tab::All,
        Tab::Songs,
        Tab::Playlists,
        Tab::Albums,
        Tab::Artists,
        Tab::Shows,
    ];

    fn label(self) -> &'static str {
        match self {
            Tab::All => "All",
            Tab::Songs => "Songs",
            Tab::Playlists => "Playlists",
            Tab::Albums => "Albums",
            Tab::Artists => "Artists",
            Tab::Shows => "Podcasts & Shows",
        }
    }
}

/// State shared by every search page (there is one page per query).
#[derive(Default)]
struct SearchShared {
    tab: Tab,
    /// The newest results that finished loading for the page being shown.
    last: Option<LastResults>,
}

/// Results with the query they answer, so a page that falls back to them
/// shows (and picks the top result for) that query, not its own.
#[derive(Clone)]
struct LastResults {
    query: Arc<str>,
    results: SearchResults,
}

impl Global for SearchShared {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CardKind {
    Artist,
    Album,
    Playlist,
    Show,
}

/// An artist, album, playlist or show result.
#[derive(Clone)]
struct Card {
    kind: CardKind,
    id: Arc<str>,
    title: SharedString,
    subtitle: SharedString,
    art: Option<Arc<str>>,
}

impl Card {
    fn route(&self) -> Route {
        let id = self.id.clone();
        match self.kind {
            CardKind::Artist => Route::Artist(id),
            CardKind::Album => Route::Album(id),
            CardKind::Playlist => Route::Playlist(id),
            CardKind::Show => Route::Show(id),
        }
    }

    /// What to play, or `None` for cards that only open. Playback loads
    /// albums and playlists; it has no artist or show contexts yet, so those
    /// cards get no play button.
    fn context_uri(&self) -> Option<String> {
        let kind = match self.kind {
            CardKind::Album => "album",
            CardKind::Playlist => "playlist",
            CardKind::Artist | CardKind::Show => return None,
        };
        Some(format!("spotify:{kind}:{}", self.id))
    }

    fn round(&self) -> bool {
        self.kind == CardKind::Artist
    }

    fn type_label(&self) -> &'static str {
        match self.kind {
            CardKind::Artist => "Artist",
            CardKind::Album => "Album",
            CardKind::Playlist => "Playlist",
            CardKind::Show => "Podcast",
        }
    }
}

/// The result cards of one type, in Spotify's order.
fn cards(results: &SearchResults, kind: CardKind) -> Vec<Card> {
    // Art is requested at twice the card size, for high-density screens.
    let size = f64::from(CARD_ART) * 2.;
    match kind {
        CardKind::Artist => results
            .artists
            .iter()
            .map(|artist| Card {
                kind,
                id: artist.id.clone(),
                title: artist.name.to_string().into(),
                subtitle: "Artist".into(),
                art: artist.image(size, size).map(|image| image.url.clone()),
            })
            .collect(),
        CardKind::Album => results
            .albums
            .iter()
            .map(|album| {
                let artist = album
                    .artists
                    .front()
                    .map(|artist| artist.name.to_string())
                    .unwrap_or_default();
                Card {
                    kind,
                    id: album.id.clone(),
                    title: album.name.to_string().into(),
                    subtitle: format!("{} \u{2022} {artist}", album.release_year()).into(),
                    art: album.image(size, size).map(|image| image.url.clone()),
                }
            })
            .collect(),
        CardKind::Playlist => results
            .playlists
            .iter()
            .map(|playlist| Card {
                kind,
                id: playlist.id.clone(),
                title: playlist.name.to_string().into(),
                subtitle: format!("By {}", playlist.owner.display_name).into(),
                art: playlist.image(size, size).map(|image| image.url.clone()),
            })
            .collect(),
        CardKind::Show => results
            .shows
            .iter()
            .map(|show| Card {
                kind,
                id: show.id.clone(),
                title: show.name.to_string().into(),
                subtitle: show.publisher.to_string().into(),
                art: show.image(size, size).map(|image| image.url.clone()),
            })
            .collect(),
    }
}

/// Where a song's card goes: its album, or its first artist when the track
/// has no album. `None` for a track with neither.
fn track_route(track: &Track) -> Option<Route> {
    track
        .album
        .as_ref()
        .map(|album| Route::Album(album.id.clone()))
        .or_else(|| {
            track
                .artists
                .front()
                .map(|artist| Route::Artist(artist.id.clone()))
        })
}

/// The best match for the query. Spotify's Web API does not say which result
/// is "top", so the rule approximates its ranking. A result whose name equals
/// the query (case ignored) wins, by type: artist, then song, album, playlist,
/// show. Otherwise the first artist if its name contains the query, else the
/// first song, else the first album, playlist or show. Songs Spotify marks
/// unavailable (as `song_row` does) are never the top result.
fn top_result(results: &SearchResults, query: &str) -> Option<Top> {
    let query = query.trim().to_lowercase();
    let exact = |name: &str| name.trim().to_lowercase() == query;
    let artists = cards(results, CardKind::Artist);
    let albums = cards(results, CardKind::Album);
    let playlists = cards(results, CardKind::Playlist);
    let shows = cards(results, CardKind::Show);
    let tracks: Vec<(&Arc<Track>, Route)> = results
        .tracks
        .iter()
        .filter(|track| !track.is_unavailable())
        .filter_map(|track| Some((track, track_route(track)?)))
        .collect();
    let song = |(track, route): &(&Arc<Track>, Route)| Top::Track((*track).clone(), route.clone());
    let exact_card = |cards: &[Card]| cards.iter().find(|card| exact(&card.title)).cloned();

    if let Some(card) = exact_card(&artists) {
        return Some(Top::Card(card));
    }
    if let Some(found) = tracks.iter().find(|(track, _)| exact(&track.name)) {
        return Some(song(found));
    }
    if let Some(card) = [&albums, &playlists, &shows]
        .into_iter()
        .find_map(|cards| exact_card(cards))
    {
        return Some(Top::Card(card));
    }
    if let Some(card) = artists
        .first()
        .filter(|card| card.title.to_lowercase().contains(&query))
    {
        return Some(Top::Card(card.clone()));
    }
    if let Some(first) = tracks.first() {
        return Some(song(first));
    }
    [artists, albums, playlists, shows]
        .into_iter()
        .find_map(|cards| cards.into_iter().next())
        .map(Top::Card)
}

enum Top {
    Card(Card),
    /// A song, and the page its card opens.
    Track(Arc<Track>, Route),
}

fn track_uri(track: &Track) -> String {
    track
        .id
        .0
        .to_uri()
        .unwrap_or_else(|| format!("spotify:track:{}", track.id.0.to_base62()))
}

fn play_track(track: &Arc<Track>, cx: &mut gpui::App) {
    playback::remember_tracks([track.clone()], cx);
    playback::play(
        PlayRequest {
            context_uri: None,
            track_uris: vec![track_uri(track)],
            start_index: 0,
            shuffle: false,
        },
        cx,
    );
}

fn play_context(uri: String, cx: &mut gpui::App) {
    playback::play(
        PlayRequest {
            context_uri: Some(uri),
            track_uris: Vec::new(),
            start_index: 0,
            shuffle: false,
        },
        cx,
    );
}

fn duration_text(duration: Duration) -> String {
    let secs = duration.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// A stable colour for a tile, from its name.
fn tile_colour(name: &str) -> gpui::Hsla {
    let hash = name.bytes().fold(7u32, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(u32::from(byte))
    });
    hsla((hash % 360) as f32 / 360., 0.55, 0.38, 1.)
}

/// Covers by (url, size, round).
type CoverCache = HashMap<(Option<Arc<str>>, u32, bool), Entity<Cover>>;

pub struct SearchPage {
    query: Arc<str>,
    results: Option<Entity<Slot<SearchResults>>>,
    /// Present on the "Browse all" page only.
    categories: Option<Entity<Slot<Vector<BrowseCategory>>>>,
    /// Covers by (url, size, round), created the first time they are drawn.
    covers: CoverCache,
    _subscriptions: Vec<Subscription>,
}

impl SearchPage {
    pub fn new(query: &Arc<str>, cx: &mut Context<Self>) -> Self {
        cx.default_global::<SearchShared>();
        let query: Arc<str> = query.trim().into();
        // Only "Browse all" needs the categories.
        let categories = query
            .is_empty()
            .then(|| Loader::get::<Categories>("browse", cx));
        let mut subscriptions = Vec::new();
        if let Some(slot) = &categories {
            subscriptions.push(cx.observe(slot, |_, _, cx| cx.notify()));
        }
        let results = (!query.is_empty()).then(|| Loader::get::<SearchQuery>(&query, cx));
        if let Some(slot) = &results {
            subscriptions.push(cx.observe(slot, |this, _, cx| {
                this.remember(cx);
                cx.notify();
            }));
        }
        let page = Self {
            query,
            results,
            categories,
            covers: HashMap::new(),
            _subscriptions: subscriptions,
        };
        page.remember(cx);
        page
    }

    /// Keeps this page's results as the ones later pages show while loading,
    /// when this is the page being shown. A page that is only refreshing in
    /// the background (an older query in the history) must not replace what
    /// the user last saw.
    fn remember(&self, cx: &mut Context<Self>) {
        let current = matches!(
            Nav::global(cx).read(cx).current(),
            Route::Search(query) if query.trim() == &*self.query
        );
        if !current {
            return;
        }
        let value = self
            .results
            .as_ref()
            .and_then(|slot| slot.read(cx).value().cloned());
        if let Some(results) = value {
            cx.global_mut::<SearchShared>().last = Some(LastResults {
                query: self.query.clone(),
                results,
            });
        }
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        cx.global_mut::<SearchShared>().tab = tab;
        cx.notify();
    }

    fn cover(
        &mut self,
        url: &Option<Arc<str>>,
        size: f32,
        round: bool,
        cx: &mut Context<Self>,
    ) -> Entity<Cover> {
        let shape = if round {
            CoverShape::Round
        } else {
            CoverShape::Square
        };
        self.covers
            .entry((url.clone(), size as u32, round))
            .or_insert_with(|| cx.new(|cx| Cover::new(url.as_deref(), px(size), shape, cx)))
            .clone()
    }

    fn chips(&self, tab: Tab, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex().gap_2().flex_wrap().children(Tab::ALL.map(|chip| {
            let selected = chip == tab;
            div()
                .id(chip.label())
                .px_4()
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
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_tab(chip, cx)))
                .child(chip.label())
        }))
    }

    /// Art for a card, with the play button that shows on hover.
    fn card_art(
        &mut self,
        card: &Card,
        size: f32,
        group: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let art = self.cover(&card.art, size, card.round(), cx);
        let uri = card.context_uri();
        div()
            .relative()
            .flex_none()
            .child(art)
            .when_some(uri, |d, uri| {
                d.child(
                    div()
                        .id(SharedString::from(format!("{group}-play")))
                        .absolute()
                        .right(px(8.))
                        .bottom(px(8.))
                        .size(px(40.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(rgb(theme::ACCENT))
                        .text_color(rgb(0x000000))
                        .cursor_pointer()
                        .opacity(0.)
                        .group_hover(group, |style| style.opacity(1.))
                        .on_click(move |event: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            // Once per click, not again for a double click.
                            if event.click_count() == 1 {
                                play_context(uri.clone(), cx);
                            }
                        })
                        .child(Icon::new(IconName::Play).size_5()),
                )
            })
            .into_any_element()
    }

    /// One shelf or grid card.
    fn card(&mut self, id: &str, card: &Card, cx: &mut Context<Self>) -> AnyElement {
        let group = SharedString::from(format!("card-{id}-{}", card.id));
        let route = card.route();
        let art = self.card_art(card, CARD_ART, group.clone(), cx);
        v_flex()
            .id(group.clone())
            .group(group)
            .w(px(CARD_WIDTH))
            .flex_none()
            .p_2()
            .gap_2()
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::PANEL_HOVER)))
            .on_click(move |_, _, cx| nav::navigate(route.clone(), cx))
            .child(art)
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(15.))
                            .font_weight(FontWeight::BOLD)
                            .child(card.title.clone()),
                    )
                    .child(
                        div()
                            .max_h(px(36.))
                            .overflow_hidden()
                            .text_size(px(13.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(card.subtitle.clone()),
                    ),
            )
            .into_any_element()
    }

    /// A titled single row of cards, with "Show all" going to the type's tab.
    fn shelf(
        &mut self,
        title: &'static str,
        id: &'static str,
        items: Vec<Card>,
        tab: Tab,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if items.is_empty() {
            return None;
        }
        let cards: Vec<_> = items.iter().map(|item| self.card(id, item, cx)).collect();
        Some(
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(heading(title))
                        .child(
                            div()
                                .id(SharedString::from(format!("{id}-all")))
                                .cursor_pointer()
                                .text_size(px(13.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(theme::TEXT_MUTED))
                                .hover(|s| s.text_color(rgb(theme::TEXT)))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.set_tab(tab, cx);
                                }))
                                .child("Show all"),
                        ),
                )
                // One row; what does not fit is clipped.
                .child(
                    h_flex()
                        .w_full()
                        .overflow_hidden()
                        .items_start()
                        .children(cards),
                )
                .into_any_element(),
        )
    }

    fn grid(&mut self, id: &'static str, items: Vec<Card>, cx: &mut Context<Self>) -> AnyElement {
        let cards: Vec<_> = items.iter().map(|item| self.card(id, item, cx)).collect();
        h_flex()
            .w_full()
            .flex_wrap()
            .children(cards)
            .into_any_element()
    }

    /// One song row. A click plays just this song.
    fn song_row(
        &mut self,
        id: &str,
        index: usize,
        track: &Arc<Track>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let art_url = track
            .album
            .as_ref()
            .and_then(|album| album.image(80., 80.))
            .map(|image| image.url.clone());
        let art = self.cover(&art_url, 40., false, cx);
        let unavailable = track.is_unavailable();
        let playable = track.clone();
        h_flex()
            .id(SharedString::from(format!("song-{id}-{index}")))
            .w_full()
            .h(px(56.))
            .px_2()
            .gap_3()
            .items_center()
            .rounded(px(6.))
            .when(!unavailable, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(rgb(theme::PANEL_HOVER)))
                    .on_click(move |_, _, cx| play_track(&playable, cx))
            })
            .child(art)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(15.))
                            .text_color(rgb(if unavailable {
                                theme::TEXT_FAINT
                            } else {
                                theme::TEXT
                            }))
                            .child(track.name.to_string()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(track.artist_names()),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(13.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(duration_text(track.duration)),
            )
            .into_any_element()
    }

    fn song_list(
        &mut self,
        id: &str,
        tracks: impl Iterator<Item = Arc<Track>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows: Vec<_> = tracks
            .enumerate()
            .map(|(index, track)| self.song_row(id, index, &track, cx))
            .collect();
        v_flex().w_full().children(rows).into_any_element()
    }

    fn top_result_card(&mut self, top: Top, cx: &mut Context<Self>) -> AnyElement {
        type PlayFn = Box<dyn Fn(&mut gpui::App)>;
        let (art_url, round, title, kind, route, play): (_, _, _, _, _, Option<PlayFn>) = match top
        {
            Top::Card(card) => {
                let play = card.context_uri().map(|uri| {
                    Box::new(move |cx: &mut gpui::App| play_context(uri.clone(), cx)) as PlayFn
                });
                (
                    card.art.clone(),
                    card.round(),
                    card.title.to_string(),
                    card.type_label().to_string(),
                    card.route(),
                    play,
                )
            }
            Top::Track(track, route) => {
                let art = track
                    .album
                    .as_ref()
                    .and_then(|album| album.image(184., 184.))
                    .map(|image| image.url.clone());
                (
                    art,
                    false,
                    track.name.to_string(),
                    format!("Song \u{2022} {}", track.artist_names()),
                    route,
                    Some(Box::new(move |cx: &mut gpui::App| play_track(&track, cx)) as PlayFn),
                )
            }
        };
        let art = self.cover(&art_url, 92., round, cx);
        v_flex()
            .id("top-result")
            .group("top-result")
            .relative()
            .w_full()
            .p_5()
            .gap_4()
            .rounded(px(8.))
            .bg(rgb(theme::ELEVATED))
            .hover(|s| s.bg(rgb(theme::ELEVATED_HOVER)))
            .cursor_pointer()
            .on_click(move |_, _, cx| nav::navigate(route.clone(), cx))
            .child(art)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .max_h(px(72.))
                            .overflow_hidden()
                            .text_size(px(28.))
                            .font_weight(FontWeight::BOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(14.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(kind),
                    ),
            )
            .when_some(play, |d, play| {
                d.child(
                    div()
                        .id("top-result-play")
                        .absolute()
                        .right(px(16.))
                        .bottom(px(16.))
                        .size(px(48.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(rgb(theme::ACCENT))
                        .text_color(rgb(0x000000))
                        .cursor_pointer()
                        .opacity(0.)
                        .group_hover("top-result", |style| style.opacity(1.))
                        .on_click(move |event: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            // Once per click, not again for a double click.
                            if event.click_count() == 1 {
                                play(cx);
                            }
                        })
                        .child(Icon::new(IconName::Play).size_6()),
                )
            })
            .into_any_element()
    }

    /// The "All" tab: top result and songs side by side, then a shelf per type.
    /// `query` is the one `results` answer (not always this page's, while the
    /// last results stand in for a loading query).
    fn all_tab(
        &mut self,
        results: &SearchResults,
        query: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut sections: Vec<AnyElement> = Vec::new();
        let top = top_result(results, query);
        let songs = results.tracks.iter().take(4).cloned();
        let songs = self.song_list("all", songs, cx);
        // Wraps when the main view is too narrow for both side by side.
        let mut head = h_flex().w_full().gap_6().flex_wrap().items_start();
        if let Some(top) = top {
            let card = self.top_result_card(top, cx);
            head = head.child(
                v_flex()
                    .w(px(280.))
                    .flex_none()
                    .gap_2()
                    .child(heading("Top result"))
                    .child(card),
            );
        }
        if !results.tracks.is_empty() {
            head = head.child(
                v_flex()
                    .flex_1()
                    .min_w(px(260.))
                    .gap_2()
                    .child(heading("Songs"))
                    .child(songs),
            );
        }
        sections.push(head.into_any_element());
        for (title, id, kind, tab) in [
            ("Artists", "artists", CardKind::Artist, Tab::Artists),
            ("Albums", "albums", CardKind::Album, Tab::Albums),
            ("Playlists", "playlists", CardKind::Playlist, Tab::Playlists),
            ("Podcasts & Shows", "shows", CardKind::Show, Tab::Shows),
        ] {
            let items = cards(results, kind);
            sections.extend(self.shelf(title, id, items, tab, cx));
        }
        v_flex().gap_6().children(sections).into_any_element()
    }

    /// "Browse all": a grid of 4 columns of coloured tiles.
    fn browse_all(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let slot = self
            .categories
            .as_ref()
            .expect("Browse all has categories")
            .read(cx);
        let categories: Option<Vec<BrowseCategory>> =
            slot.value().map(|list| list.iter().cloned().collect());
        let loading = categories.is_none() && slot.error().is_none();

        // (name, colour, art url): from Spotify's categories, or the built-in
        // list when the call is not available.
        let tiles: Vec<(String, gpui::Hsla, Option<Arc<str>>)> = match categories {
            Some(list) if !list.is_empty() => list
                .iter()
                .map(|category| {
                    (
                        category.name.to_string(),
                        tile_colour(&category.id),
                        category.icons.first().map(|icon| icon.url.clone()),
                    )
                })
                .collect(),
            _ if loading => Vec::new(),
            _ => GENRES
                .iter()
                .map(|(name, colour)| ((*name).to_string(), rgb(*colour).into(), None))
                .collect(),
        };

        let tiles: Vec<_> = tiles
            .into_iter()
            .enumerate()
            .map(|(index, (name, colour, art))| {
                let art = art.is_some().then(|| self.cover(&art, 72., false, cx));
                let query: Arc<str> = name.as_str().into();
                div()
                    .id(("browse-tile", index))
                    .relative()
                    .h(px(120.))
                    .min_w_0()
                    .overflow_hidden()
                    .rounded(px(8.))
                    .bg(colour)
                    .cursor_pointer()
                    .on_click(move |_, _, cx| nav::navigate(Route::Search(query.clone()), cx))
                    .child(
                        div()
                            .absolute()
                            .top(px(14.))
                            .left(px(14.))
                            .right(px(if art.is_some() { 62. } else { 14. }))
                            .text_size(px(20.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT))
                            .child(name),
                    )
                    .when_some(art, |d, art| {
                        d.child(div().absolute().right(px(-8.)).bottom(px(-6.)).child(art))
                    })
            })
            .collect();

        v_flex()
            .gap_4()
            .child(heading("Browse all"))
            .when(loading, |d| {
                d.child(
                    div()
                        .text_size(px(14.))
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("Loading\u{2026}"),
                )
            })
            .child(div().grid().grid_cols(4).gap_4().children(tiles))
            .into_any_element()
    }

    fn message(text: impl Into<SharedString>) -> AnyElement {
        div()
            .py_4()
            .text_size(px(15.))
            .text_color(rgb(theme::TEXT_MUTED))
            .child(text.into())
            .into_any_element()
    }
}

fn heading(text: &'static str) -> impl IntoElement {
    div()
        .text_size(px(22.))
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(theme::TEXT))
        .child(text)
}

impl PageView for SearchPage {
    fn activate(&mut self, cx: &mut Context<Self>) {
        // Refreshes in the background if stale; what is shown stays.
        if self.query.is_empty() {
            Loader::get::<Categories>("browse", cx);
        } else {
            Loader::get::<SearchQuery>(&self.query, cx);
            // Back on this page: its results are the newest the user saw.
            self.remember(cx);
        }
    }
}

impl Render for SearchPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = cx.global::<SearchShared>().tab;

        let body: AnyElement = if self.query.is_empty() {
            self.browse_all(cx)
        } else {
            let slot = self.results.as_ref().expect("a query has a slot").read(cx);
            let own = slot.value().cloned();
            let error = slot.error().map(ToString::to_string);
            let loading = slot.is_loading();
            // Until this query's results arrive, keep showing the last ones,
            // with the query they belong to.
            let stale = own.is_none();
            let shown: Option<(Arc<str>, SearchResults)> = match own {
                Some(results) => Some((self.query.clone(), results)),
                None => cx
                    .global::<SearchShared>()
                    .last
                    .clone()
                    .map(|last| (last.query, last.results)),
            };

            let note = match (stale, loading, error) {
                (true, _, Some(err)) => Some(format!("Search failed: {err}")),
                (true, true, None) => Some(format!(
                    "Searching for \u{201c}{}\u{201d}\u{2026}",
                    self.query
                )),
                _ => None,
            };
            let content: AnyElement = match shown {
                None => Self::message(note.clone().unwrap_or_default()),
                // Old results with nothing in them say nothing about this query.
                Some((_, results)) if results.is_empty() && stale => div().into_any_element(),
                Some((_, results)) if results.is_empty() => Self::message(format!(
                    "No results found for \u{201c}{}\u{201d}. Check the spelling or try different keywords.",
                    self.query
                )),
                Some((query, results)) => match tab {
                    Tab::All => self.all_tab(&results, &query, cx),
                    Tab::Songs => self.song_list("songs", results.tracks.iter().cloned(), cx),
                    Tab::Playlists => {
                        self.grid("playlists", cards(&results, CardKind::Playlist), cx)
                    }
                    Tab::Albums => self.grid("albums", cards(&results, CardKind::Album), cx),
                    Tab::Artists => self.grid("artists", cards(&results, CardKind::Artist), cx),
                    Tab::Shows => self.grid("shows", cards(&results, CardKind::Show), cx),
                },
            };
            v_flex()
                .gap_5()
                .child(self.chips(tab, cx))
                .when_some(note.filter(|_| stale), |d, note| {
                    d.child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(note),
                    )
                })
                // Old results stay, dimmed, while the new query loads.
                .child(div().when(stale, |d| d.opacity(0.5)).child(content))
                .into_any_element()
        };

        div()
            .id("search-scroll")
            .size_full()
            .overflow_y_scroll()
            .p_6()
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_show_minutes_and_padded_seconds() {
        assert_eq!(duration_text(Duration::from_secs(61)), "1:01");
        assert_eq!(duration_text(Duration::from_secs(600)), "10:00");
    }

    fn artist(name: &str) -> rustify_model::Artist {
        rustify_model::Artist {
            id: name.into(),
            name: name.into(),
            images: Vector::new(),
        }
    }

    fn album(name: &str) -> Arc<rustify_model::Album> {
        Arc::new(rustify_model::Album {
            id: name.into(),
            name: name.into(),
            album_type: rustify_model::AlbumType::Album,
            images: Vector::new(),
            artists: Vector::new(),
            copyrights: Vector::new(),
            label: "".into(),
            tracks: Vector::new(),
            release_date: None,
            release_date_precision: None,
        })
    }

    fn playlist(name: &str) -> rustify_model::Playlist {
        rustify_model::Playlist {
            id: name.into(),
            name: name.into(),
            images: None,
            description: "".into(),
            track_count: None,
            owner: rustify_model::PublicUser {
                display_name: "owner".into(),
                id: "owner".into(),
            },
            collaborative: false,
            public: None,
        }
    }

    fn show(name: &str) -> Arc<rustify_model::Show> {
        Arc::new(rustify_model::Show {
            id: name.into(),
            name: name.into(),
            images: Vector::new(),
            publisher: "".into(),
            description: "".into(),
            total_episodes: None,
        })
    }

    /// A song with an album (its id is the name) and one artist.
    fn track(name: &str) -> Track {
        Track {
            id: Default::default(),
            name: name.into(),
            album: Some(rustify_model::AlbumLink {
                id: format!("album-of-{name}").into(),
                name: "album".into(),
                images: Vector::new(),
            }),
            artists: Vector::unit(rustify_model::ArtistLink {
                id: format!("artist-of-{name}").into(),
                name: "artist".into(),
            }),
            duration: Duration::from_secs(1),
            disc_number: 1,
            track_number: 1,
            explicit: false,
            is_local: false,
            local_path: None,
            is_playable: None,
            popularity: None,
            track_pos: 0,
            lyrics: None,
        }
    }

    fn results(
        artists: &[&str],
        tracks: Vec<Track>,
        albums: &[&str],
        playlists: &[&str],
        shows: &[&str],
    ) -> SearchResults {
        SearchResults {
            query: "".into(),
            topic: None,
            artists: artists.iter().map(|name| artist(name)).collect(),
            albums: albums.iter().map(|name| album(name)).collect(),
            tracks: tracks.into_iter().map(Arc::new).collect(),
            playlists: playlists.iter().map(|name| playlist(name)).collect(),
            shows: shows.iter().map(|name| show(name)).collect(),
        }
    }

    /// "type:title", and for songs also where the card opens.
    fn describe(top: Option<Top>) -> String {
        match top {
            None => "none".to_string(),
            Some(Top::Card(card)) => format!("{}:{}", card.type_label(), card.title),
            Some(Top::Track(track, route)) => format!("song:{}:{route:?}", track.name),
        }
    }

    #[test]
    fn exact_name_matches_win_by_type() {
        let all = results(
            &["Muse"],
            vec![track("muse")],
            &["MUSE"],
            &["muse"],
            &["muse"],
        );
        assert_eq!(describe(top_result(&all, " muse ")), "Artist:Muse");
        let no_artist = results(&[], vec![track("muse")], &["MUSE"], &["muse"], &["muse"]);
        assert!(describe(top_result(&no_artist, "muse")).starts_with("song:muse:"));
        let no_song = results(&[], vec![], &["MUSE"], &["muse"], &["muse"]);
        assert_eq!(describe(top_result(&no_song, "muse")), "Album:MUSE");
        let playlist_show = results(&[], vec![], &[], &["muse"], &["muse"]);
        assert_eq!(
            describe(top_result(&playlist_show, "muse")),
            "Playlist:muse"
        );
        let only_show = results(&[], vec![], &[], &[], &["muse"]);
        assert_eq!(describe(top_result(&only_show, "muse")), "Podcast:muse");
    }

    #[test]
    fn without_an_exact_match_a_matching_first_artist_beats_songs() {
        let found = results(
            &["Taylor Swift"],
            vec![track("Shake It Off")],
            &[],
            &[],
            &[],
        );
        assert_eq!(
            describe(top_result(&found, "taylor")),
            "Artist:Taylor Swift"
        );
        // Only the first artist counts, and only if it contains the query.
        let other = results(
            &["Someone Else", "Taylor Swift"],
            vec![track("Shake It Off")],
            &[],
            &[],
            &[],
        );
        assert!(describe(top_result(&other, "taylor")).starts_with("song:Shake It Off:"));
    }

    #[test]
    fn unavailable_songs_are_never_the_top_result() {
        let mut gone = track("blue");
        gone.is_playable = Some(false);
        let mut found = results(&[], vec![gone, track("blues")], &[], &[], &[]);
        assert!(describe(top_result(&found, "blue")).starts_with("song:blues:"));
        // With nothing else available the next type is used.
        found.tracks = Vector::unit(Arc::new({
            let mut gone = track("blue");
            gone.is_playable = Some(false);
            gone
        }));
        found.albums = Vector::unit(album("Other"));
        assert_eq!(describe(top_result(&found, "blue")), "Album:Other");
    }

    #[test]
    fn a_song_without_an_album_opens_its_artist() {
        let mut single = track("blue");
        single.album = None;
        let found = results(&[], vec![single.clone()], &[], &[], &[]);
        assert_eq!(
            describe(top_result(&found, "blue")),
            format!("song:blue:{:?}", Route::Artist("artist-of-blue".into()))
        );
        // No album and no artist: nothing to open, so not a candidate.
        single.artists = Vector::new();
        let found = results(&[], vec![single], &[], &[], &[]);
        assert_eq!(describe(top_result(&found, "blue")), "none");
    }

    #[test]
    fn only_albums_and_playlists_can_be_played_from_a_card() {
        let all = results(&["a"], vec![], &["b"], &["c"], &["d"]);
        let uri = |kind| cards(&all, kind)[0].context_uri();
        assert_eq!(uri(CardKind::Artist), None);
        assert_eq!(uri(CardKind::Show), None);
        assert_eq!(uri(CardKind::Album).as_deref(), Some("spotify:album:b"));
        assert_eq!(
            uri(CardKind::Playlist).as_deref(),
            Some("spotify:playlist:c")
        );
    }

    #[test]
    fn tile_colours_are_stable_per_name() {
        assert_eq!(tile_colour("pop"), tile_colour("pop"));
        assert_ne!(tile_colour("pop"), tile_colour("rock"));
    }
}
