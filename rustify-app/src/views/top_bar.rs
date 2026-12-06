//! The top bar: back/forward, Home, search field and profile. No panel behind
//! it; it sits on the window background and doubles as the window drag area.
//!
//! The search field is a real text input. Typing (after a 300 ms pause) opens
//! the search page for the text, replacing the history entry while already on a
//! search page so one visit is one entry. Cmd+K focuses it from anywhere.

use std::time::Duration;

use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, FontWeight, InteractiveElement as _,
    IntoElement, KeyBinding, MouseButton, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, WindowControlArea,
    actions, div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
};
use gpui_kit_assets::IconName;

use crate::{
    backend::Backend,
    nav::{self, Nav, Route},
    theme,
};

actions!(search, [FocusSearch]);

/// How long typing must pause before the page switches to the new query.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);

pub struct TopBar {
    nav: Entity<Nav>,
    initial: String,
    /// The search field. Built on the first render, which has the `Window` it
    /// needs.
    input: Option<Entity<InputState>>,
    /// The query the search page was last sent to, or last copied from the
    /// route. The field is only rewritten when the route disagrees with this
    /// (Back/Forward), so typing never fights the history.
    synced: String,
    /// The pending "typing paused" timer; dropping it cancels it.
    debounce: Option<Task<()>>,
    /// Whether the route was a search page when last observed.
    on_search: bool,
    _subscriptions: Vec<Subscription>,
}

impl TopBar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let nav = Nav::global(cx);
        // Leaving the search page (say, by clicking a result while still
        // typing) drops the pending query, so it can't pull the user back.
        // Other route changes keep it: the text is still in the field.
        // Back/Forward are handled by `sync_with_route`.
        let observe = cx.observe(&nav, |this, nav, cx| {
            let on_search = matches!(nav.read(cx).current(), Route::Search(_));
            if this.on_search && !on_search {
                this.debounce = None;
            }
            this.on_search = on_search;
            cx.notify();
        });
        let initial = cx
            .global::<Backend>()
            .username()
            .and_then(|name| name.chars().next())
            .map_or_else(|| "?".to_string(), |c| c.to_uppercase().to_string());

        // Cmd+K focuses the search field from anywhere: the action is handled
        // at the app level, so it works wherever the focus is.
        cx.bind_keys([KeyBinding::new("cmd-k", FocusSearch, None)]);
        let this = cx.weak_entity();
        let app: &mut App = cx;
        app.on_action(move |_: &FocusSearch, cx: &mut App| {
            let Some(window) = cx.active_window() else {
                return;
            };
            let this = this.clone();
            window
                .update(cx, |_, window, cx| {
                    this.update(cx, |top_bar, cx| top_bar.focus_search(window, cx))
                        .ok();
                })
                .ok();
        });

        // Debug aid for screenshots: start on a search page. The variable holds
        // the query (empty for "Browse all").
        if cfg!(debug_assertions)
            && let Ok(query) = std::env::var("RUSTIFY_START_SEARCH")
        {
            cx.defer(move |cx| nav::navigate(Route::Search(query.as_str().into()), cx));
        }

        Self {
            nav,
            initial,
            input: None,
            synced: String::new(),
            debounce: None,
            on_search: false,
            _subscriptions: vec![observe],
        }
    }

    /// The search field, built if this is the first time it is needed.
    fn input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(input) = &self.input {
            return input.clone();
        }
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("What do you want to play?"));
        self._subscriptions.push(cx.subscribe_in(
            &input,
            window,
            |this, input, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    this.schedule(text, SEARCH_DEBOUNCE, cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    let text = input.read(cx).value().to_string();
                    this.schedule(text, Duration::ZERO, cx);
                }
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
            },
        ));
        self.input = Some(input.clone());
        input
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.input(window, cx);
        input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Sends the search page to `text` once typing has paused for `delay`.
    fn schedule(&mut self, text: String, delay: Duration, cx: &mut Context<Self>) {
        let query = text.trim().to_string();
        self.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| {
                this.debounce = None;
                this.go_to_query(query, false, cx);
            })
            .ok();
        }));
    }

    /// Shows the search page for `query`. While already on a search page it
    /// replaces the history entry, so one visit is one entry.
    /// Does nothing if the page is already at `query`, unless `force` (the
    /// Browse button must open the page even when the field was empty).
    fn go_to_query(&mut self, query: String, force: bool, cx: &mut Context<Self>) {
        let on_search = matches!(self.nav.read(cx).current(), Route::Search(_));
        // Clearing the field on another page has nothing to show.
        if !force && (query == self.synced || (query.is_empty() && !on_search)) {
            return;
        }
        self.synced = query.clone();
        let route = Route::Search(query.as_str().into());
        if on_search {
            nav::replace(route, cx);
        } else {
            nav::navigate(route, cx);
        }
    }

    /// Empties the field. With `show_browse` (the Browse button) it also opens
    /// "Browse all"; without (the × button) it keeps focus in the field.
    fn clear(&mut self, show_browse: bool, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.input(window, cx);
        input.update(cx, |input, cx| input.set_value("", window, cx));
        self.debounce = None;
        if !show_browse {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        if show_browse || matches!(self.nav.read(cx).current(), Route::Search(_)) {
            self.go_to_query(String::new(), show_browse, cx);
        }
        cx.notify();
    }

    /// Makes the field show what the route says (after Back/Forward, or after
    /// a click on a result left the search page), leaving it alone while the
    /// route holds the user's own query, and while typing is in progress (the
    /// text differs from the last synced query): that text is still going to
    /// be searched for.
    fn sync_with_route(
        &mut self,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let wanted = match self.nav.read(cx).current() {
            Route::Search(query) => query.to_string(),
            _ => String::new(),
        };
        let typing = input.read(cx).value().trim() != self.synced;
        if wanted != self.synced && !typing {
            self.synced = wanted.clone();
            self.debounce = None;
            input.update(cx, |input, cx| input.set_value(wanted, window, cx));
        }
    }
}

/// A 32px round button; dimmed and inert when `enabled` is false.
fn round_button(
    id: &'static str,
    icon: IconName,
    enabled: bool,
    bg: u32,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .size(px(32.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(rgb(bg))
        .text_color(rgb(if enabled {
            theme::TEXT
        } else {
            theme::TEXT_FAINT
        }))
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(rgb(theme::ELEVATED_HOVER)))
        })
        .child(Icon::new(icon).size_5())
}

impl Render for TopBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (can_back, can_forward) = {
            let nav = self.nav.read(cx);
            (nav.can_go_back(), nav.can_go_forward())
        };

        let back = round_button("back", IconName::ChevronLeft, can_back, theme::BACKGROUND)
            .on_click(cx.listener(|this, _, _, cx| {
                this.nav.update(cx, |nav, cx| nav.back(cx));
            }));
        let forward = round_button(
            "forward",
            IconName::ChevronRight,
            can_forward,
            theme::BACKGROUND,
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.nav.update(cx, |nav, cx| nav.forward(cx));
        }));
        let home = round_button("home", IconName::House, true, theme::ELEVATED)
            .size(px(48.))
            .on_click(|_, _, cx| nav::navigate(Route::Home, cx));

        let input = self.input(window, cx);
        self.sync_with_route(&input, window, cx);
        let has_text = !input.read(cx).value().is_empty();
        let focused = input.read(cx).focus_handle(cx).contains_focused(window, cx);
        let search = h_flex()
            .id("search")
            .h(px(48.))
            .w_full()
            .max_w(px(480.))
            .pl_3()
            .pr_2()
            .gap_2()
            .items_center()
            .rounded_full()
            .bg(rgb(theme::ELEVATED))
            .border_2()
            .border_color(rgb(if focused {
                theme::TEXT
            } else {
                theme::ELEVATED
            }))
            .hover(|s| s.bg(rgb(theme::ELEVATED_HOVER)))
            .cursor_text()
            // Keep the window-drag area underneath from claiming clicks.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| this.focus_search(window, cx)))
            .text_size(px(15.))
            .child(
                Icon::new(IconName::Search)
                    .size_5()
                    .text_color(rgb(theme::TEXT_MUTED)),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&input)
                        .appearance(false)
                        .bordered(false)
                        .focus_bordered(false),
                ),
            )
            .when(has_text, |d| {
                d.child(
                    round_button("search-clear", IconName::Close, true, theme::ELEVATED)
                        .tooltip(|window, cx| Tooltip::new("Clear").build(window, cx))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.clear(false, window, cx);
                        })),
                )
            })
            .child(
                round_button(
                    "search-browse",
                    IconName::LayoutDashboard,
                    true,
                    theme::ELEVATED,
                )
                .tooltip(|window, cx| Tooltip::new("Browse all").build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| {
                    // The click is for this button, not the field around it.
                    cx.stop_propagation();
                    this.clear(true, window, cx);
                })),
            );

        let avatar = div()
            .id("profile")
            .size(px(32.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(rgb(theme::ACCENT))
            .cursor_pointer()
            .text_size(px(14.))
            .font_weight(FontWeight::BOLD)
            .text_color(rgb(0x000000))
            .child(self.initial.clone());

        h_flex()
            .h(theme::TOP_BAR_HEIGHT)
            .w_full()
            .flex_none()
            .px(theme::GAP)
            .items_center()
            .window_control_area(WindowControlArea::Drag)
            .child(
                // Left: clear of the traffic lights, then the history arrows.
                h_flex()
                    .w(theme::SIDE_PANEL_WIDTH)
                    .flex_none()
                    .pl(theme::TRAFFIC_LIGHTS_WIDTH)
                    .gap_2()
                    .child(back)
                    .child(forward),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .justify_center()
                    .child(home)
                    .child(search),
            )
            .child(
                h_flex()
                    .w(theme::SIDE_PANEL_WIDTH)
                    .flex_none()
                    .justify_end()
                    .pr_2()
                    .child(avatar),
            )
    }
}
