//! Stand-in for routes whose page has not been written yet.

use gpui::{
    Context, IntoElement, ParentElement as _, Render, SharedString, Styled as _, Window, div, px,
    rgb,
};

use super::PageView;
use crate::{nav::Route, theme};

pub struct ComingSoon {
    title: SharedString,
}

impl ComingSoon {
    pub fn new(route: &Route) -> Self {
        let title = match route {
            Route::Home => "Home",
            Route::Search(_) => "Search",
            Route::LikedSongs => "Liked Songs",
            Route::Playlist(_) => "Playlist",
            Route::Album(_) => "Album",
            Route::Artist(_) => "Artist",
            Route::Show(_) => "Show",
            Route::Profile(_) => "Profile",
            Route::Queue => "Queue",
            Route::Settings => "Settings",
        };
        Self {
            title: title.into(),
        }
    }
}

impl PageView for ComingSoon {}

impl Render for ComingSoon {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                div()
                    .text_xl()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT))
                    .child(self.title.clone()),
            )
            .child(
                div()
                    .text_size(px(14.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Coming soon"),
            )
    }
}
