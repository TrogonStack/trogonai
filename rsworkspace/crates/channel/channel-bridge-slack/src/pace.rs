#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

use crate::slack_channel_id::SlackChannelId;

/// The bot's place in Slack's rate limits, shared by every conversation it is
/// answering. Each conversation paces its own edits, but the limits are wider
/// than one conversation: `chat.update` is limited across the workspace and
/// `chat.postMessage` per channel, and a 429 from either means the bot as a
/// whole should wait. A call reserves its slot here and waits for it, so many
/// replies at once queue inside the limits instead of being refused.
pub struct Pace {
    update_every: Duration,
    post_every: Duration,
    slots: Mutex<Slots>,
}

#[derive(Default)]
struct Slots {
    /// When the next `chat.update` may go out, workspace-wide.
    next_update: Option<Instant>,
    /// When the next `chat.postMessage` may go out, per channel.
    next_post: HashMap<SlackChannelId, Instant>,
    /// Until when Slack has asked the bot to stop calling at all.
    paused_until: Option<Instant>,
}

/// Which limit a call counts against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    Update,
    Post(SlackChannelId),
    /// Calls with a generous limit of their own, such as `auth.test`, which
    /// only wait out a pause.
    Unpaced,
}

impl Pace {
    pub fn new(update_every: Duration, post_every: Duration) -> Self {
        Self {
            update_every,
            post_every,
            slots: Mutex::new(Slots::default()),
        }
    }

    /// Wait until a call counted against `limit` may go out, and take that
    /// slot so the next caller waits behind it. A 429 that arrives while a call
    /// waits sends it to the back, into a fresh slot after the pause, so calls
    /// queued when Slack said stop neither fire during the wait nor all at once
    /// when it ends.
    pub async fn admit(&self, limit: Limit) {
        loop {
            tokio::time::sleep_until(self.reserve(limit)).await;
            if !self.paused_at(Instant::now()) {
                return;
            }
        }
    }

    fn reserve(&self, limit: Limit) -> Instant {
        let mut slots = self.slots.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        let floor = slots.paused_until.map_or(now, |until| until.max(now));
        match limit {
            Limit::Update => {
                let at = slots.next_update.map_or(floor, |next| next.max(floor));
                slots.next_update = Some(at + self.update_every);
                at
            }
            Limit::Post(channel) => {
                let at = slots.next_post.get(&channel).map_or(floor, |next| (*next).max(floor));
                slots.next_post.insert(channel, at + self.post_every);
                // Slots in the past are free again; forgetting them keeps
                // the map to the channels being posted in right now.
                slots.next_post.retain(|_, next| *next > now);
                at
            }
            Limit::Unpaced => floor,
        }
    }

    fn paused_at(&self, now: Instant) -> bool {
        let slots = self.slots.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        slots.paused_until.is_some_and(|until| until > now)
    }

    /// Slack answered 429: nothing goes out until `wait` has passed.
    pub fn pause(&self, wait: Duration) {
        let mut slots = self.slots.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let until = Instant::now() + wait;
        slots.paused_until = Some(slots.paused_until.map_or(until, |current| current.max(until)));
    }
}
