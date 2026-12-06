//! All views. One file per page or panel; this file is the registry of pages.
//!
//! # Adding a page
//!
//! 1. Add a variant to `nav::Route` if it does not exist yet.
//! 2. Create `views/<page>.rs` with a struct that implements `Render` and
//!    [`PageView`]. Its constructor takes what it needs from the route and
//!    loads data through the [`Loader`](crate::loader::Loader), observing the
//!    slots it gets back (see `views/playlist.rs` for the smallest complete
//!    example, and the module docs of `loader.rs`).
//! 3. Declare the module below and replace the route's arm in [`build_page`].
//!
//! Step 3 is the only edit to a shared file, apart from `nav::Route`.

use gpui::{AnyView, App, AppContext as _, Context, Entity, Window};

use crate::nav::Route;

mod card;
mod coming_soon;
mod home;
mod library;
mod library_data;
mod liked_songs;
mod player_bar;
mod player_parts;
mod playlist;
mod right_panel;
mod search;
mod top_bar;
mod track_table;

pub use library::Library;
pub use player_bar::PlayerBar;
pub use right_panel::{CloseRequested, RightPanel};
pub use right_panel::{PanelMode, PanelState};
pub use top_bar::TopBar;

/// What the main view needs from a page beyond rendering.
pub trait PageView: gpui::Render + Sized + 'static {
    /// The page is being shown again after the user navigated away and back.
    /// Pages are kept alive in the history, so constructors do not run again;
    /// call `Loader::get` here to refresh stale data in the background. The
    /// old data stays on screen meanwhile. The default does nothing.
    fn activate(&mut self, _cx: &mut Context<Self>) {}
}

/// A built page view, plus the hook `RustifyApp` calls when it is shown again.
pub struct Page {
    pub view: AnyView,
    activate: Box<dyn Fn(&mut App)>,
}

impl Page {
    fn new<T: PageView>(entity: Entity<T>) -> Self {
        Self {
            view: entity.clone().into(),
            activate: Box::new(move |cx| entity.update(cx, |page, cx| page.activate(cx))),
        }
    }

    pub fn activate(&self, cx: &mut App) {
        (self.activate)(cx);
    }
}

/// Builds the page for `route`. `RustifyApp` calls this once per route and
/// keeps the result for as long as the route is in the history.
pub fn build_page(route: &Route, window: &mut Window, cx: &mut App) -> Page {
    // `window` is unused by the current pages; pages that own text inputs or
    // sliders need it to build their state.
    let _ = &window;
    match route {
        Route::Home => Page::new(cx.new(home::HomePage::new)),
        Route::Playlist(id) => Page::new(cx.new(|cx| playlist::PlaylistPage::new(id, cx))),
        Route::LikedSongs => Page::new(cx.new(liked_songs::LikedSongsPage::new)),
        Route::Search(query) => Page::new(cx.new(|cx| search::SearchPage::new(query, cx))),
        // Not built yet: replace the arm when the page exists.
        other => Page::new(cx.new(|_| coming_soon::ComingSoon::new(other))),
    }
}
