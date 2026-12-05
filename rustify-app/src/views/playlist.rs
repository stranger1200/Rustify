//! Playlist page (skeleton: header only; the track list is a later task).
//!
//! This is the reference for how a page loads data: ask the `Loader` for a
//! slot in the constructor, observe it, read it in `render`. The page opens
//! instantly when the library row that led here already carried the playlist
//! (the library seeds `PlaylistDetail` with every row it loads).

use std::sync::Arc;

use gpui::{
    AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    div, linear_color_stop, linear_gradient, px, rgb,
};
use rustify_model::{error::Error, playlist::Playlist};
use rustify_services::webapi::WebApi;

use super::PageView;
use crate::{
    images::{Cover, CoverShape},
    loader::{Loader, Resource, Slot},
    theme,
};

const COVER_SIZE: f32 = 232.;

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

pub struct PlaylistPage {
    slot: Entity<Slot<Playlist>>,
    id: Arc<str>,
    /// The cover currently shown, with the URL it was built for.
    cover: Option<(Arc<str>, Entity<Cover>)>,
    _observe: Subscription,
}

impl PlaylistPage {
    pub fn new(id: &Arc<str>, cx: &mut Context<Self>) -> Self {
        let slot = Loader::get::<PlaylistDetail>(id, cx);
        let observe = cx.observe(&slot, |this, _, cx| {
            this.sync_cover(cx);
            cx.notify();
        });
        let mut page = Self {
            slot,
            id: id.clone(),
            cover: None,
            _observe: observe,
        };
        page.sync_cover(cx);
        page
    }

    /// Builds the cover view once the playlist (and so its image URL) is known.
    fn sync_cover(&mut self, cx: &mut Context<Self>) {
        let url = self
            .slot
            .read(cx)
            .value()
            .and_then(|playlist| playlist.image(COVER_SIZE as f64, COVER_SIZE as f64))
            .map(|image| image.url.clone());
        match url {
            Some(url) if self.cover.as_ref().is_none_or(|(old, _)| *old != url) => {
                let cover =
                    cx.new(|cx| Cover::new(Some(&url), px(COVER_SIZE), CoverShape::Square, cx));
                self.cover = Some((url, cover));
            }
            _ => {}
        }
    }
}

impl PageView for PlaylistPage {
    fn activate(&mut self, cx: &mut Context<Self>) {
        // Refreshes in the background if stale; the page keeps what it shows.
        Loader::get::<PlaylistDetail>(&self.id, cx);
    }
}

impl Render for PlaylistPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let slot = self.slot.read(cx);
        let (title, meta) = match slot.value() {
            Some(playlist) => {
                let songs = playlist.track_count.map_or(String::new(), |count| {
                    format!(
                        " \u{2022} {count} {}",
                        if count == 1 { "song" } else { "songs" }
                    )
                });
                (
                    playlist.name.to_string(),
                    format!("{}{songs}", playlist.owner.display_name),
                )
            }
            None => match slot.error() {
                Some(err) => ("Could not load playlist".to_string(), err.to_string()),
                None => (String::new(), String::new()),
            },
        };

        // Long titles get smaller type instead of an early ellipsis.
        let title_size = match title.chars().count() {
            0..=14 => 56.,
            15..=24 => 44.,
            _ => 32.,
        };

        let art = match &self.cover {
            Some((_, cover)) => div().child(cover.clone()),
            None => div()
                .size(px(COVER_SIZE))
                .rounded(px(4.))
                .bg(rgb(theme::ELEVATED)),
        };

        div()
            .id("playlist-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_6()
                    .p_6()
                    .pt(px(48.))
                    .bg(linear_gradient(
                        180.,
                        linear_color_stop(rgb(0x4A2A1C), 0.),
                        linear_color_stop(rgb(theme::PANEL), 1.),
                    ))
                    .child(art)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(theme::TEXT))
                                    .child("Playlist"),
                            )
                            .child(
                                div()
                                    .text_size(px(title_size))
                                    .line_height(px(title_size + 8.))
                                    .font_weight(FontWeight::BLACK)
                                    .text_color(rgb(theme::TEXT))
                                    .truncate()
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .text_color(rgb(theme::TEXT))
                                    .child(meta),
                            ),
                    ),
            )
    }
}
