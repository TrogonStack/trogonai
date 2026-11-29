//! First-in, first-out per key, concurrent across keys: the scheduling rule a
//! bridge needs, since two messages in one chat must reach the agent in the
//! order they were sent while two chats have no order between them at all.

#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

struct Lane<T> {
    running: T,
    queued: VecDeque<T>,
}

/// Which item each key is working on and what waits behind it. Holds only
/// bookkeeping: running an item is the caller's, which is what lets the caller
/// borrow from its own stack while it runs.
pub(crate) struct Lanes<K, T> {
    lanes: HashMap<K, Lane<T>>,
}

impl<K, T> Default for Lanes<K, T> {
    fn default() -> Self {
        Self { lanes: HashMap::new() }
    }
}

impl<K: Eq + Hash, T: Clone> Lanes<K, T> {
    /// Admit an item. It comes back to be started now when its key is idle, and
    /// waits behind the key's running item otherwise.
    pub(crate) fn push(&mut self, key: K, item: T) -> Option<T> {
        match self.lanes.get_mut(&key) {
            Some(lane) => {
                lane.queued.push_back(item);
                None
            }
            None => {
                self.lanes.insert(
                    key,
                    Lane {
                        running: item.clone(),
                        queued: VecDeque::new(),
                    },
                );
                Some(item)
            }
        }
    }

    /// The key's running item is done. Its next item comes back to be started,
    /// or the key goes idle and is forgotten, so an idle key costs nothing.
    pub(crate) fn finish(&mut self, key: &K) -> Option<T> {
        let lane = self.lanes.get_mut(key)?;
        match lane.queued.pop_front() {
            Some(next) => {
                lane.running = next.clone();
                Some(next)
            }
            None => {
                self.lanes.remove(key);
                None
            }
        }
    }

    /// Every item admitted and not yet finished, running or waiting.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        self.lanes
            .values()
            .flat_map(|lane| std::iter::once(&lane.running).chain(lane.queued.iter()))
    }
}
