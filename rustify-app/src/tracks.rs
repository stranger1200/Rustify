//! A 10,000-row track table on gpui-component's `DataTable`.
//!
//! The table body is a `uniform_list`, so only the visible rows are built each
//! frame; `td_calls` counts cell renders so the self-test can prove that.

use std::{cell::Cell, rc::Rc, time::Duration};

use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ObjectFit, ParentElement, Render,
    SharedString, Styled, StyledImage as _, Subscription, Window, div, img, px, rgb,
};
use gpui_component::{
    ActiveTheme as _, Sizable as _, Size, h_flex,
    table::{Column, DataTable, TableDelegate, TableEvent, TableState},
    v_flex,
};

use crate::{
    covers::{ALBUMS, COVER_64, cover_url},
    playback::format_time,
};

pub const TRACK_COUNT: usize = 10_000;
pub const ROW_HEIGHT: f32 = 56.;

struct Track {
    title: SharedString,
    artist: SharedString,
    album: SharedString,
    cover: SharedString,
    duration: SharedString,
}

fn fake_tracks() -> Vec<Track> {
    const WORDS: &[&str] = &[
        "Midnight", "Echo", "Golden", "River", "Neon", "Silent", "Electric", "Paper", "Velvet",
        "Ocean", "Glass", "Fire", "Summer", "Shadow", "Signal", "Static",
    ];
    (0..TRACK_COUNT)
        .map(|i| {
            let (hash, album, artist) = ALBUMS[i % ALBUMS.len()];
            let secs = 120 + (i * 37) % 240;
            Track {
                title: format!("{} {} #{}", WORDS[i % 16], WORDS[(i / 16) % 16], i + 1).into(),
                artist: artist.into(),
                album: album.into(),
                cover: cover_url(COVER_64, hash).into(),
                duration: format_time(Duration::from_secs(secs as u64)).into(),
            }
        })
        .collect()
}

pub struct TrackDelegate {
    tracks: Vec<Track>,
    columns: Vec<Column>,
    /// Cells rendered since the counter was last reset.
    pub td_calls: Rc<Cell<u64>>,
}

impl TrackDelegate {
    fn new() -> Self {
        Self {
            tracks: fake_tracks(),
            columns: vec![
                Column::new("ix", "#")
                    .width(px(56.))
                    .text_right()
                    .resizable(false),
                Column::new("title", "Title").width(px(320.)),
                Column::new("artist", "Artist").width(px(200.)),
                Column::new("album", "Album").width(px(220.)),
                Column::new("duration", "Duration")
                    .width(px(90.))
                    .text_right(),
            ],
            td_calls: Rc::default(),
        }
    }
}

impl TableDelegate for TrackDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.tracks.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.columns[col_ix].clone()
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        self.td_calls.set(self.td_calls.get() + 1);
        let muted = cx.theme().muted_foreground;
        let track = &self.tracks[row_ix];
        match col_ix {
            0 => div()
                .text_color(muted)
                .child(SharedString::from((row_ix + 1).to_string()))
                .into_any_element(),
            1 => h_flex()
                .gap_3()
                .min_w_0()
                .child(
                    img(track.cover.clone())
                        .size(px(40.))
                        .flex_none()
                        .rounded(px(4.))
                        .object_fit(ObjectFit::Cover)
                        .with_loading(|| div().size_full().bg(rgb(0x2a2a2a)).into_any_element()),
                )
                .child(
                    v_flex()
                        .min_w_0()
                        .child(div().truncate().child(track.title.clone()))
                        .child(
                            div()
                                .text_sm()
                                .text_color(muted)
                                .truncate()
                                .child(track.artist.clone()),
                        ),
                )
                .into_any_element(),
            2 => div()
                .text_color(muted)
                .truncate()
                .child(track.artist.clone())
                .into_any_element(),
            3 => div()
                .text_color(muted)
                .truncate()
                .child(track.album.clone())
                .into_any_element(),
            _ => div()
                .text_color(muted)
                .child(track.duration.clone())
                .into_any_element(),
        }
    }
}

pub struct TrackListView {
    pub table: Entity<TableState<TrackDelegate>>,
    pub td_calls: Rc<Cell<u64>>,
    selected: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

impl TrackListView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let delegate = TrackDelegate::new();
        let td_calls = delegate.td_calls.clone();
        let table = cx.new(|cx| {
            TableState::new(delegate, window, cx)
                .col_movable(false)
                .sortable(false)
        });
        let subscription = cx.subscribe(&table, |this, _, event: &TableEvent, cx| {
            if let TableEvent::SelectRow(ix) = event {
                this.selected = Some(*ix);
                eprintln!("track list: selected row {}", ix + 1);
                cx.notify();
            }
        });
        Self {
            table,
            td_calls,
            selected: None,
            _subscriptions: vec![subscription],
        }
    }
}

impl Render for TrackListView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let selected = match self.selected {
            Some(ix) => format!("Selected: row {}", ix + 1),
            None => "Click a row to select it".to_string(),
        };
        v_flex()
            .size_full()
            .p_6()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_end()
                    .child(
                        div()
                            .text_3xl()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(format!("Liked Songs · {TRACK_COUNT} songs")),
                    )
                    .child(div().text_sm().text_color(muted).child(selected)),
            )
            .child(
                DataTable::new(&self.table)
                    .with_size(Size::Size(px(ROW_HEIGHT)))
                    .stripe(false)
                    .bordered(false),
            )
    }
}
