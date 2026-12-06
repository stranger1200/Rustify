//! The root view: window layout and page switching.
//!
//! ```text
//! +-------------------------------------------------------------+
//! | top bar (54px, no panel)                                    |
//! +----------+-------------------------------+------------------+
//! | library  | main view (current page)      | right panel      |  8px gaps,
//! | 300px    |                               | 300px / strip    |  8px radius
//! +----------+-------------------------------+------------------+
//! | player bar (72px, no panel)                                 |
//! +-------------------------------------------------------------+
//! ```
//!
//! Pages are built the first time their route is visited and then kept for as
//! long as the route is in the history, so Back/Forward are instant and keep
//! scroll position. Every page view is created by `views::build_page`.

use std::collections::HashMap;

use gpui::{
    AppContext as _, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    div, rgb,
};
use gpui_component::{Icon, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::{
    nav::{Nav, Route},
    theme,
    views::{
        self, CloseRequested, Library, Page, PanelMode, PanelState, PlayerBar, RightPanel, TopBar,
    },
};

pub struct RustifyApp {
    nav: Entity<Nav>,
    top_bar: Entity<TopBar>,
    library: Entity<Library>,
    right_panel: Entity<RightPanel>,
    player_bar: Entity<PlayerBar>,
    /// Built pages, one per route in the history.
    pages: HashMap<Route, Page>,
    /// Which right-panel view is open (or none); the player bar toggles it.
    panel: Entity<PanelState>,
    _subscriptions: Vec<Subscription>,
}

/// A rounded panel on the window background.
fn panel() -> Div {
    div()
        .h_full()
        .bg(rgb(theme::PANEL))
        .rounded(theme::PANEL_RADIUS)
        .overflow_hidden()
}

impl RustifyApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let nav = Nav::global(cx);
        let right_panel = cx.new(RightPanel::new);
        let panel = PanelState::global(cx);
        let subscriptions = vec![
            cx.observe_in(&nav, window, |this, _, window, cx| {
                this.show_current_route(window, cx);
            }),
            cx.observe(&panel, |_, _, cx| cx.notify()),
            cx.subscribe(&right_panel, |this, _, _: &CloseRequested, cx| {
                this.panel
                    .update(cx, |panel, cx| panel.set(PanelMode::Closed, cx));
            }),
        ];
        let mut app = Self {
            top_bar: cx.new(TopBar::new),
            library: cx.new(Library::new),
            right_panel,
            player_bar: cx.new(PlayerBar::new),
            nav,
            pages: HashMap::new(),
            panel,
            _subscriptions: subscriptions,
        };
        app.show_current_route(window, cx);
        app
    }

    /// Makes sure the current route has a page: builds it on first visit,
    /// otherwise lets it refresh stale data. Also drops pages that fell out of
    /// the history.
    fn show_current_route(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (route, reachable): (Route, Vec<Route>) = {
            let nav = self.nav.read(cx);
            (nav.current().clone(), nav.routes().cloned().collect())
        };
        match self.pages.get(&route) {
            Some(page) => page.activate(cx),
            None => {
                let page = views::build_page(&route, window, cx);
                self.pages.insert(route, page);
            }
        }
        self.pages.retain(|route, _| reachable.contains(route));
        cx.notify();
    }
}

impl Render for RustifyApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let route = self.nav.read(cx).current().clone();
        let main_view = match self.pages.get(&route) {
            Some(page) => div().size_full().child(page.view.clone()),
            None => div().size_full(),
        };

        let right = if self.panel.read(cx).is_open() {
            panel()
                .w(theme::SIDE_PANEL_WIDTH)
                .flex_none()
                .child(self.right_panel.clone())
                .into_any_element()
        } else {
            // Thin strip with a `<` that brings the panel back.
            div()
                .id("right-panel-open")
                .h_full()
                .w(theme::COLLAPSED_STRIP_WIDTH)
                .flex_none()
                .flex()
                .items_start()
                .justify_center()
                .pt_3()
                .rounded(theme::PANEL_RADIUS)
                .cursor_pointer()
                .text_color(rgb(theme::TEXT_MUTED))
                .hover(|s| s.bg(rgb(theme::PANEL)).text_color(rgb(theme::TEXT)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.panel
                        .update(cx, |panel, cx| panel.set(PanelMode::NowPlaying, cx));
                }))
                .child(Icon::new(IconName::ChevronLeft).size_5())
                .into_any_element()
        };

        v_flex()
            .size_full()
            .bg(rgb(theme::BACKGROUND))
            .text_color(rgb(theme::TEXT))
            .child(self.top_bar.clone())
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px(theme::GAP)
                    .gap(theme::GAP)
                    .child(
                        // No width here: the library sets its own (collapsed rail,
                        // normal, wide).
                        panel().flex_none().child(self.library.clone()),
                    )
                    .child(panel().flex_1().min_w_0().child(main_view))
                    .child(right),
            )
            .child(self.player_bar.clone())
    }
}
