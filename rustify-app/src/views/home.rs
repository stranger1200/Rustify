//! Home page (skeleton: just the heading until the shelves are built).

use gpui::{
    Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, rgb,
};

use super::PageView;
use crate::theme;

pub struct HomePage;

impl HomePage {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self
    }
}

impl PageView for HomePage {}

impl Render for HomePage {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("home-scroll")
            .size_full()
            .overflow_y_scroll()
            .p_6()
            .child(
                div()
                    .text_size(px(32.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT))
                    .child("Home"),
            )
    }
}
