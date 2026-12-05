//! The top bar: back/forward, Home, search field and profile. No panel behind
//! it; it sits on the window background and doubles as the window drag area.

use gpui::{
    Context, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, WindowControlArea, div,
    prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{Icon, h_flex};
use gpui_kit_assets::IconName;

use crate::{
    backend::Backend,
    nav::{self, Nav, Route},
    theme,
};

pub struct TopBar {
    nav: Entity<Nav>,
    initial: String,
    _observe: Subscription,
}

impl TopBar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let nav = Nav::global(cx);
        let observe = cx.observe(&nav, |_, _, cx| cx.notify());
        let initial = cx
            .global::<Backend>()
            .username()
            .and_then(|name| name.chars().next())
            .map_or_else(|| "?".to_string(), |c| c.to_uppercase().to_string());
        Self {
            nav,
            initial,
            _observe: observe,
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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

        // Placeholder: not editable yet.
        let search = h_flex()
            .id("search")
            .h(px(48.))
            .w_full()
            .max_w(px(480.))
            .px_3()
            .gap_2()
            .items_center()
            .rounded_full()
            .bg(rgb(theme::ELEVATED))
            .hover(|s| s.bg(rgb(theme::ELEVATED_HOVER)))
            .text_size(px(15.))
            .text_color(rgb(theme::TEXT_MUTED))
            .child(Icon::new(IconName::Search).size_5())
            .child("What do you want to play?");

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
