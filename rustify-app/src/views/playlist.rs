//! Playlist page, and the layout it shares with Liked Songs (and, later,
//! albums): a tinted header, an action bar, a sticky mini header and a
//! virtualised track table.
//!
//! How data reaches the screen: [`PlaylistPage`] asks the `Loader` for three
//! slots (playlist details, its tracks, and which of those tracks are saved),
//! observes them and pushes what it finds into a [`CollectionView`], which only
//! knows how to draw. Pages are kept alive in the history and the slots outlive
//! them, so revisiting a playlist shows its tracks at once and refreshes
//! quietly in the background.
//!
//! # Scrolling and virtualisation
//!
//! The whole page is one `gpui::list`. Its items are: the header, the action
//! bar, the column header, one item per track, and a footer (skeleton, error,
//! "empty" note). Only the items in view (plus a screenful of overdraw) are
//! built each frame, however long the playlist is.
//!
//! # Tint
//!
//! The header gradient uses the average colour of the cover, weighted towards
//! saturated pixels and clamped to a dark, readable range (see [`tint_from`]).
//! Until the cover has decoded, or when there is none, a colour derived from
//! the playlist id is used.

use std::{cell::Cell, sync::Arc};

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FontWeight, Image,
    InteractiveElement as _, IntoElement, ListAlignment, ListState, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
    div, linear_color_stop, linear_gradient, list, prelude::FluentBuilder as _, px, rgb, rgba,
};
use gpui_component::{
    Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit_assets::IconName;
use im::Vector;
use rustify_model::{error::Error, playlist::Playlist};
use rustify_services::webapi::{PlaylistEntry, WebApi};

use super::{
    PageView,
    track_table::{ROW_HEIGHT, TableColumns, TrackTable, format_duration_long, play_glyph},
};
use crate::{
    images::{Cover, CoverShape, ImageResource},
    loader::{Loader, Resource, Slot},
    nav::{self, Route},
    playback::{self, PlayRequest},
    theme,
};

const COVER_SIZE: f32 = 232.;
const PAGE_PAD: f32 = 24.;
/// Items before the first track: header, action bar, column header.
const ITEMS_BEFORE_ROWS: usize = 3;
/// How many tracks are checked against the user's library (40 per request).
const SAVED_CHECK_LIMIT: usize = 1000;
/// Width assumed until the list has been laid out once.
const DEFAULT_WIDTH: f32 = 700.;

// --- Data -------------------------------------------------------------------

/// One playlist's details. Key: the bare playlist id.
pub struct PlaylistDetail;

impl Resource for PlaylistDetail {
    type Value = Playlist;

    fn fetch(id: &str) -> Result<Playlist, Error> {
        WebApi::global().get_playlist(id)
    }

    // The single-playlist endpoint leaves out the song count for playlists the
    // user does not own, while the library list has it; keep the one we had.
    fn merge(old: Option<Playlist>, mut new: Playlist) -> Playlist {
        if new.track_count.is_none() {
            new.track_count = old.and_then(|old| old.track_count);
        }
        new
    }
}

/// A list of tracks with when they were added, and how many the source says
/// there are in all.
#[derive(Clone)]
pub struct TrackSet {
    pub entries: Vector<PlaylistEntry>,
    pub total: Option<usize>,
}

/// A playlist's tracks. Key: the bare playlist id. Falls back to pathfinder
/// for playlists the Web API refuses (Spotify-made, other users').
pub struct PlaylistItems;

impl Resource for PlaylistItems {
    type Value = TrackSet;

    fn fetch(id: &str) -> Result<TrackSet, Error> {
        let (entries, total) = WebApi::global().get_playlist_items(id)?;
        Ok(TrackSet { entries, total })
    }
}

/// Which tracks are in the user's library, in the order of the key. Key: the
/// track URIs, comma-separated (so a changed playlist is a new slot).
pub struct SavedFlags;

impl Resource for SavedFlags {
    type Value = Vec<bool>;

    fn fetch(key: &str) -> Result<Vec<bool>, Error> {
        let uris: Vec<String> = key.split(',').map(str::to_owned).collect();
        WebApi::global().library_contains(&uris)
    }
}

// --- The shared layout --------------------------------------------------------

/// What the header says. Built by the page that owns the data.
#[derive(Clone, Default)]
pub struct Head {
    /// "Playlist", "Public Playlist", "Album".
    pub label: SharedString,
    /// `None` while the playlist itself is still loading.
    pub title: Option<SharedString>,
    /// The owner, as a link to their profile.
    pub owner: Option<(SharedString, Arc<str>)>,
    /// "26 songs, 1 hr 34 min".
    pub stats: SharedString,
    /// For play requests and the share menu.
    pub context_uri: Option<String>,
    pub share_url: Option<String>,
}

enum Art {
    Placeholder,
    Cover(Entity<Cover>),
    /// The purple heart tile of Liked Songs.
    Liked,
}

/// Where the page is in loading its tracks.
#[derive(Clone, PartialEq)]
pub enum Status {
    Loading,
    Ready,
    Failed(SharedString),
}

/// The user pressed Retry on the error message.
pub struct RetryRequested;

pub struct CollectionView {
    head: Head,
    art: Art,
    table: Entity<TrackTable>,
    list: ListState,
    status: Status,
    /// Reported length of the source, to say when only part was loaded.
    total: Option<usize>,
    compact: bool,
    /// Used until the cover has decoded.
    fallback_tint: u32,
    /// The cover as bytes, to take the tint from.
    tint_source: Option<Entity<Slot<Arc<Image>>>>,
    tint: Cell<Option<u32>>,
    last_width: Cell<f32>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RetryRequested> for CollectionView {}

impl CollectionView {
    pub fn new(seed: &str, columns: TableColumns, cx: &mut Context<Self>) -> Self {
        let table = cx.new(|_| TrackTable::new(columns));
        let observe_table = cx.observe(&table, |_, _, cx| cx.notify());
        Self {
            head: Head::default(),
            art: Art::Placeholder,
            table,
            list: ListState::new(ITEMS_BEFORE_ROWS + 1, ListAlignment::Top, px(800.)),
            status: Status::Loading,
            total: None,
            compact: false,
            fallback_tint: tint_for_id(seed),
            tint_source: None,
            tint: Cell::new(None),
            last_width: Cell::new(0.),
            _subscriptions: vec![observe_table],
        }
    }

    pub fn table(&self) -> &Entity<TrackTable> {
        &self.table
    }

    pub fn set_head(&mut self, head: Head, cx: &mut Context<Self>) {
        self.table.update(cx, |table, _| {
            table.set_context_uri(head.context_uri.clone())
        });
        self.head = head;
        cx.notify();
    }

    pub fn set_status(&mut self, status: Status, total: Option<usize>, cx: &mut Context<Self>) {
        if self.status != status || self.total != total {
            self.status = status;
            self.total = total;
            self.relayout(cx);
        }
    }

    /// Shows the cover at `url` (and takes the header tint from it).
    pub fn set_cover(&mut self, url: Option<&str>, cx: &mut Context<Self>) {
        self.tint.set(None);
        match url {
            Some(url) => {
                let cover =
                    cx.new(|cx| Cover::new(Some(url), px(COVER_SIZE), CoverShape::Square, cx));
                let slot = Loader::get::<ImageResource>(url, cx);
                self._subscriptions
                    .push(cx.observe(&slot, |_, _, cx| cx.notify()));
                self.tint_source = Some(slot);
                self.art = Art::Cover(cover);
            }
            None => {
                self.tint_source = None;
                self.art = Art::Placeholder;
            }
        }
        cx.notify();
    }

    /// Liked Songs: the heart tile and its fixed purple.
    pub fn set_liked_art(&mut self, cx: &mut Context<Self>) {
        self.art = Art::Liked;
        self.tint_source = None;
        self.tint.set(Some(LIKED_TINT));
        cx.notify();
    }

    /// The tracks changed: swap them in and fix the list's item count.
    pub fn set_rows(&mut self, rows: Vector<PlaylistEntry>, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| table.set_rows(rows, cx));
        self.relayout(cx);
    }

    /// Resets the measured items from the first track on: the number of rows
    /// or the footer may have changed.
    fn relayout(&mut self, cx: &mut Context<Self>) {
        let want = ITEMS_BEFORE_ROWS + self.table.read(cx).len() + 1;
        let have = self.list.item_count();
        self.list.splice(
            ITEMS_BEFORE_ROWS.min(have)..have,
            want - ITEMS_BEFORE_ROWS.min(have),
        );
        cx.notify();
    }

    fn set_compact(&mut self, compact: bool, cx: &mut Context<Self>) {
        if self.compact != compact {
            self.compact = compact;
            self.table
                .update(cx, |table, cx| table.set_compact(compact, cx));
            self.list.remeasure();
            cx.notify();
        }
    }

    fn play(&self, shuffle: bool, cx: &mut App) {
        playback::play(
            PlayRequest {
                context_uri: self.head.context_uri.clone(),
                track_uris: self.table.read(cx).track_uris(),
                start_index: 0,
                shuffle,
            },
            cx,
        );
    }

    /// The header tint, decoding the cover on first use.
    fn tint(&self, window: &mut Window, cx: &mut Context<Self>) -> u32 {
        if let Some(tint) = self.tint.get() {
            return tint;
        }
        let image = self
            .tint_source
            .as_ref()
            .and_then(|slot| slot.read(cx).value().cloned());
        if let Some(image) = image
            && let Some(decoded) = image.use_render_image(window, cx)
            && let Some(bytes) = decoded.as_bytes(0)
        {
            let tint = tint_from(bytes).unwrap_or(self.fallback_tint);
            self.tint.set(Some(tint));
            return tint;
        }
        self.fallback_tint
    }

    // --- Items ----------------------------------------------------------------

    fn render_item(
        &mut self,
        ix: usize,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows = self.table.read(cx).len();
        let tint = self.tint(window, cx);
        match ix {
            0 => self.hero(tint, width, cx),
            1 => self.action_bar(tint, cx),
            2 => div()
                .px(px(PAGE_PAD - 16.))
                .bg(rgb(theme::PANEL))
                .child(self.table.read(cx).header(px(width)))
                .into_any_element(),
            _ if ix < ITEMS_BEFORE_ROWS + rows => div()
                .px(px(PAGE_PAD - 16.))
                .child(TrackTable::row(
                    &self.table,
                    ix - ITEMS_BEFORE_ROWS,
                    px(width),
                    cx,
                ))
                .into_any_element(),
            _ => self.footer(rows, cx),
        }
    }

    fn hero(&self, tint: u32, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let art = match &self.art {
            Art::Cover(cover) => div().child(cover.clone()).into_any_element(),
            Art::Liked => div()
                .size(px(COVER_SIZE))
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
                        .size(px(96.))
                        .text_color(rgb(theme::TEXT)),
                )
                .into_any_element(),
            Art::Placeholder => div()
                .size(px(COVER_SIZE))
                .flex_none()
                .rounded(px(4.))
                .bg(rgb(theme::ELEVATED))
                .into_any_element(),
        };

        let available = width - 2. * PAGE_PAD - COVER_SIZE - PAGE_PAD;
        let title = match &self.head.title {
            Some(title) => {
                let (size, lines) = title_size(title, available);
                div()
                    .w_full()
                    .text_size(px(size))
                    .line_height(px(size * 1.1))
                    .font_weight(FontWeight::BLACK)
                    .text_color(rgb(theme::TEXT))
                    .line_clamp(lines)
                    .child(title.clone())
                    .into_any_element()
            }
            None => div()
                .h(px(56.))
                .w(px(280.))
                .rounded(px(6.))
                .bg(rgba(0xFFFFFF1A))
                .into_any_element(),
        };

        let meta = h_flex()
            .gap_1()
            .items_center()
            .flex_wrap()
            .text_size(px(14.))
            .text_color(rgb(theme::TEXT))
            .when_some(self.head.owner.clone(), |d, (name, id)| {
                d.child(
                    div()
                        .id("playlist-owner")
                        .font_weight(FontWeight::BOLD)
                        .cursor_pointer()
                        .hover(|s| s.underline())
                        .on_click(move |_, _, cx| nav::navigate(Route::Profile(id.clone()), cx))
                        .child(name),
                )
            })
            .when(!self.head.stats.is_empty(), |d| {
                d.when(self.head.owner.is_some(), |d| d.child("\u{2022}"))
                    .child(self.head.stats.clone())
            });

        let _ = cx;
        div()
            .w_full()
            .flex()
            .items_end()
            .gap(px(PAGE_PAD))
            .px(px(PAGE_PAD))
            .pt(px(64.))
            .pb(px(PAGE_PAD))
            .bg(linear_gradient(
                180.,
                linear_color_stop(rgb(tint), 0.),
                linear_color_stop(rgb(mix(tint, theme::PANEL, 0.5)), 1.),
            ))
            .child(div().flex_none().shadow_lg().child(art))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT))
                            .child(self.head.label.clone()),
                    )
                    .child(title)
                    .child(meta),
            )
            .into_any_element()
    }

    fn action_bar(&self, tint: u32, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let compact = self.compact;
        let view_menu =
            move |menu: gpui_component::menu::PopupMenu,
                  _: &mut Window,
                  _: &mut Context<gpui_component::menu::PopupMenu>| {
                let list_view = this.clone();
                let compact_view = this.clone();
                menu.item(
                    PopupMenuItem::new("List")
                        .checked(!compact)
                        .on_click(move |_, _, cx| set_compact(&list_view, false, cx)),
                )
                .item(
                    PopupMenuItem::new("Compact")
                        .checked(compact)
                        .on_click(move |_, _, cx| set_compact(&compact_view, true, cx)),
                )
            };

        let more = self.head.share_url.clone().map(|url| {
            Button::new("playlist-more")
                .ghost()
                .large()
                .icon(Icon::new(IconName::Ellipsis).size(px(24.)))
                .dropdown_menu(move |menu, window, cx| {
                    let url = url.clone();
                    menu.item(
                        PopupMenuItem::new("Add to Your Library")
                            .icon(Icon::new(IconName::Plus))
                            .disabled(true),
                    )
                    .item(
                        PopupMenuItem::new("Edit details")
                            .icon(Icon::new(IconName::Settings))
                            .disabled(true),
                    )
                    .separator()
                    .submenu_with_icon(
                        Some(Icon::new(IconName::ExternalLink)),
                        "Share",
                        window,
                        cx,
                        move |sub, _, _| {
                            let url = url.clone();
                            sub.item(
                                PopupMenuItem::new("Copy link to playlist")
                                    .icon(Icon::new(IconName::Copy))
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            url.clone(),
                                        ));
                                    }),
                            )
                        },
                    )
                })
        });

        h_flex()
            .w_full()
            .h(px(88.))
            .px(px(PAGE_PAD))
            .gap_4()
            .items_center()
            .bg(linear_gradient(
                180.,
                linear_color_stop(rgb(mix(tint, theme::PANEL, 0.5)), 0.),
                linear_color_stop(rgb(theme::PANEL), 1.),
            ))
            .child(play_button(
                "playlist-play",
                56.,
                cx.listener(|this, _, _, cx| this.play(false, cx)),
            ))
            .child(
                Button::new("playlist-shuffle")
                    .ghost()
                    .large()
                    .icon(Icon::new(IconName::Shuffle).size(px(28.)))
                    .on_click(cx.listener(|this, _, _, cx| this.play(true, cx))),
            )
            .children(more)
            .child(div().flex_1())
            .child(
                Button::new("playlist-view")
                    .ghost()
                    .label(if compact { "Compact" } else { "List" })
                    .icon(Icon::new(IconName::Menu))
                    .dropdown_menu(view_menu),
            )
            .into_any_element()
    }

    fn footer(&self, rows: usize, cx: &mut Context<Self>) -> AnyElement {
        let note = |text: String| {
            div()
                .px(px(PAGE_PAD))
                .py_6()
                .text_size(px(14.))
                .text_color(rgb(theme::TEXT_MUTED))
                .child(text)
                .into_any_element()
        };
        match (&self.status, rows) {
            (Status::Loading, 0) => skeleton(self.compact),
            (Status::Failed(message), 0) => v_flex()
                .items_center()
                .gap_3()
                .py(px(48.))
                .child(
                    Icon::new(IconName::CircleAlert)
                        .size(px(32.))
                        .text_color(rgb(theme::TEXT_MUTED)),
                )
                .child(
                    div()
                        .text_size(px(16.))
                        .font_weight(FontWeight::BOLD)
                        .child("Couldn't load the songs"),
                )
                .child(
                    div()
                        .max_w(px(420.))
                        .text_size(px(13.))
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(message.clone()),
                )
                .child(pill_button(
                    "playlist-retry",
                    "Retry",
                    cx.listener(|_, _, _, cx| cx.emit(RetryRequested)),
                ))
                .into_any_element(),
            (Status::Ready, 0) => note("There are no songs here yet.".to_string()),
            (_, rows) => match self.total {
                Some(total) if total > rows => {
                    note(format!("Showing the first {rows} of {total} songs.",))
                }
                _ => div().h(px(PAGE_PAD)).into_any_element(),
            },
        }
    }

    /// The bars that stay at the top once the header has scrolled away.
    fn sticky(&self, tint: u32, width: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let top = self.list.logical_scroll_top();
        let past_header = top.item_ix >= 2 || (top.item_ix == 1 && top.offset_in_item > px(24.));
        if !past_header {
            return None;
        }
        Some(
            v_flex()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .child(
                    h_flex()
                        .h(px(64.))
                        .px(px(PAGE_PAD))
                        .gap_4()
                        .items_center()
                        .bg(rgb(mix(tint, theme::PANEL, 0.4)))
                        .child(play_button(
                            "playlist-play-mini",
                            40.,
                            cx.listener(|this, _, _, cx| this.play(false, cx)),
                        ))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(22.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(theme::TEXT))
                                .child(self.head.title.clone().unwrap_or_default()),
                        ),
                )
                .child(
                    div()
                        .px(px(PAGE_PAD - 16.))
                        .bg(rgb(theme::PANEL))
                        .child(self.table.read(cx).header(px(width))),
                )
                .into_any_element(),
        )
    }
}

fn set_compact(view: &WeakEntity<CollectionView>, compact: bool, cx: &mut App) {
    let _ = view.update(cx, |view, cx| view.set_compact(compact, cx));
}

impl Render for CollectionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let measured = f32::from(self.list.viewport_bounds().size.width);
        let width = if measured > 0. {
            measured
        } else {
            DEFAULT_WIDTH
        };
        if (self.last_width.get() - measured).abs() > 0.5 {
            // The first layout (or a resize) told us the real width; the rows
            // built for the guess need one more pass.
            self.last_width.set(measured);
            cx.notify();
        }
        let tint = self.tint(window, cx);
        let sticky = self.sticky(tint, width, cx);
        div()
            .relative()
            .size_full()
            .child(
                list(
                    self.list.clone(),
                    cx.processor(move |this, ix, window, cx| {
                        this.render_item(ix, width, window, cx)
                    }),
                )
                .size_full(),
            )
            .children(sticky)
    }
}

/// The big accent play button.
fn play_button(
    id: &'static str,
    size: f32,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(rgb(theme::ACCENT))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(theme::ACCENT_HOVER)))
        .active(|s| s.opacity(0.85))
        .on_click(on_click)
        .child(play_glyph(px(size * 0.36), 0x000000))
}

fn pill_button(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .h(px(40.))
        .px_6()
        .flex()
        .items_center()
        .rounded_full()
        .bg(rgb(theme::TEXT))
        .text_color(rgb(0x000000))
        .text_size(px(14.))
        .font_weight(FontWeight::BOLD)
        .cursor_pointer()
        .hover(|s| s.opacity(0.9))
        .on_click(on_click)
        .child(label)
}

/// Grey placeholder rows for the first load.
fn skeleton(compact: bool) -> AnyElement {
    let bar = |w: f32| {
        div()
            .h(px(12.))
            .w(px(w))
            .rounded(px(6.))
            .bg(rgba(0xFFFFFF14))
    };
    v_flex()
        .children((0..10).map(|i| {
            h_flex()
                .h(px(if compact { 32. } else { ROW_HEIGHT }))
                .px(px(PAGE_PAD))
                .gap_4()
                .items_center()
                .child(bar(24.))
                .when(!compact, |d| {
                    d.child(div().size(px(40.)).rounded(px(4.)).bg(rgba(0xFFFFFF14)))
                })
                .child(
                    v_flex()
                        .gap_2()
                        .child(bar(180. + (i % 3) as f32 * 50.))
                        .when(!compact, |d| d.child(bar(100.))),
                )
        }))
        .into_any_element()
}

// --- Colours and text -----------------------------------------------------------

/// Liked Songs' header colour.
const LIKED_TINT: u32 = 0x5038A0;

/// Linear blend of two `0xRRGGBB` colours; `t` is how much of `b`.
fn mix(a: u32, b: u32, t: f32) -> u32 {
    let channel = |shift: u32| {
        let (a, b) = (((a >> shift) & 0xFF) as f32, ((b >> shift) & 0xFF) as f32);
        (a + (b - a) * t).round() as u32
    };
    channel(16) << 16 | channel(8) << 8 | channel(0)
}

/// A dark, saturated colour for the header from the average of the cover.
/// `bgra` is the decoded image as GPUI keeps it.
fn tint_from(bgra: &[u8]) -> Option<u32> {
    let pixels = bgra.len() / 4;
    if pixels == 0 {
        return None;
    }
    // About 4000 samples is plenty for an average.
    let step = (pixels / 4000).max(1);
    let (mut r, mut g, mut b, mut weight) = (0f32, 0f32, 0f32, 0f32);
    for px in bgra.as_chunks::<4>().0.iter().step_by(step) {
        let (pb, pg, pr) = (px[0] as f32, px[1] as f32, px[2] as f32);
        // Vivid pixels count more, so a grey border does not wash it out.
        let w = 0.05 + (pr.max(pg).max(pb) - pr.min(pg).min(pb)) / 255.;
        r += pr * w;
        g += pg * w;
        b += pb * w;
        weight += w;
    }
    let (r, g, b) = (r / weight / 255., g / weight / 255., b / weight / 255.);
    let (h, s, l) = rgb_to_hsl(r, g, b);
    let (r, g, b) = hsl_to_rgb(h, s.clamp(0.25, 0.7), l.clamp(0.2, 0.36));
    let byte = |c: f32| (c * 255.).round() as u32;
    Some(byte(r) << 16 | byte(g) << 8 | byte(b))
}

fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = (max + min) / 2.;
    if max == min {
        return (0., 0., l);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2. - max - min)
    } else {
        d / (max + min)
    };
    let h = if max == r {
        (g - b) / d + if g < b { 6. } else { 0. }
    } else if max == g {
        (b - r) / d + 2.
    } else {
        (r - g) / d + 4.
    };
    (h / 6., s, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    let q = if l < 0.5 { l * (1. + s) } else { l + s - l * s };
    let p = 2. * l - q;
    let channel = |mut t: f32| {
        t = t.rem_euclid(1.);
        if t < 1. / 6. {
            p + (q - p) * 6. * t
        } else if t < 0.5 {
            q
        } else if t < 2. / 3. {
            p + (q - p) * (2. / 3. - t) * 6.
        } else {
            p
        }
    };
    (channel(h + 1. / 3.), channel(h), channel(h - 1. / 3.))
}

/// A stable colour for a playlist without art (or before its art arrives).
fn tint_for_id(id: &str) -> u32 {
    // FNV-1a: stable across runs, unlike the std hasher.
    let hash = id.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    });
    let (r, g, b) = hsl_to_rgb((hash % 360) as f32 / 360., 0.45, 0.3);
    let byte = |c: f32| (c * 255.).round() as u32;
    byte(r) << 16 | byte(g) << 8 | byte(b)
}

/// The largest title size (96 down to 32 px) that fits `width` in few lines,
/// and how many lines to allow. Wraps greedily by words with an average glyph
/// width, so short titles stay whole instead of getting an ellipsis.
fn title_size(title: &str, width: f32) -> (f32, usize) {
    let lines_at = |size: f32| {
        let per_line = (width / (size * 0.6)).floor().max(1.) as usize;
        let mut lines = 1;
        let mut used = 0;
        for word in title.split_whitespace() {
            let len = word.chars().count();
            if len > per_line {
                return None;
            }
            if used == 0 {
                used = len;
            } else if used + 1 + len <= per_line {
                used += 1 + len;
            } else {
                lines += 1;
                used = len;
            }
        }
        Some(lines)
    };
    for size in (8..=24).rev().map(|n| n as f32 * 4.) {
        let allowed = if size >= 56. { 2 } else { 3 };
        if lines_at(size).is_some_and(|lines| lines <= allowed) {
            return (size, allowed);
        }
    }
    (32., 3)
}

/// "26 songs, 1 hr 34 min".
pub fn stats_text(count: Option<usize>, secs: Option<u64>) -> SharedString {
    let songs = count.map(|n| format!("{n} {}", if n == 1 { "song" } else { "songs" }));
    let time = secs.map(format_duration_long);
    match (songs, time) {
        (Some(songs), Some(time)) => format!("{songs}, {time}"),
        (Some(songs), None) => songs,
        (None, Some(time)) => time,
        (None, None) => String::new(),
    }
    .into()
}

// --- The playlist page ------------------------------------------------------------

/// A saved-check slot with the key it was requested for.
type SavedCheck = (Arc<str>, Entity<Slot<Vec<bool>>>);

pub struct PlaylistPage {
    id: Arc<str>,
    detail: Entity<Slot<Playlist>>,
    items: Entity<Slot<TrackSet>>,
    /// The saved-check slot for the current track list, with its key.
    saved: Option<SavedCheck>,
    view: Entity<CollectionView>,
    /// The cover URL `view` was last given.
    cover_url: Option<Arc<str>>,
    _subscriptions: Vec<Subscription>,
}

impl PlaylistPage {
    pub fn new(id: &Arc<str>, cx: &mut Context<Self>) -> Self {
        let detail = Loader::get::<PlaylistDetail>(id, cx);
        let items = Loader::get::<PlaylistItems>(id, cx);
        let view = cx.new(|cx| CollectionView::new(id, TableColumns::playlist(), cx));
        let subscriptions = vec![
            cx.observe(&detail, |this, _, cx| this.sync_detail(cx)),
            cx.observe(&items, |this, _, cx| this.sync_items(cx)),
            cx.subscribe(&view, |this, _, _: &RetryRequested, cx| this.retry(cx)),
        ];
        let mut page = Self {
            id: id.clone(),
            detail,
            items,
            saved: None,
            view,
            cover_url: None,
            _subscriptions: subscriptions,
        };
        page.sync_detail(cx);
        page.sync_items(cx);
        page
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        Loader::refresh::<PlaylistItems>(&self.id, cx);
        Loader::refresh::<PlaylistDetail>(&self.id, cx);
        self.sync_items(cx);
    }

    /// Header text and cover from the playlist details (and the loaded tracks,
    /// for the duration).
    fn sync_detail(&mut self, cx: &mut Context<Self>) {
        let playlist = self.detail.read(cx).value().cloned();
        let tracks = self.items.read(cx).value().cloned();
        let head = match &playlist {
            Some(playlist) => {
                let loaded = tracks.as_ref().map(|t| t.entries.len());
                let count = playlist
                    .track_count
                    .or(tracks.as_ref().and_then(|t| t.total))
                    .or(loaded);
                // Only a complete list has a meaningful total length.
                let secs = tracks
                    .as_ref()
                    .filter(|t| count.is_none_or(|count| t.entries.len() >= count))
                    .map(|t| t.entries.iter().map(|e| e.track.duration.as_secs()).sum());
                Head {
                    label: if playlist.public == Some(true) {
                        "Public Playlist"
                    } else {
                        "Playlist"
                    }
                    .into(),
                    title: Some(playlist.name.to_string().into()),
                    owner: Some((
                        playlist.owner.display_name.to_string().into(),
                        playlist.owner.id.clone(),
                    )),
                    stats: stats_text(count, secs),
                    context_uri: Some(format!("spotify:playlist:{}", self.id)),
                    share_url: Some(playlist.url()),
                }
            }
            None => Head {
                label: "Playlist".into(),
                context_uri: Some(format!("spotify:playlist:{}", self.id)),
                ..Head::default()
            },
        };
        let cover_url = playlist
            .as_ref()
            .and_then(|p| p.image(COVER_SIZE as f64, COVER_SIZE as f64))
            .map(|image| image.url.clone());
        self.view.update(cx, |view, cx| {
            view.set_head(head, cx);
            if cover_url != self.cover_url {
                view.set_cover(cover_url.as_deref(), cx);
            }
        });
        self.cover_url = cover_url;
        // The columns depend on the playlist being collaborative.
        self.sync_columns(cx);
    }

    fn sync_items(&mut self, cx: &mut Context<Self>) {
        let (tracks, status) = {
            let slot = self.items.read(cx);
            let status = match (slot.value(), slot.error()) {
                (None, Some(err)) => Status::Failed(err.to_string().into()),
                (None, None) => Status::Loading,
                (Some(_), _) => Status::Ready,
            };
            (slot.value().cloned(), status)
        };
        let total = tracks.as_ref().and_then(|t| t.total);
        self.view.update(cx, |view, cx| {
            if let Some(tracks) = &tracks {
                view.set_rows(tracks.entries.clone(), cx);
            }
            view.set_status(status, total, cx);
        });
        self.sync_detail(cx);
        self.watch_saved(cx);
    }

    /// Starts (or switches) the saved check for the current track list.
    fn watch_saved(&mut self, cx: &mut Context<Self>) {
        let Some(tracks) = self.items.read(cx).value().cloned() else {
            return;
        };
        let key: Arc<str> = tracks
            .entries
            .iter()
            .filter(|e| !e.track.is_local)
            .take(SAVED_CHECK_LIMIT)
            .map(|e| format!("spotify:track:{}", e.track.id.0.to_base62()))
            .collect::<Vec<_>>()
            .join(",")
            .into();
        if key.is_empty() || self.saved.as_ref().is_some_and(|(old, _)| *old == key) {
            return;
        }
        let slot = Loader::get::<SavedFlags>(&key, cx);
        self._subscriptions
            .push(cx.observe(&slot, |this, _, cx| this.sync_saved(cx)));
        self.saved = Some((key, slot));
        self.sync_saved(cx);
    }

    /// Lines the saved flags (which skip local tracks and stop at the limit)
    /// up with the table's rows.
    fn sync_saved(&mut self, cx: &mut Context<Self>) {
        let Some((_, slot)) = &self.saved else {
            return;
        };
        let (flags, failed) = {
            let slot = slot.read(cx);
            (
                slot.value().cloned(),
                slot.error().is_some() && slot.value().is_none(),
            )
        };
        let Some(tracks) = self.items.read(cx).value().cloned() else {
            return;
        };
        let mut flags = flags.unwrap_or_default().into_iter();
        let mut checked = 0;
        let saved: Vec<Option<bool>> = tracks
            .entries
            .iter()
            .map(|e| {
                if e.track.is_local || checked >= SAVED_CHECK_LIMIT {
                    return None;
                }
                checked += 1;
                flags.next()
            })
            .collect();
        self.view.update(cx, |view, cx| {
            view.table().update(cx, |table, cx| {
                table.set_saved(saved, cx);
                table.set_saved_visible(!failed, cx);
            });
        });
    }

    /// Added by shows for collaborative playlists and ones with several adders.
    fn sync_columns(&mut self, cx: &mut Context<Self>) {
        let collaborative = self
            .detail
            .read(cx)
            .value()
            .is_some_and(|playlist| playlist.collaborative);
        let several_adders = self.items.read(cx).value().is_some_and(|tracks| {
            let mut adders = tracks.entries.iter().filter_map(|e| e.added_by.as_ref());
            adders
                .next()
                .is_some_and(|first| adders.any(|other| other != first))
        });
        self.view.update(cx, |view, cx| {
            view.table().update(cx, |table, cx| {
                table.set_added_by_visible(collaborative || several_adders, cx);
            });
        });
    }
}

impl PageView for PlaylistPage {
    fn activate(&mut self, cx: &mut Context<Self>) {
        // Refreshes in the background if stale; the page keeps what it shows.
        Loader::get::<PlaylistDetail>(&self.id, cx);
        Loader::get::<PlaylistItems>(&self.id, cx);
        if let Some((key, _)) = &self.saved {
            Loader::get::<SavedFlags>(&key.clone(), cx);
        }
    }
}

impl Render for PlaylistPage {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.view.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_titles_stay_big_and_whole() {
        // "here for the vibes" in the ~350 px next to a 232 px cover wraps to
        // two lines instead of shrinking to nothing or truncating.
        let (size, lines) = title_size("here for the vibes", 350.);
        assert!(size >= 52. && lines == 2, "{size} {lines}");
        // With room, a short name is huge.
        assert_eq!(title_size("Mix", 800.).0, 96.);
    }

    #[test]
    fn very_long_titles_get_the_smallest_size() {
        let title =
            "an extremely long playlist name that goes on and on and on forever and ever amen";
        assert_eq!(title_size(title, 350.), (32., 3));
    }

    #[test]
    fn tint_is_dark_and_follows_the_image() {
        // Solid red, as BGRA.
        let red: Vec<u8> = [0, 0, 255, 255].repeat(64);
        let tint = tint_from(&red).unwrap();
        let (r, g, b) = ((tint >> 16) & 0xFF, (tint >> 8) & 0xFF, tint & 0xFF);
        assert!(r > g && r > b && r < 200, "{tint:06x}");
        assert_eq!(tint_from(&[]), None);
    }

    #[test]
    fn id_tints_are_stable() {
        assert_eq!(tint_for_id("37i9dQZF1DX"), tint_for_id("37i9dQZF1DX"));
        assert_ne!(tint_for_id("a"), tint_for_id("b"));
    }

    #[test]
    fn stats_text_joins_count_and_time() {
        assert_eq!(stats_text(Some(26), Some(5640)), "26 songs, 1 hr 34 min");
        assert_eq!(stats_text(Some(1), None), "1 song");
        assert_eq!(stats_text(None, None), "");
    }
}
