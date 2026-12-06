//! A reusable media card and the horizontal shelf that holds a row of them.
//! Home uses them now; the artist and search pages reuse them.
//!
//! # Using a shelf
//!
//! Build the card models from whatever the page loaded, hand them to a
//! [`Shelf`] entity, and render the entity in the page:
//!
//! ```ignore
//! let shelf = cx.new(|_| Shelf::new("artist-albums", None, "Discography"));
//! // whenever the data (re)arrives:
//! shelf.update(cx, |shelf, cx| {
//!     shelf.set_items(albums.iter().map(|a| CardItem::album(a)).collect(), cx)
//! });
//! // in render():  .child(self.shelf.clone())
//! ```
//!
//! A shelf with no items renders nothing (no title, no gap), so a page can
//! create its shelves up front and let each one appear when its data arrives.
//!
//! The shelf measures its own width and shows as many cards as fit on one
//! row, stretching them to fill the row exactly (as Spotify does); the rest
//! are clipped. "Show all" (only offered when something is clipped) unfolds the
//! shelf into a wrapped grid in place, since there is no "all items" page.
//! Cover art is requested only for the cards that are shown.
//!
//! `id` must be unique among the shelves of one page: it namespaces the
//! element ids of the cards.

use std::sync::Arc;

use gpui::{
    App, Context, Entity, FontWeight, Image, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, Subscription, Window, canvas, div, img, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::Icon;
use gpui_kit_assets::IconName;
use rustify_model::{Album, Artist, Playlist, Show};

use crate::{
    images::ImageResource,
    loader::{Loader, Slot},
    nav::{self, Route},
    playback::{self, PlayRequest},
    theme,
};

/// The width a shelf plans its columns around (padding included; the art is
/// 16px less): `columns = max(2, floor(row width / CARD_WIDTH))`.
const CARD_WIDTH: f32 = 150.;
/// Cards stretch to fill the row but never past this; a row too narrow for
/// that (only two columns fit) is left with empty space on the right.
const MAX_CARD_WIDTH: f32 = 190.;
/// Padding between a card's edge and its art or text.
const CARD_PADDING: f32 = 8.;
/// The round play button at the art's bottom right.
const PLAY_BUTTON: f32 = 44.;
/// Cover art is requested at about twice the displayed size (hi-dpi).
const ART_REQUEST_PX: f64 = 320.;

/// What one card shows and does. Build it with the constructor for the kind of
/// thing it stands for.
#[derive(Clone)]
pub struct CardItem {
    pub title: SharedString,
    pub subtitle: SharedString,
    pub image_url: Option<Arc<str>>,
    /// Artists are round.
    pub round: bool,
    /// Where a click on the card goes.
    pub route: Route,
    /// The context the play button plays (`spotify:playlist:…`). `None` for
    /// kinds playback cannot load yet (artists, shows): no play button.
    pub play_uri: Option<String>,
}

/// An image URL worth requesting: Spotify data sometimes carries an empty one.
fn usable_url(url: &Arc<str>) -> bool {
    !url.is_empty()
}

impl CardItem {
    pub fn playlist(playlist: &Playlist) -> Self {
        let subtitle = if playlist.description.is_empty() {
            format!("By {}", playlist.owner.display_name)
        } else {
            playlist.description.to_string()
        };
        Self {
            title: playlist.name.to_string().into(),
            subtitle: subtitle.into(),
            image_url: playlist
                .image(ART_REQUEST_PX, ART_REQUEST_PX)
                .map(|image| image.url.clone())
                .filter(usable_url),
            round: false,
            route: Route::Playlist(playlist.id.clone()),
            play_uri: Some(format!("spotify:playlist:{}", playlist.id)),
        }
    }

    pub fn album(album: &Album) -> Self {
        let artists = album
            .artists
            .iter()
            .map(|artist| artist.name.as_ref())
            .collect::<Vec<_>>()
            .join(", ");
        let year = album.release_year();
        let subtitle = match (year.is_empty(), artists.is_empty()) {
            (false, false) => format!("{year} \u{2022} {artists}"),
            (false, true) => year,
            _ => artists,
        };
        Self {
            title: album.name.to_string().into(),
            subtitle: subtitle.into(),
            image_url: album
                .image(ART_REQUEST_PX, ART_REQUEST_PX)
                .map(|image| image.url.clone())
                .filter(usable_url),
            round: false,
            route: Route::Album(album.id.clone()),
            play_uri: Some(format!("spotify:album:{}", album.id)),
        }
    }

    pub fn artist(artist: &Artist) -> Self {
        Self {
            title: artist.name.to_string().into(),
            subtitle: "Artist".into(),
            image_url: artist
                .image(ART_REQUEST_PX, ART_REQUEST_PX)
                .map(|image| image.url.clone())
                .filter(usable_url),
            round: true,
            route: Route::Artist(artist.id.clone()),
            // Playback cannot load artist contexts yet.
            play_uri: None,
        }
    }

    pub fn show(show: &Show) -> Self {
        Self {
            title: show.name.to_string().into(),
            // Saved shows come back without a publisher.
            subtitle: if show.publisher.is_empty() {
                "Podcast".into()
            } else {
                show.publisher.to_string().into()
            },
            image_url: show
                .image(ART_REQUEST_PX, ART_REQUEST_PX)
                .map(|image| image.url.clone())
                .filter(usable_url),
            round: false,
            route: Route::Show(show.id.clone()),
            // Playback cannot load show contexts yet.
            play_uri: None,
        }
    }
}

struct ShelfCard {
    item: CardItem,
    /// Set once the card is shown (art is only requested for visible cards).
    image: Option<Entity<Slot<Arc<Image>>>>,
}

/// A titled, single row of cards. See the module docs.
pub struct Shelf {
    id: SharedString,
    caption: Option<SharedString>,
    title: SharedString,
    cards: Vec<ShelfCard>,
    /// Width of the row, as last measured. Zero until the first layout.
    width: Pixels,
    /// "Show all" is on: every card, wrapped over several rows.
    expanded: bool,
    image_subscriptions: Vec<Subscription>,
}

impl Shelf {
    /// `caption` is the small grey line above the title ("Made For").
    pub fn new(
        id: impl Into<SharedString>,
        caption: Option<&str>,
        title: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            caption: caption.map(|caption| caption.to_string().into()),
            title: title.into(),
            cards: Vec::new(),
            width: px(0.),
            expanded: false,
            image_subscriptions: Vec::new(),
        }
    }

    /// Replaces the cards. Cover art for the cards in view starts loading
    /// (from the `Loader` cache when it was seen before).
    pub fn set_items(&mut self, items: Vec<CardItem>, cx: &mut Context<Self>) {
        self.cards = items
            .into_iter()
            .map(|item| ShelfCard { item, image: None })
            .collect();
        self.image_subscriptions.clear();
        self.load_visible_images(cx);
        cx.notify();
    }

    /// Renames the shelf, for titles that come with the data.
    pub fn set_title(&mut self, title: impl Into<SharedString>, cx: &mut Context<Self>) {
        let title = title.into();
        if self.title != title {
            self.title = title;
            cx.notify();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    /// How many cards fit on one row.
    fn columns(&self) -> usize {
        if self.width <= px(0.) {
            return 0;
        }
        ((self.width / px(CARD_WIDTH)).floor() as usize).max(2)
    }

    fn visible_count(&self) -> usize {
        if self.expanded {
            self.cards.len()
        } else {
            self.columns().min(self.cards.len())
        }
    }

    /// Starts loading the art of the cards that are shown and have none yet.
    fn load_visible_images(&mut self, cx: &mut Context<Self>) {
        let visible = self.visible_count();
        for index in 0..visible {
            let card = &mut self.cards[index];
            if card.image.is_some() {
                continue;
            }
            let Some(url) = card.item.image_url.clone() else {
                continue;
            };
            let slot = Loader::get::<ImageResource>(&url, cx);
            self.image_subscriptions
                .push(cx.observe(&slot, |_, _, cx| cx.notify()));
            card.image = Some(slot);
        }
    }

    /// Asks the `Loader` again for art that has not arrived (a failed fetch is
    /// retried once its backoff has passed, anything else is a no-op). Call it
    /// when the page is shown again.
    pub fn retry_images(&mut self, cx: &mut Context<Self>) {
        for card in self.cards.iter().take(self.visible_count()) {
            if let (Some(slot), Some(url)) = (&card.image, &card.item.image_url)
                && slot.read(cx).value().is_none()
            {
                Loader::get::<ImageResource>(url, cx);
            }
        }
    }

    fn set_width(&mut self, width: Pixels, cx: &mut Context<Self>) {
        if (self.width - width).abs() < px(0.5) {
            return;
        }
        self.width = width;
        self.load_visible_images(cx);
        cx.notify();
    }

    fn header(&self, show_toggle: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .flex()
            .items_end()
            .justify_between()
            .px(px(CARD_PADDING))
            .pb_1()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .when_some(self.caption.clone(), |d, caption| {
                        d.child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child(caption),
                        )
                    })
                    .child(
                        div()
                            .truncate()
                            .text_size(px(22.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT))
                            .child(self.title.clone()),
                    ),
            )
            .when(show_toggle, |d| {
                d.child(
                    div()
                        .id(SharedString::from(format!("{}-show-all", self.id)))
                        .flex_none()
                        .pl_4()
                        .text_size(px(14.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(theme::TEXT_MUTED))
                        .cursor_pointer()
                        .hover(|s| s.text_color(rgb(theme::TEXT)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.expanded = !this.expanded;
                            this.load_visible_images(cx);
                            cx.notify();
                        }))
                        .child(if self.expanded {
                            "Show less"
                        } else {
                            "Show all"
                        }),
                )
            })
    }

    fn card(&self, index: usize, width: Pixels, cx: &App) -> impl IntoElement + use<> {
        let card = &self.cards[index];
        let art_size = width - px(CARD_PADDING * 2.);
        let round = card.item.round;
        let play_uri = card.item.play_uri.clone();
        let route = card.item.route.clone();
        let image = card
            .image
            .as_ref()
            .and_then(|slot| slot.read(cx).value().cloned());

        let art = div()
            .relative()
            .size(art_size)
            .flex_none()
            .overflow_hidden()
            .bg(rgb(theme::ELEVATED))
            .when(round, |d| d.rounded_full())
            .when(!round, |d| d.rounded(px(6.)))
            .when_some(image, |d, image| {
                // The image is rounded itself: `overflow_hidden` clips to the
                // bounding box only.
                let picture = img(image).size_full().object_fit(ObjectFit::Cover);
                d.child(if round {
                    picture.rounded_full()
                } else {
                    picture.rounded(px(6.))
                })
            });
        let play = play_uri.map(|play_uri| {
            div()
                .id(("play", index))
                .absolute()
                .right(px(8.))
                .bottom(px(8.))
                .size(px(PLAY_BUTTON))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(rgb(theme::ACCENT))
                .text_color(rgb(0x000000))
                .shadow_md()
                .opacity(0.)
                .group_hover("card", |s| s.opacity(1.))
                .hover(|s| s.bg(rgb(theme::ACCENT_HOVER)))
                .on_click(move |_, _, cx| {
                    // The play button sits on top of the card: it must not also
                    // open the page.
                    cx.stop_propagation();
                    playback::play(
                        PlayRequest {
                            context_uri: Some(play_uri.clone()),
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
            .id((SharedString::from(format!("{}-card", self.id)), index))
            .group("card")
            .flex_none()
            .w(width)
            .p(px(CARD_PADDING))
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::PANEL_HOVER)))
            .on_click(move |_, _, cx| nav::navigate(route.clone(), cx))
            .child(art.children(play))
            .child(
                div()
                    .mt_2()
                    .truncate()
                    .text_size(px(15.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT))
                    .child(card.item.title.clone()),
            )
            .child(
                div()
                    .mt_0p5()
                    .line_clamp(2)
                    .text_ellipsis()
                    .text_size(px(13.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(card.item.subtitle.clone()),
            )
    }
}

impl Render for Shelf {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.cards.is_empty() {
            return div().into_any_element();
        }
        let this = cx.entity();
        let columns = self.columns();
        let visible = self.visible_count();
        let card_width = if columns == 0 {
            px(CARD_WIDTH)
        } else {
            // Whole pixels, so the row never overflows by rounding and wraps.
            px((f32::from(self.width) / columns as f32)
                .floor()
                .min(MAX_CARD_WIDTH))
        };
        let show_toggle = columns > 0 && (self.expanded || self.cards.len() > columns);

        let cards: Vec<_> = (0..visible)
            .map(|index| self.card(index, card_width, cx))
            .collect();
        let header = self.header(show_toggle, cx);

        div()
            .flex()
            .flex_col()
            .w_full()
            .pt_4()
            .child(header)
            .child(
                div()
                    .relative()
                    .w_full()
                    .flex()
                    .when(self.expanded, |d| d.flex_wrap())
                    .overflow_hidden()
                    // Measures the row (its width does not depend on the cards).
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                this.update(cx, |shelf, cx| shelf.set_width(bounds.size.width, cx));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(cards),
            )
            .into_any_element()
    }
}
