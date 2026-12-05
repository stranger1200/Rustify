//! The one way pages load data: a global cache with stale-while-revalidate.
//!
//! **Rule: a page never calls `WebApi` itself.** It names what it needs by
//! implementing [`Resource`] and asks the [`Loader`] for the [`Slot`] holding
//! it. That is what makes revisiting a page instant: the slot, and the value
//! in it, outlive the page.
//!
//! # How it works
//!
//! * A [`Resource`] is a kind of data (`MyPlaylists`, `PlaylistDetail`,
//!   `ImageResource`, ...) with a blocking `fetch(key)`. The key is a Spotify
//!   id or URI (or an image URL), as a string.
//! * `Loader::get::<R>(key, cx)` returns an `Entity<Slot<R::Value>>` for that
//!   `(R, key)`. The same entity comes back every time, so the cache is simply
//!   "the slot already has a value".
//!   - First request for a key: the slot starts empty and loads on a
//!     background thread (`cx.background_executor()`, since `WebApi` blocks).
//!   - Cached and fresh (younger than `R::TTL`): nothing happens.
//!   - Cached but stale: the value stays and a background refresh starts.
//! * When a fetch finishes the slot is updated and `cx.notify()`ed, so every
//!   view that observes it re-renders.
//! * A slot keeps its last good value when a refresh fails; the error is kept
//!   next to it. A failed fetch counts as an attempt, so it is retried only
//!   after `R::TTL`, never every frame.
//!
//! # Using it from a view
//!
//! ```ignore
//! struct AlbumPage {
//!     slot: Entity<Slot<Album>>,
//!     _observe: Subscription,
//! }
//! impl AlbumPage {
//!     fn new(id: &str, cx: &mut Context<Self>) -> Self {
//!         let slot = Loader::get::<AlbumDetail>(id, cx);        // starts loading
//!         let _observe = cx.observe(&slot, |_, _, cx| cx.notify()); // re-render on change
//!         Self { slot, _observe }
//!     }
//! }
//! // in render():  let slot = self.slot.read(cx);
//! //   slot.value()      -> Some(&Album) once loaded (also while refreshing)
//! //   slot.error()      -> Some(&Error) if the last fetch failed
//! //   slot.is_loading() -> a fetch is in flight
//! // Show a spinner only for `slot.value().is_none() && slot.is_loading()`.
//! ```
//!
//! Call `Loader::get` from constructors and event handlers, **not from
//! `render`** (render runs every frame; the call is cheap but allocates a key).
//! A cached page view is not rebuilt when you navigate back to it, so refresh
//! on revisit from [`crate::views::PageView::activate`], which calls `get`
//! again.
//!
//! Other entry points: [`Loader::seed`] (fill a slot with data you already
//! have, e.g. playlist rows that came with the list, so the page opens
//! instantly), [`Loader::refresh`] (force a refetch after a write),
//! [`Loader::prefetch`] (start loading for a hover). A fetch for one slot never
//! blocks another.
//!
//! Known limits: slots are never evicted (images are small encoded bytes), and
//! all fetches share GPUI's background pool.

use std::{
    any::{Any, TypeId},
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{App, AppContext as _, Entity, Global};
use rustify_model::error::Error;

/// A kind of loadable data. Implement it next to the view that uses it.
pub trait Resource: 'static {
    /// What a fetch produces. Crosses from the background thread to the UI.
    type Value: Send + 'static;

    /// How long a loaded value counts as fresh. After this, the next `get`
    /// refreshes it in the background (the old value stays visible).
    const TTL: Duration = Duration::from_secs(60);

    /// Blocking fetch (e.g. a `WebApi` call). Runs on a background thread.
    fn fetch(key: &str) -> Result<Self::Value, Error>;

    /// Combines the slot's previous value (if any) with a freshly fetched one.
    /// The default replaces it. Override when a refresh can come back with less
    /// than what the slot already holds (e.g. a field a different endpoint
    /// filled in). Runs on the UI thread, so keep it cheap.
    fn merge(_old: Option<Self::Value>, new: Self::Value) -> Self::Value {
        new
    }
}

/// Everything known about one `(Resource, key)`. Read it in `render`.
pub struct Slot<V> {
    value: Option<V>,
    error: Option<Error>,
    loading: bool,
    /// When the last fetch finished (success or failure). `None` for a slot
    /// that was seeded or has never finished, which makes it stale at once.
    attempted_at: Option<Instant>,
}

impl<V> Slot<V> {
    fn empty() -> Self {
        Self {
            value: None,
            error: None,
            loading: false,
            attempted_at: None,
        }
    }

    /// The value, if one was ever loaded. It stays while a refresh runs.
    pub fn value(&self) -> Option<&V> {
        self.value.as_ref()
    }

    /// Why the last fetch failed, if it did.
    pub fn error(&self) -> Option<&Error> {
        self.error.as_ref()
    }

    /// A fetch is in flight (first load or background refresh).
    pub fn is_loading(&self) -> bool {
        self.loading
    }
}

type Key = (TypeId, Arc<str>);

/// The cache. Installed once with [`Loader::init`]; all access is through its
/// associated functions, which take any `&mut App` (a `Context<T>` works too).
#[derive(Default)]
pub struct Loader {
    /// Each value is an `Entity<Slot<R::Value>>` for the `R` in the key.
    slots: HashMap<Key, Box<dyn Any>>,
}

impl Global for Loader {}

impl Loader {
    pub fn init(cx: &mut App) {
        cx.set_global(Loader::default());
    }

    /// The slot for `key`, loading or refreshing it if needed (see module docs).
    pub fn get<R: Resource>(key: &str, cx: &mut App) -> Entity<Slot<R::Value>> {
        let slot = Self::slot::<R>(key, cx);
        let stale = {
            let slot = slot.read(cx);
            !slot.loading && slot.attempted_at.is_none_or(|at| at.elapsed() >= R::TTL)
        };
        if stale {
            Self::start_fetch::<R>(&slot, key, cx);
        }
        slot
    }

    /// Starts loading `key` without returning the slot, e.g. on link hover.
    #[allow(dead_code)] // part of the API for the pages
    pub fn prefetch<R: Resource>(key: &str, cx: &mut App) {
        Self::get::<R>(key, cx);
    }

    /// Refetches `key` now (unless a fetch is already running), e.g. after the
    /// user changed it.
    #[allow(dead_code)] // part of the API for the pages
    pub fn refresh<R: Resource>(key: &str, cx: &mut App) {
        let slot = Self::slot::<R>(key, cx);
        if !slot.read(cx).loading {
            Self::start_fetch::<R>(&slot, key, cx);
        }
    }

    /// Puts `value` in the slot if it has none, so a page can render at once
    /// with data that arrived elsewhere. The slot still counts as stale, so the
    /// next `get` refreshes it in the background.
    pub fn seed<R: Resource>(key: &str, value: R::Value, cx: &mut App) {
        let slot = Self::slot::<R>(key, cx);
        slot.update(cx, |slot, cx| {
            if slot.value.is_none() {
                slot.value = Some(value);
                cx.notify();
            }
        });
    }

    /// The existing slot entity, or a new empty one.
    fn slot<R: Resource>(key: &str, cx: &mut App) -> Entity<Slot<R::Value>> {
        let map_key: Key = (TypeId::of::<R>(), Arc::from(key));
        if let Some(existing) = cx.global::<Loader>().slots.get(&map_key) {
            let slot = existing
                .downcast_ref::<Entity<Slot<R::Value>>>()
                .expect("slot type matches its Resource")
                .clone();
            return slot;
        }
        let slot = cx.new(|_| Slot::<R::Value>::empty());
        cx.global_mut::<Loader>()
            .slots
            .insert(map_key, Box::new(slot.clone()));
        slot
    }

    fn start_fetch<R: Resource>(slot: &Entity<Slot<R::Value>>, key: &str, cx: &mut App) {
        // No `cx.notify()` for the flag: nothing needs to repaint for it.
        slot.update(cx, |slot, _| slot.loading = true);
        let key: Arc<str> = Arc::from(key);
        let task = cx.background_executor().spawn({
            let key = key.clone();
            async move { R::fetch(&key) }
        });
        let weak = slot.downgrade();
        cx.spawn(async move |cx| {
            let result = task.await;
            // Fails only if every handle to the slot is gone; the Loader holds
            // one forever, so this does not happen in practice.
            let _ = weak.update(cx, |slot, cx| {
                slot.loading = false;
                slot.attempted_at = Some(Instant::now());
                match result {
                    Ok(value) => {
                        slot.value = Some(R::merge(slot.value.take(), value));
                        slot.error = None;
                    }
                    Err(err) => {
                        log::warn!("loading {} failed: {err}", key);
                        slot.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
