//! The track table shared by playlist, Liked Songs, album, artist and search
//! pages.
//!
//! [`TrackTable`] is a model plus row builders, not a page: it holds the rows
//! and the selection, and hands out *elements* ([`TrackTable::header`] and
//! [`TrackTable::row`]). The page that owns the scrolling list decides where
//! they go, so the table can sit under a big header (playlist pages), stand
//! alone (search results) or have five rows (an artist's "Popular").
//!
//! # Using it
//!
//! ```ignore
//! let table = cx.new(|_| TrackTable::new(TableColumns::playlist()));
//! table.update(cx, |t, cx| t.set_rows(entries, cx));
//! // Inside a virtualised list's item closure, with the list's width:
//! let row = TrackTable::row(&table, ix, width, cx);
//! ```
//!
//! Only visible rows are ever built, so a list element with a fixed row
//! height (`gpui::list`, see `playlist.rs`) keeps a 10 000 track playlist as
//! cheap as a 20 track one. A row costs a handful of small divs and one
//! `String` per visible text; covers are shared per album image.
//!
//! # What a row does
//!
//! * hover: the number turns into a play triangle and a `...` button appears;
//! * single click selects, double click (or the triangle) plays the table's
//!   tracks from that row through [`crate::playback::play`];
//! * artist and album names navigate;
//! * right-click or `...` opens the track menu. Navigation and Copy link work;
//!   the entries that write to the library (Add to playlist, Save to Liked
//!   Songs, Add to queue) are present but disabled until the write paths
//!   exist.

use std::{
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, ClipboardItem, Context, ElementId, Entity,
    FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, PathBuilder, Pixels,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, canvas, div, point,
    prelude::FluentBuilder as _, px, rgb, rgba,
};
use gpui_component::{
    Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit_assets::IconName;
use im::Vector;
use rustify_model::Track;
use rustify_services::webapi::PlaylistEntry;

use crate::{
    images::{Cover, CoverShape},
    nav::{self, Route},
    playback::{self, PlayRequest},
    theme,
};

/// Spotify's row heights: List shows 40 px art, Compact is a single line.
pub const ROW_HEIGHT: f32 = 56.;
pub const COMPACT_ROW_HEIGHT: f32 = 32.;
pub const HEADER_HEIGHT: f32 = 36.;

const PAD: f32 = 16.;
const GAP: f32 = 16.;
const INDEX_W: f32 = 40.;
const SAVED_W: f32 = 24.;
const DURATION_W: f32 = 48.;
const MORE_W: f32 = 32.;
const DATE_W: f32 = 130.;
const ADDED_BY_W: f32 = 110.;
const MIN_TITLE_W: f32 = 240.;
const MIN_ALBUM_W: f32 = 120.;
const COVER_PX: f32 = 40.;

const ROW_HOVER: u32 = 0xFFFFFF1A;
const ROW_SELECTED: u32 = 0xFFFFFF33;
const GROUP: &str = "track-row";

/// Which columns a table may show. The title and the duration are always
/// there. Narrow tables drop Added by, then Date added, then Album on their
/// own, whatever is enabled here.
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)] // `album()` and the other presets are for the pages not written yet
pub struct TableColumns {
    pub index: bool,
    /// The 40 px cover next to the title (List view only).
    pub cover: bool,
    pub album: bool,
    pub added_by: bool,
    pub date_added: bool,
    /// The saved check (and the + shown on hover for unsaved tracks).
    pub saved: bool,
}

#[allow(dead_code)] // `album()` is for the album page
impl TableColumns {
    /// Playlists and Liked Songs. Added by is off; the playlist page turns it
    /// on for collaborative playlists.
    pub const fn playlist() -> Self {
        Self {
            index: true,
            cover: true,
            album: true,
            added_by: false,
            date_added: true,
            saved: true,
        }
    }

    /// Album pages: no cover, album or date columns.
    pub const fn album() -> Self {
        Self {
            index: true,
            cover: false,
            album: false,
            added_by: false,
            date_added: false,
            saved: true,
        }
    }
}

/// The columns that fit in `width`, with their widths. Pure, so it is tested.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    title: f32,
    album: Option<f32>,
    added_by: bool,
    date: bool,
}

impl TableColumns {
    fn layout(&self, width: f32) -> Layout {
        let mut album = self.album;
        let mut date = self.date_added;
        let mut added_by = self.added_by;
        loop {
            let columns = 3 // title, duration, more
                + usize::from(self.index)
                + usize::from(self.saved)
                + usize::from(album)
                + usize::from(date)
                + usize::from(added_by);
            let fixed = 2. * PAD
                + GAP * (columns - 1) as f32
                + if self.index { INDEX_W } else { 0. }
                + if self.saved { SAVED_W } else { 0. }
                + DURATION_W
                + MORE_W
                + if date { DATE_W } else { 0. }
                + if added_by { ADDED_BY_W } else { 0. };
            let flexible = width - fixed;
            let needed = MIN_TITLE_W + if album { MIN_ALBUM_W } else { 0. };
            if flexible >= needed || !(album || date || added_by) {
                let flexible = flexible.max(80.);
                return if album {
                    Layout {
                        title: flexible * 0.6,
                        album: Some(flexible * 0.4),
                        added_by,
                        date,
                    }
                } else {
                    Layout {
                        title: flexible,
                        album: None,
                        added_by,
                        date,
                    }
                };
            }
            if added_by {
                added_by = false;
            } else if date {
                date = false;
            } else {
                album = false;
            }
        }
    }
}

pub struct TrackTable {
    columns: TableColumns,
    rows: Vector<PlaylistEntry>,
    /// Per row: is it in the user's library. `None` (or past the end) means
    /// not known, and the row shows nothing.
    saved: Vec<Option<bool>>,
    selected: Option<usize>,
    /// What to play the tracks "from" (`spotify:playlist:...`).
    context_uri: Option<String>,
    compact: bool,
    /// One cover view per image URL, created when a row first needs it.
    covers: HashMap<SharedString, Entity<Cover>>,
}

impl TrackTable {
    pub fn new(columns: TableColumns) -> Self {
        Self {
            columns,
            rows: Vector::new(),
            saved: Vec::new(),
            selected: None,
            context_uri: None,
            compact: false,
            covers: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn row_height(&self) -> f32 {
        if self.compact {
            COMPACT_ROW_HEIGHT
        } else {
            ROW_HEIGHT
        }
    }

    /// Replaces the rows. The selection stays on the same track, wherever it
    /// moved to, and is dropped if the track is gone.
    pub fn set_rows(&mut self, rows: Vector<PlaylistEntry>, cx: &mut Context<Self>) {
        let selected = self
            .selected
            .and_then(|ix| Some((ix, self.rows.get(ix)?.track.id.0)));
        let ids: Vec<_> = rows.iter().map(|e| e.track.id.0).collect();
        self.selected = follow_selection(selected, &ids);
        self.rows = rows;
        cx.notify();
    }

    pub fn set_saved(&mut self, saved: Vec<Option<bool>>, cx: &mut Context<Self>) {
        self.saved = saved;
        cx.notify();
    }

    pub fn set_context_uri(&mut self, uri: Option<String>) {
        self.context_uri = uri;
    }

    pub fn set_compact(&mut self, compact: bool, cx: &mut Context<Self>) {
        if self.compact != compact {
            self.compact = compact;
            cx.notify();
        }
    }

    /// Shows or hides the saved check column (hidden when the check failed).
    pub fn set_saved_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.columns.saved != visible {
            self.columns.saved = visible;
            cx.notify();
        }
    }

    /// Shows or hides the Added by column (collaborative playlists).
    pub fn set_added_by_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.columns.added_by != visible {
            self.columns.added_by = visible;
            cx.notify();
        }
    }

    /// Track URIs of every row, in order, for a play request. Rows that are
    /// not plain tracks (local files) get a URI playback skips, so indices
    /// stay in line with the rows.
    pub fn track_uris(&self) -> Vec<String> {
        self.rows.iter().map(|e| track_uri(&e.track)).collect()
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.selected != Some(ix) {
            self.selected = Some(ix);
            cx.notify();
        }
    }

    fn play_from(&self, ix: usize, cx: &mut App) {
        self.play(ix, false, cx);
    }

    /// Plays the rows from `start`, telling playback about the tracks first so
    /// the bar and queue show them without another request.
    pub fn play(&self, start: usize, shuffle: bool, cx: &mut App) {
        playback::remember_tracks(self.rows.iter().map(|e| e.track.clone()), cx);
        playback::play(
            PlayRequest {
                context_uri: self.context_uri.clone(),
                track_uris: self.track_uris(),
                start_index: start,
                shuffle,
            },
            cx,
        );
    }

    /// The cover view for `url`, created on first use. Created lazily so only
    /// visible rows ever start an image load.
    fn cover_for(&mut self, url: &SharedString, cx: &mut Context<Self>) -> Entity<Cover> {
        if let Some(cover) = self.covers.get(url) {
            return cover.clone();
        }
        let cover = cx.new(|cx| Cover::new(Some(url), px(COVER_PX), CoverShape::Square, cx));
        self.covers.insert(url.clone(), cover.clone());
        cover
    }

    /// The column header row. `width` is the width of the area it sits in.
    pub fn header(&self, width: Pixels) -> AnyElement {
        let layout = self.columns.layout(f32::from(width));
        let label = |text: &'static str, w: f32| {
            div()
                .w(px(w))
                .flex_none()
                .truncate()
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(theme::TEXT_MUTED))
                .child(text)
        };
        h_flex()
            .h(px(HEADER_HEIGHT))
            .w_full()
            .flex_none()
            .px(px(PAD))
            .gap(px(GAP))
            .items_center()
            .border_b_1()
            .border_color(rgba(0xFFFFFF1A))
            .when(self.columns.index, |d| {
                d.child(label("#", INDEX_W).text_center())
            })
            .child(label("Title", layout.title))
            .when_some(layout.album, |d, w| d.child(label("Album", w)))
            .when(layout.added_by, |d| d.child(label("Added by", ADDED_BY_W)))
            .when(layout.date, |d| d.child(label("Date added", DATE_W)))
            .when(self.columns.saved, |d| {
                d.child(div().w(px(SAVED_W)).flex_none())
            })
            .child(
                div()
                    .w(px(DURATION_W))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .child(clock_glyph()),
            )
            .child(div().w(px(MORE_W)).flex_none())
            .into_any_element()
    }

    /// Row `ix` of `this`, laid out for a table `width` wide.
    pub fn row(this: &Entity<Self>, ix: usize, width: Pixels, cx: &mut App) -> AnyElement {
        // Cover first: it needs `&mut` access to create the view lazily.
        let cover = this.update(cx, |table, cx| {
            let url = table.cover_url(ix)?;
            Some(table.cover_for(&url, cx))
        });
        let table = this.read(cx);
        let Some(entry) = table.rows.get(ix) else {
            return div().into_any_element();
        };
        let track = &entry.track;
        let layout = table.columns.layout(f32::from(width));
        let compact = table.compact;
        let selected = table.selected == Some(ix);
        let saved = table.saved.get(ix).copied().flatten();
        let columns = table.columns;
        let height = table.row_height();

        let muted = |d: gpui::Div| {
            d.text_size(px(14.))
                .text_color(rgb(theme::TEXT_MUTED))
                .group_hover(GROUP, |s| s.text_color(rgb(theme::TEXT)))
        };

        // "#" / play triangle.
        let table_for_play = this.clone();
        let index_cell = div()
            .id(("track-play", ix))
            .relative()
            .w(px(INDEX_W))
            .h(px(height))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                table_for_play.update(cx, |table, cx| {
                    table.select(ix, cx);
                    table.play_from(ix, cx);
                });
            })
            .child(
                div()
                    .text_size(px(15.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .group_hover(GROUP, |s| s.opacity(0.))
                    .child((ix + 1).to_string()),
            )
            .child(
                div()
                    .absolute()
                    .opacity(0.)
                    .group_hover(GROUP, |s| s.opacity(1.))
                    .child(play_glyph(px(14.), theme::TEXT)),
            );

        // Title block.
        let artists = artist_links(track, ix);
        let title_text = div()
            .truncate()
            .min_w_0()
            .text_size(px(16.))
            .text_color(rgb(if track.is_unavailable() {
                theme::TEXT_FAINT
            } else {
                theme::TEXT
            }))
            .child(SharedString::from(track.name.to_string()));
        let explicit = track.explicit.then(explicit_badge);
        let title = if compact {
            h_flex()
                .w(px(layout.title))
                .flex_none()
                .gap_2()
                .items_center()
                .child(title_text)
                .children(explicit)
                .child(div().min_w_0().flex_1().child(artists))
        } else {
            h_flex()
                .w(px(layout.title))
                .flex_none()
                .gap_3()
                .items_center()
                .when(columns.cover, |d| {
                    d.child(match &cover {
                        Some(cover) => div().flex_none().child(cover.clone()),
                        None => div()
                            .flex_none()
                            .size(px(COVER_PX))
                            .rounded(px(4.))
                            .bg(rgb(theme::ELEVATED)),
                    })
                })
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap_2()
                                .items_center()
                                .child(title_text)
                                .children(explicit),
                        )
                        .child(artists),
                )
        };

        let album = layout.album.map(|w| {
            let cell = muted(div().w(px(w)).flex_none().flex().min_w_0());
            match &track.album {
                Some(album) => cell.child(link(
                    format!("album-{ix}"),
                    album.name.to_string(),
                    Route::Album(album.id.clone()),
                    true,
                )),
                None => cell,
            }
        });
        let added_by = layout.added_by.then(|| {
            muted(div().w(px(ADDED_BY_W)).flex_none().truncate()).child(SharedString::from(
                entry.added_by.as_deref().unwrap_or("").to_string(),
            ))
        });
        let date = layout.date.then(|| {
            muted(div().w(px(DATE_W)).flex_none().truncate()).child(SharedString::from(
                entry
                    .added_at
                    .map(|at| format_added_at(at, now_secs()))
                    .unwrap_or_default(),
            ))
        });
        let saved_cell = columns.saved.then(|| {
            let cell = div().w(px(SAVED_W)).flex_none().flex().justify_center();
            match saved {
                Some(true) => cell.child(
                    Icon::new(IconName::CircleCheck)
                        .size_4()
                        .text_color(rgb(theme::ACCENT)),
                ),
                // Saving is not wired yet, so the hover "+" is only a hint.
                Some(false) => cell.child(
                    div()
                        .opacity(0.)
                        .group_hover(GROUP, |s| s.opacity(1.))
                        .child(
                            Icon::new(IconName::Plus)
                                .size_4()
                                .text_color(rgb(theme::TEXT_MUTED)),
                        ),
                ),
                None => cell,
            }
        });
        let duration = div()
            .w(px(DURATION_W))
            .flex_none()
            .flex()
            .justify_end()
            .child(muted(div()).child(format_duration(track.duration.as_secs())));

        let menu = track_menu(entry);
        let more = div()
            .w(px(MORE_W))
            .flex_none()
            .opacity(0.)
            .group_hover(GROUP, |s| s.opacity(1.))
            .child(
                Button::new(("track-more", ix))
                    .ghost()
                    .small()
                    .icon(Icon::new(IconName::Ellipsis))
                    .dropdown_menu(menu.clone()),
            );

        let table_for_click = this.clone();
        h_flex()
            .id(("track", ix))
            .group(GROUP)
            .w_full()
            .h(px(height))
            .flex_none()
            .px(px(PAD))
            .gap(px(GAP))
            .items_center()
            .rounded(px(4.))
            .when(!selected, |d| d.hover(|s| s.bg(rgba(ROW_HOVER))))
            .when(selected, |d| d.bg(rgba(ROW_SELECTED)))
            .on_click(move |event: &ClickEvent, _, cx| {
                let double = event.click_count() >= 2;
                table_for_click.update(cx, |table, cx| {
                    table.select(ix, cx);
                    if double {
                        table.play_from(ix, cx);
                    }
                });
            })
            .when(columns.index, |d| d.child(index_cell))
            .child(title)
            .children(album)
            .children(added_by)
            .children(date)
            .children(saved_cell)
            .child(duration)
            .child(more)
            .context_menu(move |m, w, cx| menu(m, w, cx))
            .into_any_element()
    }

    /// URL of the cover to show for row `ix`: the album's art at the row size.
    fn cover_url(&self, ix: usize) -> Option<SharedString> {
        if !self.columns.cover || self.compact {
            return None;
        }
        let album = self.rows.get(ix)?.track.album.as_ref()?;
        // Twice the row size so it stays sharp on retina screens.
        let image = album.image(COVER_PX as f64 * 2., COVER_PX as f64 * 2.)?;
        Some(SharedString::from(image.url.to_string()))
    }
}

/// The URI playback is asked for. Local files have none, and get a stand-in
/// that playback recognises as "not a track" and drops.
fn track_uri(track: &Track) -> String {
    track
        .id
        .0
        .to_uri()
        .unwrap_or_else(|| "spotify:local:".to_string())
}

/// Where the selected row (`(old index, its id)`) is among `new_ids`: the
/// same index if it still holds that id, else wherever the id went.
fn follow_selection<T: PartialEq>(selected: Option<(usize, T)>, new_ids: &[T]) -> Option<usize> {
    let (ix, id) = selected?;
    if new_ids.get(ix) == Some(&id) {
        Some(ix)
    } else {
        new_ids.iter().position(|new| *new == id)
    }
}

/// Artist names, each a link, separated by commas. Names shrink with an
/// ellipsis when the column is narrow.
fn artist_links(track: &Track, ix: usize) -> AnyElement {
    let mut row = h_flex().min_w_0().overflow_hidden().text_size(px(14.));
    for (i, artist) in track.artists.iter().enumerate() {
        if i > 0 {
            row = row.child(div().flex_none().child(", "));
        }
        row = row.child(link(
            format!("artist-{ix}-{i}"),
            artist.name.to_string(),
            Route::Artist(artist.id.clone()),
            track.artists.len() == 1,
        ));
    }
    row.text_color(rgb(theme::TEXT_MUTED))
        .group_hover(GROUP, |s| s.text_color(rgb(theme::TEXT)))
        .into_any_element()
}

/// Text that navigates when clicked and underlines on hover.
///
/// `ellipsis` makes it shrink with "..." (a lone name); without it the name
/// keeps its full width and the container clips it, which reads better than
/// an ellipsis on every name of a list of artists.
fn link(id: String, text: String, route: Route, ellipsis: bool) -> impl IntoElement {
    div()
        .id(ElementId::Name(id.into()))
        .min_w_0()
        .when(ellipsis, |d| d.truncate())
        .when(!ellipsis, |d| d.flex_none().whitespace_nowrap())
        .cursor_pointer()
        .hover(|s| s.underline())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            nav::navigate(route.clone(), cx);
        })
        .child(SharedString::from(text))
}

fn explicit_badge() -> gpui::Div {
    div()
        .flex_none()
        .h(px(16.))
        .px(px(4.))
        .flex()
        .items_center()
        .rounded(px(2.))
        .bg(rgb(theme::TEXT_MUTED))
        .text_color(rgb(0x000000))
        .text_size(px(10.))
        .font_weight(FontWeight::BOLD)
        .child("E")
}

/// A solid right-pointing triangle. Lucide's `play` is an outline, which
/// looks thin next to Spotify's filled one.
pub fn play_glyph(size: Pixels, color: u32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let mut path = PathBuilder::fill();
            let (w, h) = (bounds.size.width, bounds.size.height);
            // Nudged right so the triangle looks centred in its box.
            let x = bounds.origin.x + w * 0.1;
            path.move_to(point(x, bounds.origin.y));
            path.line_to(point(bounds.origin.x + w, bounds.origin.y + h * 0.5));
            path.line_to(point(x, bounds.origin.y + h));
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(color));
            }
        },
    )
    .size(size)
}

/// The clock that heads the duration column.
fn clock_glyph() -> impl IntoElement {
    let hand = || div().absolute().bg(rgb(theme::TEXT_MUTED));
    div()
        .relative()
        .size(px(14.))
        .rounded_full()
        .border(px(1.5))
        .border_color(rgb(theme::TEXT_MUTED))
        .child(hand().left(px(5.25)).top(px(2.)).w(px(1.5)).h(px(5.)))
        .child(hand().left(px(5.25)).top(px(5.75)).w(px(3.5)).h(px(1.5)))
}

/// The track menu. Navigation and Copy link work; the write entries are
/// present but disabled until the app can write to the library.
fn track_menu(
    entry: &PlaylistEntry,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + Clone + 'static {
    let track = entry.track.clone();
    move |menu, window, cx| {
        let artists: Vec<_> = track
            .artists
            .iter()
            .map(|a| (a.id.clone(), SharedString::from(a.name.to_string())))
            .collect();
        let menu = menu
            .item(
                PopupMenuItem::new("Add to playlist")
                    .icon(Icon::new(IconName::Plus))
                    .disabled(true),
            )
            .item(
                PopupMenuItem::new("Save to your Liked Songs")
                    .icon(Icon::new(IconName::Heart))
                    .disabled(true),
            )
            .item(
                PopupMenuItem::new("Add to queue")
                    .icon(Icon::new(IconName::Menu))
                    .disabled(true),
            )
            .separator();
        let menu = match artists.as_slice() {
            [] => menu,
            [(id, _)] => {
                let id = id.clone();
                menu.item(
                    PopupMenuItem::new("Go to artist")
                        .icon(Icon::new(IconName::User))
                        .on_click(move |_, _, cx| nav::navigate(Route::Artist(id.clone()), cx)),
                )
            }
            many => {
                let many = many.to_vec();
                menu.submenu_with_icon(
                    Some(Icon::new(IconName::User)),
                    "Go to artist",
                    window,
                    cx,
                    move |sub, _, _| {
                        many.iter().fold(sub, |sub, (id, name)| {
                            let id = id.clone();
                            sub.item(PopupMenuItem::new(name.clone()).on_click(move |_, _, cx| {
                                nav::navigate(Route::Artist(id.clone()), cx)
                            }))
                        })
                    },
                )
            }
        };
        let menu = match &track.album {
            Some(album) => {
                let id = album.id.clone();
                menu.item(
                    PopupMenuItem::new("Go to album")
                        .icon(Icon::new(IconName::Frame))
                        .on_click(move |_, _, cx| nav::navigate(Route::Album(id.clone()), cx)),
                )
            }
            None => menu,
        };
        let url = track.url();
        menu.separator().submenu_with_icon(
            Some(Icon::new(IconName::ExternalLink)),
            "Share",
            window,
            cx,
            move |sub, _, _| {
                let url = url.clone();
                sub.item(
                    PopupMenuItem::new("Copy link to song")
                        .icon(Icon::new(IconName::Copy))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                        }),
                )
            },
        )
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `3:07`, or `1:02:03` from an hour up.
pub fn format_duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// `1 hr 34 min` / `34 min 12 sec` / `45 sec`: a playlist's total length.
pub fn format_duration_long(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    match (h, m) {
        (0, 0) => format!("{s} sec"),
        (0, _) => format!("{m} min {s} sec"),
        _ => format!("{h} hr {m} min"),
    }
}

/// Spotify's "Date added": relative for the first week ("11 hours ago"), then
/// an absolute date ("Nov 30, 2026"; UTC, as the timestamps are).
pub fn format_added_at(added: i64, now: i64) -> String {
    let age = (now - added).max(0);
    let plural = |n: i64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    match age {
        0..60 => "Just now".to_string(),
        60..3600 => plural(age / 60, "minute"),
        3600..86_400 => plural(age / 3600, "hour"),
        86_400..604_800 => plural(age / 86_400, "day"),
        _ => {
            const MONTHS: [&str; 12] = [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ];
            let (year, month, day) = civil_from_days(added.div_euclid(86_400));
            format!("{} {day}, {year}", MONTHS[month as usize - 1])
        }
    }
}

/// Year, month (1-12) and day for a count of days since 1970-01-01
/// (Howard Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(187), "3:07");
        assert_eq!(format_duration(3723), "1:02:03");
        assert_eq!(format_duration_long(5640), "1 hr 34 min");
        assert_eq!(format_duration_long(2052), "34 min 12 sec");
        assert_eq!(format_duration_long(45), "45 sec");
    }

    #[test]
    fn added_at_is_relative_for_a_week_then_absolute() {
        // 2026-12-05T10:11:12Z
        let added = 1_796_465_472;
        assert_eq!(format_added_at(added, added + 5), "Just now");
        assert_eq!(format_added_at(added, added + 60), "1 minute ago");
        assert_eq!(
            format_added_at(added, added + 11 * 3600 + 5),
            "11 hours ago"
        );
        assert_eq!(format_added_at(added, added + 86_400 * 3), "3 days ago");
        assert_eq!(format_added_at(added, added + 86_400 * 30), "Dec 5, 2026");
        // Clock skew never produces a negative age.
        assert_eq!(format_added_at(added, added - 100), "Just now");
    }

    #[test]
    fn selection_follows_the_track_not_the_index() {
        // Unchanged, and moved down by an insertion above it.
        assert_eq!(follow_selection(Some((1, 'b')), &['a', 'b', 'c']), Some(1));
        assert_eq!(follow_selection(Some((1, 'b')), &['x', 'a', 'b']), Some(2));
        // Duplicates keep the row the user had.
        assert_eq!(follow_selection(Some((2, 'a')), &['a', 'b', 'a']), Some(2));
        // Gone, or nothing selected.
        assert_eq!(follow_selection(Some((1, 'b')), &['a', 'c']), None);
        assert_eq!(follow_selection(None::<(usize, char)>, &['a']), None);
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_017), (2000, 3, 1));
        assert_eq!(civil_from_days(20_427), (2025, 12, 5));
    }

    #[test]
    fn wide_tables_show_everything_narrow_ones_drop_columns() {
        let all = TableColumns {
            added_by: true,
            ..TableColumns::playlist()
        };
        let wide = all.layout(1400.);
        assert!(wide.album.is_some() && wide.date && wide.added_by);
        // Added by goes first, then Date added, then Album.
        let medium = all.layout(800.);
        assert!(medium.album.is_some() && medium.date && !medium.added_by);
        let narrow = all.layout(650.);
        assert!(narrow.album.is_some() && !narrow.date);
        let tiny = all.layout(450.);
        assert!(tiny.album.is_none() && tiny.title >= 80.);
    }
}
