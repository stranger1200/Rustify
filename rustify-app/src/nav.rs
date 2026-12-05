//! Routes and the back/forward history.
//!
//! [`Route`] says which page is showing; [`Nav`] is the history of routes (one
//! entity per app, reachable from anywhere with [`Nav::global`]). To go
//! somewhere, call [`navigate`]:
//!
//! ```ignore
//! nav::navigate(Route::Playlist(id.into()), cx);
//! ```
//!
//! `navigate`, back and forward all notify the `Nav` entity; views that depend
//! on the current route (`RustifyApp`, the top bar, the library) observe it.

use std::sync::Arc;

use gpui::{App, AppContext as _, Context, Entity, Global, Pixels, Point};

/// A page. Ids are bare Spotify ids (`37i9dQZF1DX...`), not URIs. `Hash + Eq`
/// because `RustifyApp` keeps one built page view per route.
///
/// To add a page: add a variant here, then see `views::build_page`.
/// Variants without a page yet are built by `views::coming_soon`.
#[allow(dead_code)] // most variants are only constructed by pages not written yet
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Route {
    Home,
    /// Search; the string is the query (empty = "Browse all").
    Search(Arc<str>),
    LikedSongs,
    Playlist(Arc<str>),
    Album(Arc<str>),
    Artist(Arc<str>),
    Show(Arc<str>),
    /// A user profile, by user id.
    Profile(Arc<str>),
    Queue,
    Settings,
}

/// One step of the history.
#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub route: Route,
    /// Where the page was scrolled when the user left it. Pages are kept alive
    /// while they are in the history, so most keep their own `ScrollHandle`;
    /// this is for a page that needs the position saved here instead.
    #[allow(dead_code)]
    pub scroll: Option<Point<Pixels>>,
}

/// The longest history kept; the oldest entries are dropped beyond this.
const MAX_HISTORY: usize = 50;

pub struct Nav {
    entries: Vec<HistoryEntry>,
    /// Index of the current entry. Always valid: `entries` is never empty.
    index: usize,
}

struct NavGlobal(Entity<Nav>);

impl Global for NavGlobal {}

impl Nav {
    /// Creates the history (starting at Home) and registers it as the global.
    pub fn init(cx: &mut App) -> Entity<Nav> {
        let nav = cx.new(|_| Nav {
            entries: vec![HistoryEntry {
                route: Route::Home,
                scroll: None,
            }],
            index: 0,
        });
        cx.set_global(NavGlobal(nav.clone()));
        nav
    }

    pub fn global(cx: &App) -> Entity<Nav> {
        cx.global::<NavGlobal>().0.clone()
    }

    pub fn current(&self) -> &Route {
        &self.entries[self.index].route
    }

    pub fn can_go_back(&self) -> bool {
        self.index > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.index + 1 < self.entries.len()
    }

    /// Every route in the history, for dropping page views that can no longer
    /// be reached.
    pub fn routes(&self) -> impl Iterator<Item = &Route> {
        self.entries.iter().map(|entry| &entry.route)
    }

    /// Go to `route`, discarding the forward history. Going to the page that is
    /// already showing does nothing.
    pub fn push(&mut self, route: Route, cx: &mut Context<Self>) {
        if *self.current() == route {
            return;
        }
        self.entries.truncate(self.index + 1);
        self.entries.push(HistoryEntry {
            route,
            scroll: None,
        });
        if self.entries.len() > MAX_HISTORY {
            self.entries.remove(0);
        }
        self.index = self.entries.len() - 1;
        cx.notify();
    }

    /// Swaps the current entry's route for `route`, keeping the rest of the
    /// history (including the forward entries). For pages that change as the
    /// user types, like Search, so one visit is one history entry. Does
    /// nothing if `route` is already showing.
    pub fn replace(&mut self, route: Route, cx: &mut Context<Self>) {
        if replace_current(&mut self.entries, self.index, route) {
            cx.notify();
        }
    }

    pub fn back(&mut self, cx: &mut Context<Self>) {
        if self.can_go_back() {
            self.index -= 1;
            cx.notify();
        }
    }

    pub fn forward(&mut self, cx: &mut Context<Self>) {
        if self.can_go_forward() {
            self.index += 1;
            cx.notify();
        }
    }
}

/// The history change behind [`Nav::replace`]; true if something changed.
fn replace_current(entries: &mut [HistoryEntry], index: usize, route: Route) -> bool {
    if entries[index].route == route {
        return false;
    }
    entries[index] = HistoryEntry {
        route,
        scroll: None,
    };
    true
}

/// Go to `route` from anywhere (a click handler, a menu).
pub fn navigate(route: Route, cx: &mut App) {
    let nav = Nav::global(cx);
    nav.update(cx, |nav, cx| nav.push(route, cx));
}

/// Replace the current history entry with `route` (see [`Nav::replace`]).
pub fn replace(route: Route, cx: &mut App) {
    let nav = Nav::global(cx);
    nav.update(cx, |nav, cx| nav.replace(route, cx));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(route: Route) -> HistoryEntry {
        HistoryEntry {
            route,
            scroll: None,
        }
    }

    fn search(query: &str) -> Route {
        Route::Search(query.into())
    }

    #[test]
    fn replace_swaps_only_the_current_entry_and_keeps_forward_entries() {
        let mut entries = vec![entry(Route::Home), entry(search("ab")), entry(Route::Queue)];
        assert!(replace_current(&mut entries, 1, search("abc")));
        let routes: Vec<_> = entries.into_iter().map(|e| e.route).collect();
        assert_eq!(routes, [Route::Home, search("abc"), Route::Queue]);
    }

    #[test]
    fn replace_with_the_same_route_does_nothing() {
        let mut entries = vec![entry(Route::Home), entry(search("ab"))];
        assert!(!replace_current(&mut entries, 1, search("ab")));
        assert_eq!(entries.len(), 2);
    }
}
