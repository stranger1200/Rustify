//! The Liked Songs page: the playlist layout (see `playlist.rs`) over the
//! user's saved tracks, with the purple heart tile.

use gpui::{AppContext as _, Context, Entity, IntoElement, Render, Subscription, Window};
use im::Vector;
use rustify_model::error::Error;
use rustify_services::webapi::{PlaylistEntry, WebApi};

use super::{
    PageView,
    playlist::{CollectionView, Head, RetryRequested, Status},
    track_table::TableColumns,
};
use crate::{
    backend::Backend,
    loader::{Loader, Resource, Slot},
};

/// The user's saved tracks, newest first. Key: `"me"`.
pub struct SavedItems;

impl Resource for SavedItems {
    type Value = Vector<PlaylistEntry>;

    fn fetch(_key: &str) -> Result<Self::Value, Error> {
        WebApi::global().get_saved_items()
    }
}

const KEY: &str = "me";

pub struct LikedSongsPage {
    items: Entity<Slot<Vector<PlaylistEntry>>>,
    view: Entity<CollectionView>,
    _subscriptions: Vec<Subscription>,
}

impl LikedSongsPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let items = Loader::get::<SavedItems>(KEY, cx);
        let view = cx.new(|cx| {
            let mut view = CollectionView::new("liked-songs", TableColumns::playlist(), cx);
            view.set_liked_art(cx);
            view
        });
        let subscriptions = vec![
            cx.observe(&items, |this, _, cx| this.sync(cx)),
            cx.subscribe(&view, |this, _, _: &RetryRequested, cx| {
                Loader::refresh::<SavedItems>(KEY, cx);
                this.sync(cx);
            }),
        ];
        let mut page = Self {
            items,
            view,
            _subscriptions: subscriptions,
        };
        page.sync(cx);
        page
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let (entries, status) = {
            let slot = self.items.read(cx);
            let status = match (slot.value(), slot.error()) {
                (None, Some(err)) => Status::Failed(err.to_string().into()),
                (None, None) => Status::Loading,
                (Some(_), _) => Status::Ready,
            };
            (slot.value().cloned(), status)
        };
        let count = entries.as_ref().map(Vector::len);
        let secs = entries
            .as_ref()
            .map(|e| e.iter().map(|e| e.track.duration.as_secs()).sum());
        let username = cx
            .global::<Backend>()
            .username()
            .map(|name| name.to_string());
        let head = Head {
            label: "Playlist".into(),
            title: Some("Liked Songs".into()),
            owner: username.map(|name| (name.clone().into(), name.into())),
            stats: super::playlist::stats_text(count, secs),
            context_uri: None,
            share_url: None,
        };
        self.view.update(cx, |view, cx| {
            view.set_head(head, cx);
            if let Some(entries) = &entries {
                // Everything on this page is saved by definition.
                let saved = vec![Some(true); entries.len()];
                view.table()
                    .update(cx, |table, cx| table.set_saved(saved, cx));
                view.set_rows(entries.clone(), cx);
            }
            view.set_status(status, count, cx);
        });
    }
}

impl PageView for LikedSongsPage {
    fn activate(&mut self, cx: &mut Context<Self>) {
        Loader::get::<SavedItems>(KEY, cx);
    }
}

impl Render for LikedSongsPage {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.view.clone()
    }
}
