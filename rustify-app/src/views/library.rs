//! The "Your Library" panel on the left.
//!
//! Rows: Liked Songs first, then the user's playlists from
//! `WebApi::get_playlists()` through the `Loader`. Clicking a row navigates.
//! Only the Playlists chip has data so far; the others show an empty state.

use std::sync::Arc;

use gpui::{
    AppContext as _, ClickEvent, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, linear_color_stop, linear_gradient, prelude::FluentBuilder as _, px,
    rgb,
};
use gpui_component::{Icon, h_flex, v_flex};
use gpui_kit_assets::IconName;
use im::Vector;
use rustify_model::{error::Error, playlist::Playlist};
use rustify_services::webapi::WebApi;

use super::playlist::PlaylistDetail;
use crate::{
    backend::Backend,
    images::{Cover, CoverShape},
    loader::{Loader, Resource, Slot},
    nav::{self, Nav, Route},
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Chip {
    Playlists,
    Artists,
    Albums,
    Podcasts,
}

impl Chip {
    const ALL: [Chip; 4] = [Chip::Playlists, Chip::Artists, Chip::Albums, Chip::Podcasts];

    fn label(self) -> &'static str {
        match self {
            Chip::Playlists => "Playlists",
            Chip::Artists => "Artists",
            Chip::Albums => "Albums",
            Chip::Podcasts => "Podcasts",
        }
    }
}

struct Row {
    id: Arc<str>,
    title: SharedString,
    subtitle: SharedString,
    cover: Entity<Cover>,
}

pub struct Library {
    playlists: Entity<Slot<Vector<Playlist>>>,
    nav: Entity<Nav>,
    rows: Vec<Row>,
    chip: Option<Chip>,
    signed_in: bool,
    _subscriptions: Vec<Subscription>,
}

impl Library {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let signed_in = cx.global::<Backend>().is_signed_in();
        let playlists = Loader::get::<MyPlaylists>("me", cx);
        let nav = Nav::global(cx);
        let subscriptions = vec![
            cx.observe(&playlists, |this, _, cx| {
                this.rebuild_rows(cx);
                cx.notify();
            }),
            // Redraw to move the selection highlight.
            cx.observe(&nav, |_, _, cx| cx.notify()),
        ];
        let mut library = Self {
            playlists,
            nav,
            rows: Vec::new(),
            chip: None,
            signed_in,
            _subscriptions: subscriptions,
        };
        library.rebuild_rows(cx);
        library
    }

    /// Recreates the row models from the loaded playlists. Cheap: covers come
    /// back from the `Loader` cache, so nothing flickers.
    fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        let Some(playlists) = self.playlists.read(cx).value().cloned() else {
            return;
        };
        self.rows = playlists
            .iter()
            .map(|playlist| {
                // The playlist page can open instantly with what we have.
                Loader::seed::<PlaylistDetail>(&playlist.id, playlist.clone(), cx);
                let art = playlist
                    .image(theme::LIBRARY_ART_PX as f64, theme::LIBRARY_ART_PX as f64)
                    .map(|image| image.url.clone());
                let cover = cx.new(|cx| {
                    Cover::new(art.as_deref(), theme::LIBRARY_ART, CoverShape::Square, cx)
                });
                Row {
                    id: playlist.id.clone(),
                    title: playlist.name.to_string().into(),
                    subtitle: format!("Playlist \u{2022} {}", playlist.owner.display_name).into(),
                    cover,
                }
            })
            .collect();
    }

    fn toggle_chip(&mut self, chip: Chip, cx: &mut Context<Self>) {
        self.chip = if self.chip == Some(chip) {
            None
        } else {
            Some(chip)
        };
        cx.notify();
    }

    fn header(&self) -> impl IntoElement {
        h_flex()
            .px_4()
            .pt_3()
            .pb_2()
            .gap_3()
            .items_center()
            .child(
                Icon::new(IconName::Library)
                    .size_6()
                    .text_color(rgb(theme::TEXT_MUTED)),
            )
            .child(
                div()
                    .flex_1()
                    .text_size(px(16.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Your Library"),
            )
            .child(
                h_flex()
                    .id("library-create")
                    .h(px(32.))
                    .px_3()
                    .gap_1()
                    .items_center()
                    .rounded_full()
                    .bg(rgb(theme::ELEVATED))
                    .hover(|s| s.bg(rgb(theme::ELEVATED_HOVER)))
                    .cursor_pointer()
                    .text_size(px(14.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT))
                    .child(Icon::new(IconName::Plus).size_4())
                    .child("Create"),
            )
    }

    fn chips(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .px_3()
            .pb_2()
            .gap_1()
            .children(Chip::ALL.map(|chip| {
                let selected = self.chip == Some(chip);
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
            }))
    }

    fn row(
        &self,
        index: usize,
        art: gpui::AnyElement,
        title: SharedString,
        subtitle: SharedString,
        route: Route,
        selected: bool,
    ) -> impl IntoElement {
        h_flex()
            .id(("library-row", index))
            .w_full()
            .p_2()
            .gap_3()
            .items_center()
            .rounded(px(6.))
            .cursor_pointer()
            .when(selected, |d| d.bg(rgb(theme::PANEL_HOVER)))
            .hover(|s| s.bg(rgb(theme::PANEL_HOVER)))
            .on_click(move |_, _, cx| nav::navigate(route.clone(), cx))
            .child(art)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(15.))
                            .text_color(rgb(if selected { theme::ACCENT } else { theme::TEXT }))
                            .child(title),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(subtitle),
                    ),
            )
    }

    /// The message that replaces the list when there is nothing to list.
    fn status(text: impl Into<SharedString>) -> gpui::AnyElement {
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
        let current = self.nav.read(cx).current().clone();
        let slot = self.playlists.read(cx);

        let list: gpui::AnyElement = if !self.signed_in {
            Self::status("Not signed in. Log in with the Rustify (druid) app first.")
        } else if matches!(self.chip, Some(chip) if chip != Chip::Playlists) {
            Self::status("Coming soon")
        } else if self.rows.is_empty() {
            match (slot.error(), slot.is_loading()) {
                (Some(err), _) => Self::status(format!("Could not load playlists: {err}")),
                (None, true) => Self::status("Loading\u{2026}"),
                (None, false) => Self::status("No playlists yet"),
            }
        } else {
            let liked_art = div()
                .size(theme::LIBRARY_ART)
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
                .into_any_element();
            let liked = self.row(
                0,
                liked_art,
                "Liked Songs".into(),
                "Playlist".into(),
                Route::LikedSongs,
                current == Route::LikedSongs,
            );
            let rows: Vec<_> = self
                .rows
                .iter()
                .enumerate()
                .map(|(i, row)| {
                    let route = Route::Playlist(row.id.clone());
                    self.row(
                        i + 1,
                        row.cover.clone().into_any_element(),
                        row.title.clone(),
                        row.subtitle.clone(),
                        route.clone(),
                        current == route,
                    )
                })
                .collect();
            v_flex()
                .gap_0p5()
                .child(liked)
                .children(rows)
                .into_any_element()
        };

        v_flex()
            .size_full()
            .child(self.header())
            .child(self.chips(cx))
            .child(
                div()
                    .id("library-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .child(list),
            )
    }
}
