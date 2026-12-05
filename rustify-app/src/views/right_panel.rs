//! The right panel. Only an empty "Now playing" placeholder for now; the
//! Now Playing, Queue and Connect views will replace the body.

use gpui::{
    Context, EventEmitter, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Window, div, px, rgb,
};
use gpui_component::{Icon, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::theme;

/// Sent when the user clicks the panel's close button.
pub struct CloseRequested;

pub struct RightPanel;

impl EventEmitter<CloseRequested> for RightPanel {}

impl Render for RightPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .px_4()
                    .pt_3()
                    .pb_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(16.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT))
                            .child("Now playing"),
                    )
                    .child(
                        div()
                            .id("right-panel-close")
                            .size(px(32.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .cursor_pointer()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .hover(|s| s.bg(rgb(theme::PANEL_HOVER)).text_color(rgb(theme::TEXT)))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(CloseRequested)))
                            .child(Icon::new(IconName::Close).size_4()),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px_4()
                    .text_size(px(14.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Nothing playing"),
            )
    }
}
