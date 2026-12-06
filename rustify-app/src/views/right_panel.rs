//! The right panel: Now Playing, Queue and Connect, one at a time.
//!
//! Which one shows (or none) is [`PanelState`], a global entity the player bar
//! toggles and `RustifyApp` reads to decide whether the panel or the collapsed
//! strip is drawn. The panel itself renders whatever the playback state says.

use std::sync::Arc;

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FontWeight, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px, rgb,
};
use gpui_component::{Icon, h_flex, v_flex};
use gpui_kit_assets::IconName;
use rustify_model::Track;

use super::player_parts::{CoverCache, artist_links, cover_url};
use crate::{
    nav::{self, Route},
    playback::{self, PlaybackState},
    theme,
};

/// Rows shown in the queue lists. Playlists can hold thousands of tracks.
const QUEUE_ROWS: usize = 100;
const PANEL_PADDING: f32 = 16.;
/// The big cover fills the panel's width inside the padding.
const BIG_COVER: f32 = 268.;

/// Sent when the user clicks the panel's close button.
pub struct CloseRequested;

/// What the right panel shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelMode {
    /// Only the collapsed strip is drawn.
    Closed,
    NowPlaying,
    Queue,
    Connect,
}

/// The panel's mode, shared between the player bar's toggles, the collapsed
/// strip and the panel. Created by `playback::init`.
pub struct PanelState {
    mode: PanelMode,
}

struct PanelGlobal(Entity<PanelState>);

impl Global for PanelGlobal {}

impl PanelState {
    /// The panel starts open on Now Playing.
    pub fn init(cx: &mut App) {
        let state = cx.new(|_| PanelState {
            mode: PanelMode::NowPlaying,
        });
        cx.set_global(PanelGlobal(state));
    }

    pub fn global(cx: &App) -> Entity<PanelState> {
        cx.global::<PanelGlobal>().0.clone()
    }

    pub fn mode(&self) -> PanelMode {
        self.mode
    }

    pub fn is_open(&self) -> bool {
        self.mode != PanelMode::Closed
    }

    pub fn set(&mut self, mode: PanelMode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            cx.notify();
        }
    }

    /// Shows `mode`, or closes the panel if it is already showing.
    pub fn toggle(&mut self, mode: PanelMode, cx: &mut Context<Self>) {
        let next = if self.mode == mode {
            PanelMode::Closed
        } else {
            mode
        };
        self.set(next, cx);
    }
}

pub struct RightPanel {
    playback: Entity<PlaybackState>,
    panel: Entity<PanelState>,
    covers: CoverCache,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CloseRequested> for RightPanel {}

impl RightPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let playback = playback::state(cx);
        let panel = PanelState::global(cx);
        let subscriptions = vec![
            cx.observe(&playback, |_, _, cx| cx.notify()),
            cx.observe(&panel, |_, _, cx| cx.notify()),
        ];
        Self {
            playback,
            panel,
            covers: CoverCache::default(),
            _subscriptions: subscriptions,
        }
    }

    fn cover(
        &mut self,
        track: Option<&Track>,
        size: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let url = track.and_then(|track| cover_url(track, size));
        match self.covers.get(url, px(size), cx) {
            Some(cover) => cover.into_any_element(),
            None => div()
                .size(px(size))
                .flex_none()
                .rounded(px(4.))
                .bg(rgb(theme::ELEVATED))
                .into_any_element(),
        }
    }

    /// One queue row: small cover, title, artists.
    fn track_row(
        &mut self,
        id: impl Into<SharedString>,
        track: Option<Arc<Track>>,
        highlight: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let id: SharedString = id.into();
        let art = self.cover(track.as_deref(), 40., cx);
        let title_color = if highlight {
            theme::ACCENT
        } else {
            theme::TEXT
        };
        let text = match &track {
            Some(track) => v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(14.))
                        .text_color(rgb(title_color))
                        .truncate()
                        .child(SharedString::from(track.name.to_string())),
                )
                .child(artist_links(
                    track,
                    format!("{id}-artist"),
                    px(13.),
                    theme::TEXT_MUTED,
                    theme::TEXT,
                ))
                .into_any_element(),
            None => div()
                .flex_1()
                .text_size(px(14.))
                .text_color(rgb(theme::TEXT_FAINT))
                .child("Loading\u{2026}")
                .into_any_element(),
        };
        h_flex()
            .id(id)
            .w_full()
            .gap_3()
            .px_2()
            .py_1()
            .rounded(px(4.))
            .items_center()
            .hover(|s| s.bg(rgb(theme::PANEL_HOVER)))
            .child(art)
            .child(text)
            .into_any_element()
    }

    fn header(&self, title: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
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
                    .child(title),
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
            )
    }

    fn now_playing(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let (current, next, next_label) = {
            let state = self.playback.read(cx);
            let next = state
                .queue()
                .next_items(1)
                .first()
                .map(|&id| (id, state.track(id).cloned()));
            let label = match (state.queue().user_queue().next(), next.as_ref()) {
                (Some(_), _) => "Next in queue".to_string(),
                (None, Some(&(id, _))) if state.queue().is_autoplay_item(id) => {
                    AUTOPLAY_LABEL.to_string()
                }
                (None, _) => state.context().and_then(|c| c.name.clone()).map_or_else(
                    || "Next in queue".to_string(),
                    |name| format!("Next from: {name}"),
                ),
            };
            (state.current_track().cloned(), next, label)
        };

        let Some(track) = current else {
            return empty_message("Nothing playing", "Play something and it shows up here.");
        };

        let cover = self.cover(Some(&track), BIG_COVER, cx);
        // The cache is keyed by size, so the big cover loads the larger image.
        let mut content = v_flex()
            .px(px(PANEL_PADDING))
            .pb_4()
            .gap_3()
            .child(div().rounded(px(8.)).overflow_hidden().child(cover))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(24.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT))
                            .child(SharedString::from(track.name.to_string())),
                    )
                    .child(artist_links(
                        &track,
                        "np-artist",
                        px(16.),
                        theme::TEXT_MUTED,
                        theme::TEXT,
                    )),
            );

        if let Some((id, next_track)) = next {
            let row = self.track_row(format!("np-next-{}", id.id), next_track, false, cx);
            content = content.child(
                v_flex()
                    .mt_2()
                    .p_3()
                    .gap_2()
                    .rounded(px(8.))
                    .bg(rgb(theme::PANEL_HOVER))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT))
                            .child(SharedString::from(next_label)),
                    )
                    .child(row),
            );
        }

        div()
            .id("now-playing-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(content)
            .into_any_element()
    }

    fn queue(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let (current, user, upcoming, autoplay, context_name) = {
            let state = self.playback.read(cx);
            let queue = state.queue();
            let user: Vec<_> = queue
                .user_queue()
                .map(|id| (id, state.track(id).cloned()))
                .collect();
            // Autoplay items come after the context, so they are the tail.
            let (autoplay, upcoming): (Vec<_>, Vec<_>) = queue
                .upcoming(QUEUE_ROWS)
                .into_iter()
                .map(|id| (id, state.track(id).cloned()))
                .partition(|&(id, _)| queue.is_autoplay_item(id));
            (
                state.current_track().cloned(),
                user,
                upcoming,
                autoplay,
                state.context().and_then(|c| c.name.clone()),
            )
        };
        let has_current = self.playback.read(cx).current_id().is_some();

        if !has_current && user.is_empty() && upcoming.is_empty() && autoplay.is_empty() {
            return queue_empty_state();
        }

        let mut list = v_flex().px_2().pb_4().gap_1();
        list = list.child(section_title("Now playing"));
        let now_row = self.track_row("q-now", current, true, cx);
        list = list.child(now_row);

        if !user.is_empty() {
            list = list.child(section_title("Next in queue"));
            for (index, (_, track)) in user.into_iter().enumerate() {
                let row = self.track_row(format!("q-user-{index}"), track, false, cx);
                list = list.child(row);
            }
        }
        if !upcoming.is_empty() {
            let title = match context_name {
                Some(name) => format!("Next from: {name}"),
                None => "Next up".to_string(),
            };
            list = list.child(section_title(title));
            for (index, (_, track)) in upcoming.into_iter().enumerate() {
                let row = self.track_row(format!("q-next-{index}"), track, false, cx);
                list = list.child(row);
            }
        }
        if !autoplay.is_empty() {
            list = list.child(section_title(AUTOPLAY_LABEL));
            for (index, (_, track)) in autoplay.into_iter().enumerate() {
                let row = self.track_row(format!("q-autoplay-{index}"), track, false, cx);
                list = list.child(row);
            }
        }

        div()
            .id("queue-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(list)
            .into_any_element()
    }
}

/// The heading for the tracks Spotify's radio adds after the queue.
const AUTOPLAY_LABEL: &str = "Next from: Autoplay";

fn section_title(title: impl Into<SharedString>) -> impl IntoElement {
    div()
        .px_2()
        .pt_3()
        .pb_1()
        .text_size(px(14.))
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(theme::TEXT_MUTED))
        .child(title.into())
}

fn empty_message(title: &'static str, hint: &'static str) -> gpui::AnyElement {
    v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_2()
        .px_6()
        .child(
            div()
                .text_size(px(16.))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(theme::TEXT))
                .child(title),
        )
        .child(
            div()
                .text_size(px(14.))
                .text_color(rgb(theme::TEXT_MUTED))
                .child(hint),
        )
        .into_any_element()
}

fn queue_empty_state() -> gpui::AnyElement {
    v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_3()
        .px_6()
        .child(
            Icon::new(IconName::ListMusic)
                .size_8()
                .text_color(rgb(theme::TEXT_MUTED)),
        )
        .child(
            div()
                .text_size(px(20.))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(theme::TEXT))
                .child("Add to your queue"),
        )
        .child(
            div()
                .text_size(px(14.))
                .text_color(rgb(theme::TEXT_MUTED))
                .child("Choose \u{201c}Add to queue\u{201d} from a track\u{2019}s menu."),
        )
        .child(
            div()
                .id("queue-find")
                .mt_2()
                .px_5()
                .py_2()
                .rounded_full()
                .bg(rgb(theme::TEXT))
                .text_color(rgb(0x000000))
                .text_size(px(14.))
                .font_weight(FontWeight::BOLD)
                .cursor_pointer()
                .on_click(|_, _, cx| nav::navigate(Route::Search("".into()), cx))
                .child("Find something to play"),
        )
        .into_any_element()
}

/// Placeholder: listing devices needs `GET /v1/me/player/devices`, which is
/// not wired up yet.
fn connect_view() -> gpui::AnyElement {
    v_flex()
        .px_4()
        .gap_3()
        .child(
            h_flex()
                .gap_3()
                .p_3()
                .rounded(px(8.))
                .bg(rgb(theme::PANEL_HOVER))
                .items_center()
                .child(
                    Icon::new(IconName::MonitorSpeaker)
                        .size_6()
                        .text_color(rgb(theme::ACCENT)),
                )
                .child(
                    v_flex()
                        .child(
                            div()
                                .text_size(px(14.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(theme::ACCENT))
                                .child("This computer"),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child("Rustify"),
                        ),
                ),
        )
        .child(
            div()
                .text_size(px(13.))
                .text_color(rgb(theme::TEXT_MUTED))
                .child("Other devices will be listed here once device switching is built."),
        )
        .into_any_element()
}

impl Render for RightPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.panel.read(cx).mode();
        let (title, body) = match mode {
            PanelMode::Queue => ("Queue", self.queue(cx)),
            PanelMode::Connect => ("Connect to a device", connect_view()),
            PanelMode::NowPlaying | PanelMode::Closed => ("Now playing", self.now_playing(cx)),
        };
        v_flex()
            .size_full()
            .child(self.header(title, cx))
            .child(body)
    }
}
