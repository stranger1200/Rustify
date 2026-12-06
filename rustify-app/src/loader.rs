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
//!   next to it. A failed fetch is retried after a short backoff (15 s,
//!   doubling up to 5 minutes while it keeps failing), independent of
//!   `R::TTL`: a cover that failed once (offline, rate limit) is not grey until
//!   restart, and a request is never repeated every frame.
//! * A panic inside `R::fetch` is caught and becomes an error, so a slot never
//!   stays "loading" forever.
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
    panic::{self, AssertUnwindSafe},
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
    /// When the last fetch SUCCEEDED. `None` for a slot that was seeded or has
    /// never loaded, which makes it stale at once.
    fetched_at: Option<Instant>,
    /// When the most recent fetch failed; `None` once one succeeds again.
    failed_at: Option<Instant>,
    /// How many fetches in a row have failed.
    failures: u32,
    /// A refresh was asked for while a fetch was in flight: that fetch's answer
    /// may predate the change, so it is dropped and a new fetch starts.
    refresh_pending: bool,
}

/// The first retry after a failed fetch waits this long...
const RETRY_BASE: Duration = Duration::from_secs(15);
/// ...doubling with every further failure, up to this.
const RETRY_MAX: Duration = Duration::from_secs(5 * 60);

/// How long to wait before retrying after `failures` failed fetches in a row.
fn retry_backoff(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(8);
    RETRY_BASE.saturating_mul(1 << doublings).min(RETRY_MAX)
}

impl<V> Slot<V> {
    fn empty() -> Self {
        Self {
            value: None,
            error: None,
            loading: false,
            fetched_at: None,
            failed_at: None,
            failures: 0,
            refresh_pending: false,
        }
    }

    /// Whether `Loader::get` should start a fetch at `now`: nothing is in
    /// flight and either the last fetch failed long enough ago (the backoff,
    /// not the TTL) or the last good one is older than `ttl`.
    fn needs_fetch(&self, now: Instant, ttl: Duration) -> bool {
        if self.loading {
            return false;
        }
        let since = |at: Instant| now.saturating_duration_since(at);
        match self.failed_at {
            Some(failed_at) => since(failed_at) >= retry_backoff(self.failures),
            None => self.fetched_at.is_none_or(|at| since(at) >= ttl),
        }
    }

    /// A caller wants fresh data now. True: start a fetch. False: one is in
    /// flight, and a new one starts when it ends.
    fn request_refresh(&mut self) -> bool {
        if self.loading {
            self.refresh_pending = true;
            false
        } else {
            true
        }
    }

    /// Applies a finished fetch. True: a refresh was requested meanwhile, the
    /// result was dropped and the caller must start another fetch.
    fn finish(
        &mut self,
        result: Result<V, Error>,
        merge: impl FnOnce(Option<V>, V) -> V,
        now: Instant,
    ) -> bool {
        self.loading = false;
        if std::mem::take(&mut self.refresh_pending) {
            return true;
        }
        match result {
            Ok(value) => {
                self.value = Some(merge(self.value.take(), value));
                self.error = None;
                self.fetched_at = Some(now);
                self.failed_at = None;
                self.failures = 0;
            }
            Err(err) => {
                self.error = Some(err);
                self.failed_at = Some(now);
                self.failures = self.failures.saturating_add(1);
            }
        }
        false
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
        if slot.read(cx).needs_fetch(Instant::now(), R::TTL) {
            Self::start_fetch::<R>(&slot, key, cx);
        }
        slot
    }

    /// Starts loading `key` without returning the slot, e.g. on link hover.
    #[allow(dead_code)] // part of the API for the pages
    pub fn prefetch<R: Resource>(key: &str, cx: &mut App) {
        Self::get::<R>(key, cx);
    }

    /// Refetches `key` now, e.g. after the user changed it. If a fetch is
    /// already running its answer may predate the change, so it is dropped and
    /// a new fetch starts as soon as it ends.
    pub fn refresh<R: Resource>(key: &str, cx: &mut App) {
        let slot = Self::slot::<R>(key, cx);
        if slot.update(cx, |slot, _| slot.request_refresh()) {
            Self::start_fetch::<R>(&slot, key, cx);
        }
    }

    /// The slot for `key` WITHOUT loading anything, for pages that must not
    /// start requests (e.g. while signed out).
    pub fn peek<R: Resource>(key: &str, cx: &mut App) -> Entity<Slot<R::Value>> {
        Self::slot::<R>(key, cx)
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
            async move { fetch_caught::<R>(&key) }
        });
        let weak = slot.downgrade();
        cx.spawn(async move |cx| {
            let result = task.await;
            // The update fails only if every handle to the slot is gone; the
            // Loader holds one forever, so this does not happen in practice.
            let refetch = weak
                .update(cx, |slot, cx| {
                    if let Err(err) = &result {
                        log::warn!("loading {key} failed: {err}");
                    }
                    let refetch = slot.finish(result, R::merge, Instant::now());
                    cx.notify();
                    refetch
                })
                .unwrap_or(false);
            if refetch {
                cx.update(|cx| {
                    if let Some(slot) = weak.upgrade() {
                        Self::start_fetch::<R>(&slot, &key, cx);
                    }
                });
            }
        })
        .detach();
    }
}

/// `R::fetch`, with a panic turned into an error: the slot must leave
/// "loading" whatever the fetch does.
fn fetch_caught<R: Resource>(key: &str) -> Result<R::Value, Error> {
    panic::catch_unwind(AssertUnwindSafe(|| R::fetch(key))).unwrap_or_else(|payload| {
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("unknown panic");
        Err(Error::WebApiError(format!("loading panicked: {message}")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: Duration = Duration::from_secs(60);

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn err() -> Error {
        Error::WebApiError("boom".into())
    }

    fn replace(_old: Option<u32>, new: u32) -> u32 {
        new
    }

    #[test]
    fn backoff_doubles_and_is_capped() {
        assert_eq!(retry_backoff(0), secs(15));
        assert_eq!(retry_backoff(1), secs(15));
        assert_eq!(retry_backoff(2), secs(30));
        assert_eq!(retry_backoff(3), secs(60));
        assert_eq!(retry_backoff(5), secs(240));
        assert_eq!(retry_backoff(6), secs(300));
        assert_eq!(retry_backoff(u32::MAX), secs(300));
    }

    #[test]
    fn empty_slot_needs_a_fetch() {
        let slot = Slot::<u32>::empty();
        assert!(slot.needs_fetch(Instant::now(), TTL));
    }

    #[test]
    fn fresh_value_is_kept_until_the_ttl() {
        let t0 = Instant::now();
        let mut slot = Slot::<u32>::empty();
        slot.loading = true;
        assert!(!slot.finish(Ok(1), replace, t0));
        assert!(!slot.needs_fetch(t0 + secs(59), TTL));
        assert!(slot.needs_fetch(t0 + secs(60), TTL));
    }

    #[test]
    fn an_endless_ttl_never_refreshes_a_loaded_value() {
        let t0 = Instant::now();
        let mut slot = Slot::<u32>::empty();
        slot.finish(Ok(1), replace, t0);
        assert!(!slot.needs_fetch(t0 + secs(100_000), Duration::MAX));
    }

    #[test]
    fn nothing_starts_while_a_fetch_is_in_flight() {
        let mut slot = Slot::<u32>::empty();
        slot.loading = true;
        assert!(!slot.needs_fetch(Instant::now() + secs(10_000), TTL));
    }

    #[test]
    fn a_failure_is_retried_after_the_backoff_even_with_an_endless_ttl() {
        let t0 = Instant::now();
        let mut slot = Slot::<u32>::empty();
        slot.finish(Err(err()), replace, t0);
        assert!(slot.error().is_some());
        assert!(!slot.needs_fetch(t0 + secs(14), Duration::MAX));
        assert!(slot.needs_fetch(t0 + secs(15), Duration::MAX));

        // A second failure in a row waits longer.
        let t1 = t0 + secs(15);
        slot.finish(Err(err()), replace, t1);
        assert!(!slot.needs_fetch(t1 + secs(29), Duration::MAX));
        assert!(slot.needs_fetch(t1 + secs(30), Duration::MAX));
    }

    #[test]
    fn a_failed_refresh_keeps_the_old_value_and_backs_off() {
        let t0 = Instant::now();
        let mut slot = Slot::<u32>::empty();
        slot.finish(Ok(7), replace, t0);
        let t1 = t0 + secs(60);
        slot.finish(Err(err()), replace, t1);
        assert_eq!(slot.value(), Some(&7));
        assert!(!slot.needs_fetch(t1 + secs(14), TTL));
        assert!(slot.needs_fetch(t1 + secs(15), TTL));
    }

    #[test]
    fn a_success_clears_the_failure_state() {
        let t0 = Instant::now();
        let mut slot = Slot::<u32>::empty();
        slot.finish(Err(err()), replace, t0);
        slot.finish(Ok(2), replace, t0 + secs(20));
        assert!(slot.error().is_none());
        assert_eq!(slot.failures, 0);
        assert!(!slot.needs_fetch(t0 + secs(21), TTL));
    }

    #[test]
    fn a_seeded_slot_is_stale_at_once() {
        let mut slot = Slot::<u32>::empty();
        slot.value = Some(3);
        assert!(slot.needs_fetch(Instant::now(), TTL));
    }

    #[test]
    fn refresh_while_loading_drops_the_in_flight_result_and_refetches() {
        let t0 = Instant::now();
        let mut slot = Slot::<u32>::empty();
        slot.value = Some(1);

        // Idle: a refresh starts a fetch right away.
        assert!(slot.request_refresh());
        slot.loading = true;

        // In flight: the request is remembered, not started.
        assert!(!slot.request_refresh());
        assert!(slot.refresh_pending);

        // The older answer is dropped and a new fetch is asked for.
        assert!(slot.finish(Ok(2), replace, t0));
        assert_eq!(slot.value(), Some(&1));
        assert!(!slot.refresh_pending);

        // The new fetch's answer is applied.
        slot.loading = true;
        assert!(!slot.finish(Ok(3), replace, t0));
        assert_eq!(slot.value(), Some(&3));
    }

    struct Panics;
    impl Resource for Panics {
        type Value = u32;
        fn fetch(_key: &str) -> Result<u32, Error> {
            panic!("no config");
        }
    }

    struct Fine;
    impl Resource for Fine {
        type Value = u32;
        fn fetch(key: &str) -> Result<u32, Error> {
            Ok(key.len() as u32)
        }
    }

    #[test]
    fn a_panicking_fetch_becomes_an_error() {
        let err = fetch_caught::<Panics>("k").unwrap_err();
        assert!(err.to_string().contains("no config"), "{err}");
        assert_eq!(fetch_caught::<Fine>("abc").unwrap(), 3);
    }
}
