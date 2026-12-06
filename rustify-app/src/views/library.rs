//! The "Your Library" panel on the left.
//!
//! Lists Liked Songs, the user's playlists, saved albums, followed artists and
//! saved podcasts (each loaded through the `Loader`), with filter chips, a text
//! filter, sorting and three views (list, compact, grid). The list is
//! virtualised with `uniform_list`: only the visible rows are built, and a row's
//! cover is created (and its image fetched) the first time the row is drawn.
//!
//! The panel owns its width ([`Layout`]): normal, a collapsed icon rail, or
//! wide. `RustifyApp` puts it in a wrapper that has no width of its own.

use std::{collections::HashMap, ops::Range, sync::Arc};

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, UniformListScrollHandle, Window,
    div, linear_color_stop, linear_gradient, prelude::FluentBuilder as _, px, rgb, rgba,
    uniform_list,
};
use gpui_component::{
    Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit_assets::IconName;
use im::Vector;
use rustify_model::{Album, Artist, Playlist, Show, error::Error};
use rustify_services::webapi::WebApi;

use super::{
    library_data::{self, Chip, Item, Kind, Sort, ViewMode},
    playlist::PlaylistDetail,
};
use crate::{
    backend::Backend,
    images::{Cover, CoverShape},
    loader::{Loader, Resource, Slot},
    nav::{self, Nav, Route},
    playback::{self, PlayRequest},
    theme,
};

/// The current user's playlists, as the library lists them. Key: `"me"`.
pub struct MyPlaylists;

impl Resource for MyPlaylists {
    type Value = Vector<Playlist>;

    fn fetch(_key: &str) -> Result<Self::Value, Error> {
        WebApi::global().get_playlists()
    }
}

/// The user's saved albums. Key: `"me"`.
pub struct SavedAlbums;

impl Resource for SavedAlbums {
    type Value = Vector<Arc<Album>>;

    fn fetch(_key: &str) -> Result<Self::Value, Error> {
        WebApi::global().get_saved_albums()
    }
}

/// The artists the user follows. Key: `"me"`.
pub struct FollowedArtists;

impl Resource for FollowedArtists {
    type Value = Vector<Artist>;

    fn fetch(_key: &str) -> Result<Self::Value, Error> {
        WebApi::global().get_followed_artists()
    }
}

/// The user's saved podcasts. Key: `"me"`.
pub struct SavedShows;

impl Resource for SavedShows {
    type Value = Vector<Arc<Show>>;

    fn fetch(_key: &str) -> Result<Self::Value, Error> {
        WebApi::global().get_saved_shows()
    }
}

/// How wide the panel is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Normal,
    /// Icon-only rail.
    Rail,
    /// Wider than normal; the main view shrinks to make room.
    Wide,
}

impl Layout {
    fn width(self) -> gpui::Pixels {
        match self {
            Layout::Normal => theme::SIDE_PANEL_WIDTH,
            Layout::Rail => theme::LIBRARY_RAIL_WIDTH,
            Layout::Wide => theme::LIBRARY_WIDE_WIDTH,
        }
    }
}

/// Row heights. The uniform list needs every row the same height.
const LIST_ROW: f32 = 64.;
const COMPACT_ROW: f32 = 36.;
/// Under a grid tile: the gap, two text lines and the row padding.
const GRID_TEXT: f32 = 48.;
const GRID_GAP: f32 = 4.;
/// Horizontal padding of the list area, each side.
const LIST_PAD: f32 = 8.;

/// Covers by (url, size, round).
type CoverCache = HashMap<(Option<Arc<str>>, u32, bool), Entity<Cover>>;

/// The four loads behind the list. They only exist when signed in: without a
/// token every one of them would just fail.
struct Sources {
    playlists: Entity<Slot<Vector<Playlist>>>,
    albums: Entity<Slot<Vector<Arc<Album>>>>,
    artists: Entity<Slot<Vector<Artist>>>,
    shows: Entity<Slot<Vector<Arc<Show>>>>,
}

pub struct Library {
    /// `None` when not signed in.
    sources: Option<Sources>,
    nav: Entity<Nav>,
    /// Everything loaded so far, Liked Songs first.
    items: Vec<Item>,
    /// Indices into `items` that pass the chip/filter, in display order.
    visible: Vec<usize>,
    chip: Option<Chip>,
    sort: Sort,
    view: ViewMode,
    layout: Layout,
    /// The text typed in the library search.
    filter: String,
    search_open: bool,
    /// Built when the magnifier is first clicked (it needs a `Window`).
    search: Option<Entity<InputState>>,
    /// Covers by (url, size, round), created as rows scroll into view.
    covers: CoverCache,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl Library {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let sources = cx.global::<Backend>().is_signed_in().then(|| Sources {
            playlists: Loader::get::<MyPlaylists>("me", cx),
            albums: Loader::get::<SavedAlbums>("me", cx),
            artists: Loader::get::<FollowedArtists>("me", cx),
            shows: Loader::get::<SavedShows>("me", cx),
        });
        let nav = Nav::global(cx);
        let mut subscriptions = vec![
            // Redraw to move the selection highlight.
            cx.observe(&nav, |_, _, cx| cx.notify()),
        ];
        if let Some(sources) = &sources {
            subscriptions.push(cx.observe(&sources.playlists, |this, _, cx| this.rebuild(cx)));
            subscriptions.push(cx.observe(&sources.albums, |this, _, cx| this.rebuild(cx)));
            subscriptions.push(cx.observe(&sources.artists, |this, _, cx| this.rebuild(cx)));
            subscriptions.push(cx.observe(&sources.shows, |this, _, cx| this.rebuild(cx)));
        }
        let mut library = Self {
            sources,
            nav,
            items: Vec::new(),
            visible: Vec::new(),
            chip: None,
            sort: Sort::Recents,
            view: ViewMode::List,
            layout: Layout::Normal,
            filter: String::new(),
            search_open: false,
            search: None,
            covers: HashMap::new(),
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        library.rebuild(cx);
        library
    }

    /// Rebuilds the item list from the loaded slots, after any of them changed.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let Some(sources) = &self.sources else {
            return;
        };
        let playlists = sources.playlists.read(cx).value().cloned();
        let albums = sources.albums.read(cx).value().cloned();
        let artists = sources.artists.read(cx).value().cloned();
        let shows = sources.shows.read(cx).value().cloned();
        // A playlist page can open instantly with what the list already has.
        for playlist in playlists.iter().flatten() {
            Loader::seed::<PlaylistDetail>(&playlist.id, playlist.clone(), cx);
        }
        self.items = library_data::build_items(
            playlists.as_ref(),
            albums.as_ref(),
            artists.as_ref(),
            shows.as_ref(),
        );
        self.refilter(cx);
    }

    /// Recomputes which rows show, after the chip, filter, sort or layout
    /// changed. The collapsed rail hides the chip and filter controls, so it
    /// shows everything.
    fn refilter(&mut self, cx: &mut Context<Self>) {
        self.visible = if self.layout == Layout::Rail {
            library_data::visible(&self.items, None, "", self.sort)
        } else {
            library_data::visible(&self.items, self.chip, &self.filter, self.sort)
        };
        cx.notify();
    }

    fn scroll_to_top(&self) {
        self.scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
    }

    fn toggle_chip(&mut self, chip: Chip, cx: &mut Context<Self>) {
        self.chip = if self.chip == Some(chip) {
            None
        } else {
            Some(chip)
        };
        self.scroll_to_top();
        self.refilter(cx);
    }

    fn set_sort(&mut self, sort: Sort, cx: &mut Context<Self>) {
        self.sort = sort;
        self.scroll_to_top();
        self.refilter(cx);
    }

    fn set_view(&mut self, view: ViewMode, cx: &mut Context<Self>) {
        self.view = view;
        self.scroll_to_top();
        cx.notify();
    }

    fn set_layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        let rail_changed = (layout == Layout::Rail) != (self.layout == Layout::Rail);
        self.layout = layout;
        if rail_changed {
            // The rail lists a different set of rows.
            self.scroll_to_top();
            self.refilter(cx);
        } else {
            cx.notify();
        }
    }

    /// Shows the library search field and focuses it.
    fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = match &self.search {
            Some(input) => input.clone(),
            None => {
                let input =
                    cx.new(|cx| InputState::new(window, cx).placeholder("Search in Your Library"));
                self._subscriptions.push(cx.subscribe_in(
                    &input,
                    window,
                    |this, input, event: &InputEvent, _, cx| match event {
                        InputEvent::Change => {
                            this.filter = input.read(cx).value().to_string();
                            this.scroll_to_top();
                            this.refilter(cx);
                        }
                        // Leaving the field empty puts the magnifier back.
                        InputEvent::Blur if this.filter.is_empty() => {
                            this.search_open = false;
                            cx.notify();
                        }
                        _ => {}
                    },
                ));
                self.search = Some(input.clone());
                input
            }
        };
        self.search_open = true;
        input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// The cover for `url`, created (and so fetched) on first use.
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

    /// Art for `item` at `size`, with the play button that appears on hover.
    fn art(
        &mut self,
        item: &Item,
        size: f32,
        group: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let round = item.kind == Kind::Artist;
        let base: AnyElement = if item.kind == Kind::Liked {
            div()
                .size(px(size))
                .flex_none()
                .rounded(px(4.))
                .flex()
                .items_center()
                .justify_center()
                .bg(linear_gradient(
                    135.,
                    linear_color_stop(rgb(theme::LIKED_GRADIENT.0), 0.),
                    linear_color_stop(rgb(theme::LIKED_GRADIENT.1), 1.),
                ))
                .child(
                    Icon::new(IconName::Heart)
                        .size_5()
                        .text_color(rgb(theme::TEXT)),
                )
                .into_any_element()
        } else {
            self.cover(&item.art, size, round, cx).into_any_element()
        };
        let Some(uri) = item.context_uri() else {
            return base;
        };
        let overlay = div()
            .id(SharedString::from(format!("{group}-play")))
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .when(round, |d| d.rounded_full())
            .when(!round, |d| d.rounded(px(4.)))
            .bg(rgba(0x0000_00a0))
            .text_color(rgb(theme::TEXT))
            .cursor_pointer()
            .opacity(0.)
            .group_hover(group, |style| style.opacity(1.))
            .on_click(move |event: &ClickEvent, _, cx| {
                // Do not also open the row.
                cx.stop_propagation();
                // One play per click: the second click of a double click
                // must not restart it.
                if event.click_count() == 1 {
                    play_context(uri.clone(), cx);
                }
            })
            .child(Icon::new(IconName::Play).size(px((size * 0.4).min(22.))));
        div()
            .relative()
            .flex_none()
            .child(base)
            .child(overlay)
            .into_any_element()
    }

    /// One row of the list view or the compact view.
    fn list_row(
        &mut self,
        index: usize,
        item: &Item,
        selected: bool,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group = SharedString::from(format!("library-row-{index}"));
        let route = item.route();
        let title_color = rgb(if selected { theme::ACCENT } else { theme::TEXT });
        let row = h_flex()
            .id(("library-row", index))
            .group(group.clone())
            .w_full()
            .px_2()
            .gap_3()
            .items_center()
            .rounded(px(6.))
            .cursor_pointer()
            .when(selected, |d| d.bg(rgb(theme::PANEL_HOVER)))
            .hover(|s| s.bg(rgb(theme::PANEL_HOVER)))
            .on_click(open_or_play(route, item.context_uri()));
        if compact {
            return row
                .h(px(COMPACT_ROW))
                .gap_2()
                .child(
                    div()
                        .truncate()
                        .flex_shrink(1.)
                        .text_size(px(14.))
                        .text_color(title_color)
                        .child(item.title.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .flex_shrink_0()
                        .max_w(px(110.))
                        .text_size(px(12.))
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(item.subtitle.clone()),
                )
                .into_any_element();
        }
        let art = self.art(item, f32::from(theme::LIBRARY_ART), group, cx);
        row.h(px(LIST_ROW))
            .child(art)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(15.))
                            .text_color(title_color)
                            .child(item.title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(item.subtitle.clone()),
                    ),
            )
            .into_any_element()
    }

    /// One tile of the grid view.
    fn grid_tile(
        &mut self,
        index: usize,
        item: &Item,
        tile: f32,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group = SharedString::from(format!("library-tile-{index}"));
        let route = item.route();
        let art = self.art(item, tile, group.clone(), cx);
        v_flex()
            .id(("library-tile", index))
            .group(group)
            .w(px(tile))
            .flex_none()
            .gap_1()
            .rounded(px(6.))
            .cursor_pointer()
            .on_click(open_or_play(route, item.context_uri()))
            .child(art)
            .child(
                div()
                    .truncate()
                    .text_size(px(13.))
                    .text_color(rgb(if selected { theme::ACCENT } else { theme::TEXT }))
                    .child(item.title.clone()),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(item.subtitle.clone()),
            )
            .into_any_element()
    }

    /// One row of the icon-only rail.
    fn rail_row(
        &mut self,
        index: usize,
        item: &Item,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group = SharedString::from(format!("library-rail-{index}"));
        let route = item.route();
        let title = item.title.clone();
        let art = self.art(item, f32::from(theme::LIBRARY_ART), group.clone(), cx);
        h_flex()
            .id(("library-rail", index))
            .group(group)
            .w_full()
            .h(px(LIST_ROW))
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .when(selected, |d| d.bg(rgb(theme::PANEL_HOVER)))
            .hover(|s| s.bg(rgb(theme::PANEL_HOVER)))
            .tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
            .on_click(open_or_play(route, item.context_uri()))
            .child(art)
            .into_any_element()
    }

    /// Grid columns and tile size for the current width.
    fn grid_metrics(&self) -> (usize, f32) {
        let inner = f32::from(self.layout.width()) - 2. * LIST_PAD;
        let columns = ((inner / 100.) as usize).max(3);
        let tile = ((inner - GRID_GAP * (columns - 1) as f32) / columns as f32).floor();
        (columns, tile)
    }

    /// The rows of the uniform list, for the visible range.
    fn rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let current = self.nav.read(cx).current().clone();
        let selected = |item: &Item| current == item.route();
        let mut rows = Vec::new();
        if self.layout == Layout::Rail {
            for index in range {
                let item = self.items[self.visible[index]].clone();
                rows.push(self.rail_row(index, &item, selected(&item), cx));
            }
        } else if self.view == ViewMode::Grid {
            let (columns, tile) = self.grid_metrics();
            for row in range {
                let first = row * columns;
                let last = (first + columns).min(self.visible.len());
                let mut tiles = Vec::new();
                for index in first..last {
                    let item = self.items[self.visible[index]].clone();
                    tiles.push(self.grid_tile(index, &item, tile, selected(&item), cx));
                }
                rows.push(
                    h_flex()
                        .h(px(tile + GRID_TEXT))
                        .w_full()
                        .gap(px(GRID_GAP))
                        .items_start()
                        .children(tiles)
                        .into_any_element(),
                );
            }
        } else {
            let compact = self.view == ViewMode::Compact;
            for index in range {
                let item = self.items[self.visible[index]].clone();
                rows.push(self.list_row(index, &item, selected(&item), compact, cx));
            }
        }
        rows
    }

    /// Number of uniform-list rows (a grid row holds several items).
    fn row_count(&self) -> usize {
        if self.layout != Layout::Rail && self.view == ViewMode::Grid {
            self.visible.len().div_ceil(self.grid_metrics().0)
        } else {
            self.visible.len()
        }
    }

    /// The message under the list: still loading, or what failed to load.
    /// Only the sources the current chip shows count; the collapsed rail shows
    /// everything.
    fn footer(&self, cx: &Context<Self>) -> Option<String> {
        let sources = self.sources.as_ref()?;
        let chip = if self.layout == Layout::Rail {
            None
        } else {
            self.chip
        };
        let in_view = |kind: Chip| chip.is_none_or(|chip| chip == kind);
        let mut problems = Vec::new();
        let mut loading = false;
        let mut check = |name: &str,
                         in_view: bool,
                         say_error: bool,
                         error: Option<String>,
                         empty: bool,
                         busy: bool| {
            if !in_view || !empty {
                return;
            }
            if busy {
                loading = true;
            } else if let (true, Some(err)) = (say_error, error) {
                problems.push(format!("Could not load {name}: {err}"));
            }
        };
        let playlists = sources.playlists.read(cx);
        check(
            "playlists",
            in_view(Chip::Playlists),
            true,
            playlists.error().map(ToString::to_string),
            playlists.value().is_none(),
            playlists.is_loading(),
        );
        let albums = sources.albums.read(cx);
        check(
            "albums",
            in_view(Chip::Albums),
            true,
            albums.error().map(ToString::to_string),
            albums.value().is_none(),
            albums.is_loading(),
        );
        let shows = sources.shows.read(cx);
        check(
            "podcasts",
            in_view(Chip::Podcasts),
            true,
            shows.error().map(ToString::to_string),
            shows.value().is_none(),
            shows.is_loading(),
        );
        // The mixed view quietly leaves out artists when Spotify refuses the
        // followed-artists call; only the Artists chip says so.
        let artists = sources.artists.read(cx);
        check(
            "followed artists",
            in_view(Chip::Artists),
            chip == Some(Chip::Artists),
            artists.error().map(ToString::to_string),
            artists.value().is_none(),
            artists.is_loading(),
        );
        if loading {
            Some("Loading\u{2026}".to_string())
        } else {
            problems.into_iter().next()
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rail = self.layout == Layout::Rail;
        let toggle = Button::new("library-collapse")
            .ghost()
            .icon(Icon::new(if rail {
                IconName::PanelLeftOpen
            } else {
                IconName::Library
            }))
            .tooltip(if rail {
                "Expand Your Library"
            } else {
                "Collapse Your Library"
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_layout(if rail { Layout::Normal } else { Layout::Rail }, cx);
            }));
        let create = Button::new("library-create")
            .small()
            .rounded_full()
            .icon(Icon::new(IconName::Plus))
            .when(!rail, |b| b.label("Create"))
            .dropdown_menu(|menu, _, _| {
                menu.min_w(px(240.))
                    // Rustify never writes to the user's library, so creating
                    // is shown but cannot be used.
                    .item(
                        PopupMenuItem::new("Playlist")
                            .icon(Icon::new(IconName::ListMusic))
                            .disabled(true),
                    )
                    .item(PopupMenuItem::separator())
                    .item(PopupMenuItem::label(
                        "Creating playlists is not available yet",
                    ))
            });
        if rail {
            return v_flex()
                .items_center()
                .gap_2()
                .pt_3()
                .pb_2()
                .child(toggle)
                .child(create)
                .into_any_element();
        }
        let wide = self.layout == Layout::Wide;
        h_flex()
            .px_3()
            .pt_3()
            .pb_2()
            .gap_2()
            .items_center()
            .child(toggle)
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .text_size(px(16.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Your Library"),
            )
            .child(create)
            .child(
                Button::new("library-expand")
                    .ghost()
                    .icon(Icon::new(if wide {
                        IconName::Minimize
                    } else {
                        IconName::Maximize
                    }))
                    .tooltip(if wide {
                        "Shrink Your Library"
                    } else {
                        "Make Your Library wider"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_layout(if wide { Layout::Normal } else { Layout::Wide }, cx);
                    })),
            )
            .into_any_element()
    }

    fn chips(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let chip_button = |chip: Chip, selected: bool, cx: &mut Context<Self>| {
            div()
                .id(chip.label())
                .px_2()
                .h(px(32.))
                .flex()
                .flex_none()
                .items_center()
                .rounded_full()
                .cursor_pointer()
                .text_size(px(13.))
                .when(selected, |d| {
                    d.bg(rgb(theme::TEXT)).text_color(rgb(0x000000))
                })
                .when(!selected, |d| {
                    d.bg(rgb(theme::ELEVATED))
                        .text_color(rgb(theme::TEXT))
                        .hover(|s| s.bg(rgb(theme::ELEVATED_HOVER)))
                })
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_chip(chip, cx)),
                )
                .child(chip.label())
        };
        let row = h_flex().px_3().pb_2().gap_1().items_center();
        match self.chip {
            // The chosen chip is shown alone, with an × that clears it.
            Some(chip) => row
                .child(
                    div()
                        .id("library-chip-clear")
                        .size(px(32.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(rgb(theme::ELEVATED))
                        .hover(|s| s.bg(rgb(theme::ELEVATED_HOVER)))
                        .cursor_pointer()
                        .tooltip(|window, cx| Tooltip::new("Clear filter").build(window, cx))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toggle_chip(chip, cx);
                        }))
                        .child(Icon::new(IconName::Close).size_4()),
                )
                .child(chip_button(chip, true, cx))
                .into_any_element(),
            None => row
                .children(Chip::ALL.map(|chip| chip_button(chip, false, cx)))
                .into_any_element(),
        }
    }

    /// The row with the library search and the sort/view menu.
    fn tools(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let (sort, view) = (self.sort, self.view);
        let sort_button = Button::new("library-sort")
            .ghost()
            .small()
            .icon(Icon::new(IconName::Menu))
            .when(!self.search_open, |b| b.label(sort.label()))
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu.min_w(px(200.)).item(PopupMenuItem::label("Sort by"));
                for option in Sort::ALL {
                    let this = this.clone();
                    menu = menu.item(
                        PopupMenuItem::new(option.label())
                            .checked(option == sort)
                            .on_click(move |_, _, cx| {
                                this.update(cx, |library, cx| library.set_sort(option, cx))
                                    .ok();
                            }),
                    );
                }
                menu = menu
                    .item(PopupMenuItem::separator())
                    .item(PopupMenuItem::label("View as"));
                for option in ViewMode::ALL {
                    let this = this.clone();
                    menu = menu.item(
                        PopupMenuItem::new(option.label())
                            .checked(option == view)
                            .on_click(move |_, _, cx| {
                                this.update(cx, |library, cx| library.set_view(option, cx))
                                    .ok();
                            }),
                    );
                }
                menu
            });

        let search: AnyElement = match (&self.search, self.search_open) {
            (Some(input), true) => div()
                .flex_1()
                .min_w_0()
                .h(px(32.))
                .rounded(px(6.))
                .bg(rgb(theme::ELEVATED))
                .child(
                    Input::new(input)
                        .small()
                        .appearance(false)
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).size_4()),
                )
                .into_any_element(),
            _ => Button::new("library-search")
                .ghost()
                .icon(Icon::new(IconName::Search))
                .tooltip("Search in Your Library")
                .on_click(cx.listener(|this, _, window, cx| this.open_search(window, cx)))
                .into_any_element(),
        };
        h_flex()
            .px_3()
            .pb_1()
            .gap_1()
            .items_center()
            .when(!self.search_open, |d| d.justify_between())
            .child(search)
            .child(sort_button)
    }

    /// The message that replaces the list when there is nothing to list.
    fn status(text: impl Into<SharedString>) -> AnyElement {
        div()
            .px_4()
            .py_4()
            .text_size(px(14.))
            .text_color(rgb(theme::TEXT_MUTED))
            .child(text.into())
            .into_any_element()
    }
}

impl Render for Library {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rail = self.layout == Layout::Rail;
        let footer = self.footer(cx);

        // Only Liked Songs left (or nothing): the filter matched nothing, or
        // the chosen kind has no rows (yet).
        let empty = self.visible.is_empty();
        let body: AnyElement = if self.sources.is_none() {
            Self::status("Not signed in. Log in with the Rustify (druid) app first.")
        } else if empty && !rail {
            // Still loading, or a load failed: say that instead of "none yet".
            if let Some(text) = &footer {
                Self::status(text.clone())
            } else if self.filter.trim().is_empty() {
                Self::status(match self.chip {
                    Some(chip) => format!("No {} yet", chip.label().to_lowercase()),
                    None => "Nothing in your library yet".to_string(),
                })
            } else {
                Self::status(format!(
                    "No results for \u{201c}{}\u{201d}",
                    self.filter.trim()
                ))
            }
        } else {
            let list = uniform_list(
                "library-list",
                self.row_count(),
                cx.processor(|this, range: Range<usize>, _, cx| this.rows(range, cx)),
            )
            .track_scroll(&self.scroll)
            .size_full();
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .px(px(LIST_PAD))
                .child(list)
                .into_any_element()
        };

        v_flex()
            .w(self.layout.width())
            .h_full()
            .flex_none()
            .child(self.header(cx))
            .when(!rail, |d| d.child(self.chips(cx)).child(self.tools(cx)))
            .child(body)
            .when_some(footer.filter(|_| !rail && !empty), |d, text| {
                d.child(Self::status(text))
            })
    }
}

fn play_context(uri: String, cx: &mut App) {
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

/// Click handler for a library item: a click opens it and a double click
/// also plays it, as in Spotify. Items with nothing to play only open.
fn open_or_play(
    route: Route,
    uri: Option<String>,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    move |event, _, cx| match event.click_count() {
        1 => nav::navigate(route.clone(), cx),
        // Exactly two: a triple click must not restart playback.
        2 => {
            if let Some(uri) = &uri {
                play_context(uri.clone(), cx);
            }
        }
        _ => {}
    }
}
