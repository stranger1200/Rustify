//! Small pieces the player bar and the right panel share: cover images keyed
//! by URL, clickable artist names, and the track facts they both show.

use std::{collections::HashMap, sync::Arc};

use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _, Styled as _, div,
    rgb,
};
use gpui_component::h_flex;
use rustify_model::Track;

use crate::{
    images::{Cover, CoverShape},
    nav::{self, Route},
};

/// The album art URL best suited to a square of `size` logical pixels
/// (doubled, for high-density screens).
pub fn cover_url(track: &Track, size: f32) -> Option<Arc<str>> {
    let wanted = f64::from(size) * 2.;
    track
        .album
        .as_ref()
        .and_then(|album| album.image(wanted, wanted))
        .map(|image| image.url.clone())
}

/// One [`Cover`] entity per (url, size), so a row that is re-rendered keeps
/// its image instead of loading it again.
#[derive(Default)]
pub struct CoverCache {
    covers: HashMap<(Arc<str>, u32), Entity<Cover>>,
}

impl CoverCache {
    /// The cover for `url`, or `None` for a track without art (the caller
    /// draws a placeholder).
    pub fn get<V: 'static>(
        &mut self,
        url: Option<Arc<str>>,
        size: Pixels,
        cx: &mut Context<V>,
    ) -> Option<Entity<Cover>> {
        let url = url?;
        let key = (url.clone(), f32::from(size) as u32);
        Some(
            self.covers
                .entry(key)
                .or_insert_with(|| {
                    cx.new(|cx| Cover::new(Some(&url), size, CoverShape::Square, cx))
                })
                .clone(),
        )
    }
}

/// The artists of `track` as comma-separated names; each opens its page.
/// `id` must be unique among the elements next to it.
pub fn artist_links(
    track: &Track,
    id: impl Into<SharedString>,
    text_size: Pixels,
    color: u32,
    hover: u32,
) -> impl IntoElement {
    let id: SharedString = id.into();
    let mut row = h_flex().min_w_0().overflow_hidden().text_size(text_size);
    for (index, artist) in track.artists.iter().enumerate() {
        if index > 0 {
            row = row.child(
                div()
                    .flex_none()
                    .text_color(rgb(color))
                    .child(SharedString::from(", ")),
            );
        }
        let artist_id = artist.id.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!("{id}-{index}")))
                .flex_none()
                .whitespace_nowrap()
                .cursor_pointer()
                .text_color(rgb(color))
                .hover(move |style| style.text_color(rgb(hover)).underline())
                .on_click(move |_, _, cx: &mut App| {
                    nav::navigate(Route::Artist(artist_id.clone()), cx);
                })
                .child(SharedString::from(artist.name.to_string())),
        );
    }
    row
}
