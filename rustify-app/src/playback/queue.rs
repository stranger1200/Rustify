//! The play queue: which item plays now, which come next, shuffle and repeat.
//!
//! Pure data, no GPUI and no engine, so the rules are unit tested. Rustify owns
//! the order entirely (the web player engine is only ever handed one track at
//! a time), which is what lets the Queue view show exactly what will play,
//! shuffle and repeat combine freely, and shuffling toggle without restarting
//! the current track.
//!
//! Two sources feed "what is next":
//!
//! * the **user queue**: items added with "Add to queue". They play before the
//!   rest of the context, in the order they were added, and survive starting a
//!   new context (as in Spotify);
//! * the **context**: the list a play request supplied, walked in `order`
//!   (identity, or a shuffle that starts with the current item).
//!
//! Autoplay tracks (the radio of the last track, see `playback.rs`) are
//! appended to the context while its last item plays, so the end of the
//! context is no longer the end of the queue. Shuffle and repeat belong to the
//! context, not to them: they always stay in `order` after every context item,
//! in the order they came, and are not reshuffled. Repeat-one replays the
//! current autoplay track; repeat-all starts the context over when the
//! autoplay track ends and drops them.

use std::collections::{HashSet, VecDeque};

use rustify_core::item_id::{ItemId, ItemIdType};

/// What happens when the queue runs out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Repeat {
    #[default]
    Off,
    /// Start the context over.
    All,
    /// Replay the current item.
    One,
}

impl Repeat {
    /// The repeat button's cycle: Off, All, One, Off.
    pub fn cycle(self) -> Self {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
}

/// A random permutation of `0..len` (Fisher-Yates over a splitmix64 stream).
/// Seeded so tests are deterministic; callers pass [`random_seed`].
pub fn shuffled_indices(len: usize, seed: u64) -> Vec<usize> {
    let mut state = seed;
    let mut next = move || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    let mut indices: Vec<usize> = (0..len).collect();
    for i in (1..len).rev() {
        let j = (next() % (i as u64 + 1)) as usize;
        indices.swap(i, j);
    }
    indices
}

/// A seed from the clock. Shuffling does not need better randomness.
pub fn random_seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0x5EED, |d| d.as_nanos() as u64)
}

#[derive(Clone, Debug, Default)]
pub struct PlayQueue {
    /// The context, in its own order.
    items: Vec<ItemId>,
    /// Play order: indices into `items`.
    order: Vec<usize>,
    /// Where the context is in `order`. While a user-queue item plays this
    /// still points at the last context item played.
    pos: usize,
    shuffle: bool,
    user: VecDeque<ItemId>,
    current: Option<ItemId>,
    /// `current` came from the user queue.
    from_user: bool,
    /// The autoplay tracks, appended after the context: `items[autoplay_from..]`.
    /// They take part in play order, so Previous walks back through them, but
    /// shuffling never moves them, and `rewind` and the repeat-all wrap drop
    /// them.
    autoplay_from: Option<usize>,
}

impl PlayQueue {
    pub fn current(&self) -> Option<ItemId> {
        self.current
    }

    /// Number of items in the context (not counting the user queue).
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Replaces the context and starts it. `start` is clamped to the list
    /// like the druid app does (past the end means the first item). With
    /// `shuffle`, the start item plays first, or a random one when
    /// `random_start`. Returns the item to play, `None` for an empty list.
    pub fn start(
        &mut self,
        items: Vec<ItemId>,
        start: usize,
        shuffle: bool,
        random_start: bool,
        seed: u64,
    ) -> Option<ItemId> {
        let start = if start >= items.len() { 0 } else { start };
        self.items = items;
        self.shuffle = shuffle;
        self.from_user = false;
        self.autoplay_from = None;
        self.pos = 0;
        self.order.clear();
        if self.items.is_empty() {
            self.current = None;
            return None;
        }
        if shuffle {
            self.order = shuffled_indices(self.items.len(), seed);
            if !random_start {
                let at = self.order.iter().position(|&i| i == start).unwrap_or(0);
                self.order.swap(0, at);
            }
        } else {
            self.order = (0..self.items.len()).collect();
            self.pos = start;
        }
        self.current = Some(self.items[self.order[self.pos]]);
        self.current
    }

    /// The number of items that are not autoplay ones.
    fn context_len(&self) -> usize {
        self.autoplay_from.unwrap_or(self.items.len())
    }

    /// Turns shuffle on or off without touching what plays now. On: the
    /// current context item stays first and the rest is reshuffled. Off: the
    /// context's own order, continuing after the current item. Autoplay items
    /// stay last in both, so with one playing nothing earlier becomes
    /// "upcoming".
    pub fn set_shuffle(&mut self, on: bool, seed: u64) {
        if on == self.shuffle {
            return;
        }
        self.shuffle = on;
        if self.items.is_empty() {
            return;
        }
        let context = self.context_len();
        let here = self.order[self.pos];
        if on {
            let mut order = shuffled_indices(context, seed);
            if here < context {
                let at = order.iter().position(|&i| i == here).unwrap_or(0);
                order.swap(0, at);
                self.pos = 0;
            } else {
                self.pos = here;
            }
            order.extend(context..self.items.len());
            self.order = order;
        } else {
            self.order = (0..self.items.len()).collect();
            self.pos = here;
        }
    }

    /// Moves to the next item. `auto` means the track ended by itself, where
    /// repeat-one replays it; a press of "next" skips it instead. Returns
    /// `None` at the end of a non-repeating queue and then changes nothing.
    pub fn advance(&mut self, auto: bool, repeat: Repeat, seed: u64) -> Option<ItemId> {
        if auto && repeat == Repeat::One && self.current.is_some() {
            return self.current;
        }
        if let Some(item) = self.user.pop_front() {
            self.from_user = true;
            self.current = Some(item);
            return self.current;
        }
        if self.items.is_empty() {
            return None;
        }
        // With repeat on, the context starts over instead of going on into the
        // autoplay tracks: they are not part of it, however many there are.
        let autoplay_next = self.autoplay_from.is_some_and(|from| {
            self.order
                .get(self.pos + 1)
                .is_some_and(|&item| item >= from)
        });
        if self.pos + 1 < self.order.len() && !(autoplay_next && repeat != Repeat::Off) {
            self.pos += 1;
        } else if repeat == Repeat::All || repeat == Repeat::One {
            // The context starts over; the autoplay tracks were not part of it.
            self.drop_autoplay();
            if self.shuffle {
                self.order = shuffled_indices(self.items.len(), seed);
                // Do not play the same item twice in a row across the reshuffle.
                if self.order.len() > 1 && Some(self.items[self.order[0]]) == self.current {
                    self.order.swap(0, 1);
                }
            }
            self.pos = 0;
        } else {
            return None;
        }
        self.from_user = false;
        self.current = Some(self.items[self.order[self.pos]]);
        self.current
    }

    /// Whether `advance` would find another item to play, with `repeat`.
    ///
    /// This is for a track that ends by itself (`advance(true, ..)`), where
    /// repeat-one replays whatever plays, a user-queued item included.
    pub fn has_next(&self, repeat: Repeat) -> bool {
        !self.user.is_empty()
            || (repeat == Repeat::One && self.current.is_some())
            || (!self.items.is_empty()
                && (self.pos + 1 < self.order.len() || repeat != Repeat::Off))
    }

    /// How many items play after the current one: the user queue and what is
    /// left of the context and its autoplay items.
    pub fn remaining(&self) -> usize {
        self.user.len() + self.order.len().saturating_sub(self.pos + 1)
    }

    /// There are autoplay items in the queue (played or not).
    pub fn has_autoplay(&self) -> bool {
        self.autoplay_from.is_some()
    }

    /// The last track in play order that is not an autoplay item: what the
    /// queue's radio is built from. Play order is the current item, the user
    /// queue, then what is left of the context.
    pub fn last_non_autoplay_track(&self) -> Option<ItemId> {
        let context = self.context_len();
        let current = self.current.filter(|_| !self.is_autoplay_current());
        let rest = self
            .order
            .iter()
            .skip(self.pos + 1)
            .filter(|&&i| i < context)
            .map(|&i| self.items[i]);
        current
            .into_iter()
            .chain(self.user.iter().copied())
            .chain(rest)
            .rfind(|id| id.id_type == ItemIdType::Track)
    }

    /// The current item is an autoplay one.
    pub fn is_autoplay_current(&self) -> bool {
        !self.from_user
            && self
                .autoplay_from
                .zip(self.order.get(self.pos))
                .is_some_and(|(from, &item)| item >= from)
    }

    /// `id` is one of the autoplay items.
    pub fn is_autoplay_item(&self, id: ItemId) -> bool {
        self.autoplay_from
            .is_some_and(|from| self.items[from..].contains(&id))
    }

    /// Adds autoplay items after everything else, without changing what plays
    /// (so `has_next` finds them from then on). Items already in the queue
    /// (context, autoplay, user queue, the current one) and repeats within
    /// `items` are dropped, and at most `limit` are added. Returns how many
    /// were. Without a context there is nothing to follow: nothing is added.
    pub fn append_autoplay(
        &mut self,
        items: impl IntoIterator<Item = ItemId>,
        limit: usize,
    ) -> usize {
        if self.items.is_empty() {
            return 0;
        }
        let mut known: HashSet<ItemId> = self
            .items
            .iter()
            .chain(&self.user)
            .chain(&self.current)
            .copied()
            .collect();
        let fresh: Vec<ItemId> = items
            .into_iter()
            .filter(|&item| known.insert(item))
            .take(limit)
            .collect();
        if !fresh.is_empty() {
            self.autoplay_from.get_or_insert(self.items.len());
        }
        for &item in &fresh {
            self.items.push(item);
            self.order.push(self.items.len() - 1);
        }
        fresh.len()
    }

    /// Makes the first autoplay item the current one, for when they arrive
    /// just after the queue ended. Not while the user queue holds something:
    /// that plays first, and autoplay must not jump ahead of it.
    pub fn jump_to_autoplay(&mut self) -> Option<ItemId> {
        if !self.user.is_empty() {
            return None;
        }
        let from = self.autoplay_from?;
        self.pos = self.order.iter().position(|&i| i >= from)?;
        self.from_user = false;
        self.current = Some(self.items[self.order[self.pos]]);
        self.current
    }

    /// What Spotify does when the queue ends with nothing to continue it: back
    /// to the first item in play order. Autoplay items are dropped and the
    /// rest of the user queue is kept. Returns the item, which is now current.
    pub fn rewind(&mut self) -> Option<ItemId> {
        self.drop_autoplay();
        self.pos = 0;
        self.from_user = false;
        self.current = self.order.first().map(|&i| self.items[i]);
        self.current
    }

    /// Removes the autoplay items. `pos` may be left past the end of `order`.
    fn drop_autoplay(&mut self) {
        if let Some(from) = self.autoplay_from.take() {
            self.items.truncate(from);
            self.order.retain(|&i| i < from);
        }
    }

    /// Moves to the previous item. From a user-queue item that is the context
    /// item it interrupted; at the start of the context the same item again.
    pub fn previous(&mut self) -> Option<ItemId> {
        if self.items.is_empty() {
            return self.current;
        }
        if self.from_user {
            self.from_user = false;
        } else {
            self.pos = self.pos.saturating_sub(1);
        }
        self.current = Some(self.items[self.order[self.pos]]);
        self.current
    }

    /// "Add to queue": plays after the current item, before the context goes on.
    pub fn add_to_queue(&mut self, item: ItemId) {
        self.user.push_back(item);
    }

    /// The user queue, next first.
    pub fn user_queue(&self) -> impl Iterator<Item = ItemId> + '_ {
        self.user.iter().copied()
    }

    /// The context items after the current one, in play order (at most `limit`).
    pub fn upcoming(&self, limit: usize) -> Vec<ItemId> {
        self.order
            .iter()
            .skip(self.pos + 1)
            .take(limit)
            .map(|&i| self.items[i])
            .collect()
    }

    /// The first `limit` items that will play next: the user queue, then the
    /// rest of the context.
    pub fn next_items(&self, limit: usize) -> Vec<ItemId> {
        self.user_queue()
            .chain(self.upcoming(limit))
            .take(limit)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use rustify_core::item_id::ItemIdType;

    use super::*;

    fn ids(n: u128) -> Vec<ItemId> {
        (1..=n).map(id).collect()
    }

    fn id(n: u128) -> ItemId {
        ItemId::new(n, ItemIdType::Track)
    }

    #[test]
    fn repeat_cycles_off_all_one_off() {
        assert_eq!(Repeat::Off.cycle(), Repeat::All);
        assert_eq!(Repeat::All.cycle(), Repeat::One);
        assert_eq!(Repeat::One.cycle(), Repeat::Off);
    }

    #[test]
    fn shuffle_is_a_permutation_and_depends_on_the_seed() {
        let a = shuffled_indices(50, 1);
        let mut sorted = a.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..50).collect::<Vec<_>>());
        assert_ne!(a, shuffled_indices(50, 2));
        assert!(shuffled_indices(0, 1).is_empty());
        assert_eq!(shuffled_indices(1, 1), vec![0]);
    }

    #[test]
    fn start_clamps_like_the_druid_app() {
        let mut q = PlayQueue::default();
        assert_eq!(q.start(ids(3), 7, false, false, 1), Some(id(1)));
        assert_eq!(q.start(ids(3), 2, false, false, 1), Some(id(3)));
        assert_eq!(q.start(vec![], 0, false, false, 1), None);
        assert_eq!(q.current(), None);
    }

    #[test]
    fn plays_in_order_and_stops_at_the_end() {
        let mut q = PlayQueue::default();
        q.start(ids(3), 1, false, false, 1);
        assert_eq!(q.upcoming(10), vec![id(3)]);
        assert_eq!(q.advance(true, Repeat::Off, 1), Some(id(3)));
        assert_eq!(q.advance(true, Repeat::Off, 1), None);
        assert_eq!(q.current(), Some(id(3)), "unchanged at the end");
    }

    #[test]
    fn repeat_all_wraps_and_repeat_one_replays_only_when_the_track_ends() {
        let mut q = PlayQueue::default();
        q.start(ids(2), 1, false, false, 1);
        assert_eq!(q.advance(true, Repeat::All, 1), Some(id(1)));
        assert_eq!(q.advance(true, Repeat::One, 1), Some(id(1)));
        // Pressing next skips the track even with repeat-one.
        assert_eq!(q.advance(false, Repeat::One, 1), Some(id(2)));
        assert_eq!(q.advance(false, Repeat::One, 1), Some(id(1)));
    }

    #[test]
    fn repeat_all_with_shuffle_never_repeats_the_last_item_after_the_reshuffle() {
        for seed in 0..200 {
            let mut q = PlayQueue::default();
            q.start(ids(5), 0, true, false, seed);
            let mut last = q.current();
            for _ in 0..4 {
                last = q.advance(true, Repeat::All, seed);
            }
            let wrapped = q.advance(true, Repeat::All, seed + 1000);
            assert_ne!(wrapped, last, "seed {seed}");
            assert_eq!(q.upcoming(10).len(), 4);
        }
    }

    #[test]
    fn previous_goes_back_and_stays_at_the_start() {
        let mut q = PlayQueue::default();
        q.start(ids(3), 2, false, false, 1);
        assert_eq!(q.previous(), Some(id(2)));
        assert_eq!(q.previous(), Some(id(1)));
        assert_eq!(q.previous(), Some(id(1)));
    }

    #[test]
    fn shuffled_start_plays_the_chosen_item_first_and_visits_everything_once() {
        let mut q = PlayQueue::default();
        assert_eq!(q.start(ids(20), 7, true, false, 42), Some(id(8)));
        let mut seen = vec![id(8)];
        while let Some(next) = q.advance(true, Repeat::Off, 0) {
            seen.push(next);
        }
        assert_eq!(seen.len(), 20);
        seen.sort_by_key(|i| i.id);
        seen.dedup();
        assert_eq!(seen.len(), 20);
        // A random start is allowed to be any item.
        assert!(q.start(ids(20), 7, true, true, 43).is_some());
    }

    #[test]
    fn toggling_shuffle_keeps_the_current_item() {
        let mut q = PlayQueue::default();
        q.start(ids(10), 4, false, false, 1);
        q.set_shuffle(true, 9);
        assert_eq!(q.current(), Some(id(5)));
        assert_eq!(q.upcoming(100).len(), 9);
        assert!(!q.upcoming(100).contains(&id(5)));
        q.advance(true, Repeat::Off, 0);
        q.set_shuffle(false, 9);
        // Back in context order, continuing after wherever the shuffle was.
        let current = q.current().unwrap();
        let expected = (current.id < 10).then(|| id(current.id + 1));
        assert_eq!(q.upcoming(1).first().copied(), expected);
    }

    /// Every state a queue can be in, as (name, queue): has_next must agree
    /// with what a track ending by itself finds, for every repeat mode.
    fn queue_states() -> Vec<(&'static str, PlayQueue, bool)> {
        let mut states = Vec::new();
        for shuffle in [false, true] {
            let started = |len: u128, start: usize| {
                let mut q = PlayQueue::default();
                q.start(ids(len), start, shuffle, false, 3);
                q
            };
            states.push(("first of three", started(3, 0), shuffle));
            states.push((
                "middle of three",
                {
                    let mut q = started(3, 0);
                    q.advance(true, Repeat::Off, 1);
                    q
                },
                shuffle,
            ));
            states.push((
                "last of three",
                {
                    let mut q = started(3, 0);
                    while q.advance(true, Repeat::Off, 1).is_some() {}
                    q
                },
                shuffle,
            ));
            states.push(("only item", started(1, 0), shuffle));
            states.push((
                "user item with a context",
                {
                    let mut q = started(3, 0);
                    q.add_to_queue(id(100));
                    q.advance(true, Repeat::Off, 1);
                    q
                },
                shuffle,
            ));
            states.push((
                "user item with more queued",
                {
                    let mut q = started(3, 2);
                    q.add_to_queue(id(100));
                    q.add_to_queue(id(101));
                    q.advance(true, Repeat::Off, 1);
                    q
                },
                shuffle,
            ));
            states.push((
                "user queue and no context",
                {
                    let mut q = PlayQueue::default();
                    q.set_shuffle(shuffle, 1);
                    q.add_to_queue(id(100));
                    q.add_to_queue(id(101));
                    q.advance(true, Repeat::Off, 1);
                    q
                },
                shuffle,
            ));
            states.push((
                "last user item and no context",
                {
                    let mut q = PlayQueue::default();
                    q.set_shuffle(shuffle, 1);
                    q.add_to_queue(id(100));
                    q.advance(true, Repeat::Off, 1);
                    q
                },
                shuffle,
            ));
            states.push((
                "last item with autoplay after it",
                {
                    let mut q = started(2, 1);
                    q.append_autoplay([id(50), id(51)], 50);
                    q
                },
                shuffle,
            ));
            states.push((
                "last autoplay item",
                {
                    let mut q = started(2, 1);
                    q.append_autoplay([id(50), id(51)], 50);
                    q.advance(true, Repeat::Off, 1);
                    q.advance(true, Repeat::Off, 1);
                    q
                },
                shuffle,
            ));
            states.push(("empty", PlayQueue::default(), shuffle));
            states.push((
                "user item queued, nothing playing",
                {
                    let mut q = PlayQueue::default();
                    q.add_to_queue(id(100));
                    q
                },
                shuffle,
            ));
        }
        states
    }

    #[test]
    fn has_next_matches_what_advance_finds() {
        // `advance(true, ..)` because that is what has_next answers for: a
        // track that ends by itself. (A press of "next" differs only with
        // repeat-one, where it skips instead of replaying.)
        for (name, q, shuffle) in queue_states() {
            for repeat in [Repeat::Off, Repeat::All, Repeat::One] {
                let found = q.clone().advance(true, repeat, 7).is_some();
                assert_eq!(
                    q.has_next(repeat),
                    found,
                    "{name}, shuffle {shuffle}, repeat {repeat:?}"
                );
            }
        }
    }

    #[test]
    fn shuffle_toggled_during_autoplay_keeps_it_current_and_makes_nothing_upcoming() {
        for shuffle_first in [false, true] {
            let mut q = PlayQueue::default();
            q.start(ids(5), 0, shuffle_first, false, 5);
            while q.advance(true, Repeat::Off, 0).is_some() {}
            q.append_autoplay([id(50), id(51)], 50);
            q.advance(true, Repeat::Off, 0);
            q.advance(true, Repeat::Off, 0);
            q.set_shuffle(!shuffle_first, 9);
            assert_eq!(q.current(), Some(id(51)), "shuffle_first {shuffle_first}");
            assert!(q.is_autoplay_current());
            assert!(q.upcoming(10).is_empty(), "no earlier item is upcoming");
            assert!(!q.has_next(Repeat::Off));
            assert!(q.next_items(10).is_empty());
            // Only the user queue can add something.
            q.add_to_queue(id(100));
            assert!(q.has_next(Repeat::Off));
            assert_eq!(q.next_items(10), vec![id(100)]);
            // Going back still finds the autoplay item, then context items.
            assert_eq!(q.previous(), Some(id(50)));
            assert!(q.is_autoplay_current());
        }
    }

    #[test]
    fn shuffling_while_a_context_item_plays_leaves_the_autoplay_tail_alone() {
        let mut q = PlayQueue::default();
        q.start(ids(6), 5, false, false, 1);
        q.append_autoplay([id(50)], 50);
        assert_eq!(q.current(), Some(id(6)));
        q.set_shuffle(true, 17);
        assert_eq!(q.current(), Some(id(6)));
        let upcoming = q.upcoming(20);
        assert_eq!(
            upcoming.len(),
            6,
            "five context items, then the autoplay one"
        );
        assert_eq!(upcoming.last(), Some(&id(50)));
        let mut context: Vec<_> = upcoming[..5].iter().map(|i| i.id).collect();
        context.sort_unstable();
        assert_eq!(context, vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn repeat_all_restarts_the_context_when_an_autoplay_track_ends() {
        for shuffle in [false, true] {
            let mut q = PlayQueue::default();
            q.start(ids(3), 0, shuffle, false, 4);
            while q.advance(true, Repeat::Off, 0).is_some() {}
            q.append_autoplay([id(50)], 50);
            assert_eq!(q.advance(true, Repeat::Off, 0), Some(id(50)));
            assert!(q.has_next(Repeat::All));
            let first = q.advance(true, Repeat::All, 77).unwrap();
            assert!(first.id <= 3, "an item of the context, not an autoplay one");
            assert!(!q.is_autoplay_current());
            assert_eq!(q.len(), 3, "the autoplay item is dropped");
            let mut all = vec![first.id];
            all.extend(q.upcoming(10).iter().map(|i| i.id));
            all.sort_unstable();
            assert_eq!(all, vec![1, 2, 3], "shuffle {shuffle}");
        }
    }

    #[test]
    fn repeat_wraps_at_the_end_of_the_context_even_with_the_radio_appended() {
        for shuffle in [false, true] {
            for repeat in [Repeat::All, Repeat::One] {
                let mut q = PlayQueue::default();
                q.start(ids(3), 0, shuffle, false, 4);
                while !q.upcoming(1).is_empty() {
                    q.advance(true, Repeat::Off, 0);
                }
                // On the last context item, the radio arrives, then repeat is
                // switched on: the context starts over, the radio is dropped.
                let last = q.current();
                q.append_autoplay([id(50), id(51)], 50);
                assert!(q.has_next(repeat));
                let first = q.advance(false, repeat, 91).unwrap();
                assert!(first.id <= 3, "{shuffle} {repeat:?}");
                assert!(!q.is_autoplay_current());
                assert_eq!(q.len(), 3, "the radio is dropped");
                assert_ne!(Some(first), last.filter(|_| shuffle), "not the same twice");
            }
        }
    }

    #[test]
    fn repeat_all_on_an_early_autoplay_item_wraps_when_it_ends() {
        let mut q = PlayQueue::default();
        q.start(ids(2), 1, false, false, 1);
        q.append_autoplay([id(50), id(51), id(52)], 50);
        assert_eq!(q.advance(true, Repeat::Off, 1), Some(id(50)));
        assert_eq!(q.advance(true, Repeat::All, 1), Some(id(1)));
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn repeat_one_replays_the_autoplay_track_and_a_skip_leaves_it() {
        let mut q = PlayQueue::default();
        q.start(ids(2), 0, false, false, 1);
        q.advance(true, Repeat::Off, 0);
        q.append_autoplay([id(50)], 50);
        assert_eq!(q.advance(true, Repeat::Off, 1), Some(id(50)));
        assert_eq!(q.advance(true, Repeat::One, 1), Some(id(50)));
        assert!(q.is_autoplay_current());
        assert_eq!(q.len(), 3);
        // Pressing next skips it, like any track: the context starts over.
        assert_eq!(q.advance(false, Repeat::One, 1), Some(id(1)));
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn autoplay_items_extend_the_context_and_previous_walks_back_through_them() {
        let mut q = PlayQueue::default();
        q.start(ids(2), 1, false, false, 1);
        assert!(!q.has_next(Repeat::Off));
        assert_eq!(q.append_autoplay([id(50)], 50), 1);
        // The current item stays; the autoplay one is now what comes next.
        assert_eq!(q.current(), Some(id(2)));
        assert!(!q.is_autoplay_current());
        assert!(q.has_next(Repeat::Off));
        assert_eq!(q.upcoming(10), vec![id(50)]);
        assert_eq!(q.append_autoplay([id(51)], 50), 1);
        assert_eq!(q.advance(true, Repeat::Off, 1), Some(id(50)));
        assert!(q.is_autoplay_current());
        assert_eq!(q.previous(), Some(id(2)));
        // Going forward again passes through the autoplay items in order.
        assert_eq!(q.advance(true, Repeat::Off, 1), Some(id(50)));
        assert_eq!(q.advance(true, Repeat::Off, 1), Some(id(51)));
        assert!(!q.has_next(Repeat::Off));
        assert_eq!(q.advance(true, Repeat::Off, 1), None);
        assert_eq!(q.previous(), Some(id(50)));
    }

    #[test]
    fn appended_autoplay_drops_what_is_already_queued_and_keeps_to_the_cap() {
        let mut q = PlayQueue::default();
        q.start(ids(3), 0, false, false, 1);
        q.add_to_queue(id(100));
        // Context items (the current one too), the user queue and repeats
        // within the list are all dropped.
        let added = q.append_autoplay(
            [id(1), id(2), id(100), id(50), id(50), id(51), id(3), id(52)],
            50,
        );
        assert_eq!(added, 3);
        assert_eq!(q.len(), 6);
        // The cap counts what was added, not what was offered.
        let more: Vec<ItemId> = (200..400).map(id).collect();
        assert_eq!(q.append_autoplay(more.iter().copied(), 50), 50);
        assert_eq!(q.len(), 56);
        assert_eq!(q.append_autoplay(more.iter().copied().take(50), 50), 0);
        assert!(q.is_autoplay_item(id(50)));
        assert!(q.is_autoplay_item(id(249)));
        assert!(!q.is_autoplay_item(id(250)), "past the cap");
        assert!(!q.is_autoplay_item(id(2)));
        assert!(!q.is_autoplay_item(id(100)));
    }

    #[test]
    fn autoplay_is_only_added_to_a_context() {
        let mut q = PlayQueue::default();
        assert_eq!(q.append_autoplay([id(50)], 50), 0);
        assert!(!q.is_autoplay_item(id(50)));
        q.add_to_queue(id(100));
        assert_eq!(q.append_autoplay([id(50)], 50), 0);
        assert!(q.has_next(Repeat::Off), "only the user queue item");
    }

    #[test]
    fn appended_autoplay_follows_the_context_whatever_shuffle_does() {
        for shuffle in [false, true] {
            let mut q = PlayQueue::default();
            q.start(ids(6), 2, shuffle, false, 21);
            q.append_autoplay([id(50), id(51), id(52)], 50);
            // Toggle shuffle while the context is still playing: the three
            // autoplay items stay the last three, in their order.
            for on in [!shuffle, shuffle, !shuffle] {
                q.set_shuffle(on, 33);
                let upcoming = q.upcoming(20);
                assert_eq!(&upcoming[upcoming.len() - 3..], [id(50), id(51), id(52)]);
                assert!(q.is_autoplay_item(id(52)));
                assert!(!q.is_autoplay_current());
            }
            // Walking the whole queue visits the context before the autoplay.
            let mut walked = vec![q.current().unwrap()];
            while let Some(next) = q.advance(true, Repeat::Off, 0) {
                walked.push(next);
            }
            assert_eq!(&walked[walked.len() - 3..], [id(50), id(51), id(52)]);
            assert!(walked[..walked.len() - 3].iter().all(|i| i.id <= 6));
        }
    }

    #[test]
    fn autoplay_arriving_after_the_end_can_be_started() {
        let mut q = PlayQueue::default();
        q.start(ids(3), 0, false, false, 1);
        assert_eq!(q.jump_to_autoplay(), None, "nothing to jump to");
        while q.advance(true, Repeat::Off, 0).is_some() {}
        q.rewind();
        assert_eq!(q.current(), Some(id(1)));
        q.append_autoplay([id(50), id(51)], 50);
        assert_eq!(q.jump_to_autoplay(), Some(id(50)));
        assert!(q.is_autoplay_current());
        assert_eq!(q.upcoming(10), vec![id(51)]);
        assert_eq!(q.previous(), Some(id(3)));
    }

    #[test]
    fn autoplay_items_join_a_shuffled_queue_at_the_end() {
        let mut q = PlayQueue::default();
        q.start(ids(5), 0, true, false, 7);
        let mut last = q.current();
        while let Some(next) = q.advance(true, Repeat::Off, 0) {
            last = Some(next);
        }
        q.append_autoplay([id(50)], 50);
        assert_eq!(q.advance(true, Repeat::Off, 0), Some(id(50)));
        assert_eq!(q.previous(), last);
        // Toggling shuffle keeps what plays.
        q.advance(true, Repeat::Off, 0);
        q.set_shuffle(false, 1);
        assert_eq!(q.current(), Some(id(50)));
        q.set_shuffle(true, 1);
        assert_eq!(q.current(), Some(id(50)));
        q.set_shuffle(false, 1);
        // Back in list order, the first item is the list's first.
        assert_eq!(q.rewind(), Some(id(1)));
    }

    #[test]
    fn rewind_goes_to_the_first_item_in_play_order_and_drops_autoplay() {
        let mut q = PlayQueue::default();
        q.start(ids(3), 1, false, false, 1);
        q.append_autoplay([id(50)], 50);
        assert_eq!(q.rewind(), Some(id(1)));
        assert_eq!(q.current(), Some(id(1)));
        assert_eq!(q.upcoming(10), vec![id(2), id(3)]);
        assert!(!q.upcoming(10).contains(&id(50)));
        // A second rewind changes nothing.
        assert_eq!(q.rewind(), Some(id(1)));

        // Shuffled: the first item of the shuffled order, not of the list.
        let mut q = PlayQueue::default();
        q.start(ids(6), 3, true, false, 11);
        assert_eq!(q.current(), Some(id(4)));
        while q.advance(true, Repeat::Off, 0).is_some() {}
        q.append_autoplay([id(50)], 50);
        assert_eq!(q.rewind(), Some(id(4)));
        assert_eq!(q.upcoming(10).len(), 5);
        assert_eq!(PlayQueue::default().rewind(), None);
    }

    #[test]
    fn user_queue_plays_before_the_context_and_survives_a_new_context() {
        let mut q = PlayQueue::default();
        q.start(ids(3), 0, false, false, 1);
        q.add_to_queue(id(100));
        q.add_to_queue(id(101));
        assert_eq!(q.next_items(10), vec![id(100), id(101), id(2), id(3)]);
        assert_eq!(q.advance(true, Repeat::Off, 1), Some(id(100)));
        assert_eq!(q.advance(true, Repeat::Off, 1), Some(id(101)));
        // Previous from a queued item returns to the context item it interrupted.
        assert_eq!(q.previous(), Some(id(1)));
        assert_eq!(q.advance(true, Repeat::Off, 1), Some(id(2)));

        q.add_to_queue(id(102));
        q.start(ids(2), 0, false, false, 1);
        assert_eq!(q.advance(true, Repeat::Off, 1), Some(id(102)));
        assert_eq!(q.advance(true, Repeat::Off, 1), Some(id(2)));
    }

    #[test]
    fn autoplay_does_not_jump_ahead_of_the_user_queue() {
        let mut q = PlayQueue::default();
        q.start(ids(2), 1, false, false, 1);
        q.append_autoplay([id(50)], 10);
        q.add_to_queue(id(100));
        assert_eq!(q.jump_to_autoplay(), None);
        assert_eq!(q.current(), Some(id(2)), "nothing moved");
        assert_eq!(q.advance(true, Repeat::Off, 1), Some(id(100)), "user first");
        assert_eq!(q.advance(true, Repeat::Off, 1), Some(id(50)));

        let mut q = PlayQueue::default();
        q.start(ids(2), 1, false, false, 1);
        q.append_autoplay([id(50)], 10);
        assert_eq!(q.jump_to_autoplay(), Some(id(50)));
    }

    #[test]
    fn remaining_counts_what_plays_after_the_current_item() {
        let mut q = PlayQueue::default();
        assert_eq!(q.remaining(), 0);
        q.start(ids(4), 1, false, false, 1);
        assert_eq!(q.remaining(), 2);
        q.add_to_queue(id(100));
        assert_eq!(q.remaining(), 3);
        q.append_autoplay([id(50), id(51)], 10);
        assert_eq!(q.remaining(), 5);
        assert!(q.has_autoplay());
        q.advance(true, Repeat::Off, 1);
        assert_eq!(q.current(), Some(id(100)));
        assert_eq!(q.remaining(), 4, "the user item is current, not remaining");
        q.rewind();
        assert!(!q.has_autoplay());
    }

    #[test]
    fn the_last_non_autoplay_track_follows_play_order() {
        let mut q = PlayQueue::default();
        assert_eq!(q.last_non_autoplay_track(), None);
        q.start(ids(3), 0, false, false, 1);
        assert_eq!(q.last_non_autoplay_track(), Some(id(3)));
        q.add_to_queue(id(100));
        assert_eq!(
            q.last_non_autoplay_track(),
            Some(id(3)),
            "context plays last"
        );
        // While the user item plays the context is still last.
        q.advance(true, Repeat::Off, 1);
        assert_eq!(q.current(), Some(id(100)));
        assert_eq!(q.last_non_autoplay_track(), Some(id(3)));
        let mut q = PlayQueue::default();
        q.start(ids(1), 0, false, false, 1);
        q.add_to_queue(id(100));
        assert_eq!(q.last_non_autoplay_track(), Some(id(100)));
        // Autoplay items never count, nor does anything that is not a track.
        q.append_autoplay([id(50)], 10);
        assert_eq!(q.last_non_autoplay_track(), Some(id(100)));
        q.add_to_queue(ItemId::new(7, ItemIdType::Podcast));
        assert_eq!(q.last_non_autoplay_track(), Some(id(100)));
    }
}
