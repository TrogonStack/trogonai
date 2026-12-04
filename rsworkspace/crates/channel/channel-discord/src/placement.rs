#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Duration;

use tokio::time::Instant;
use trogon_channel::{SafeToken, ThreadRef};
use twilight_model::channel::Message;
use twilight_model::id::Id;
use twilight_model::id::marker::{ChannelMarker, UserMarker};

use crate::constants::{THREAD_LOOKUP_COOLDOWN, THREAD_LOOKUP_TIMEOUT};
use crate::thread_parent::ThreadParent;

/// Whether `message` speaks to `bot`: never one from a bot, this one included,
/// so nothing answers itself or another bot into a loop; in a guild only one
/// that mentions `bot`, so a bot added to a server reads what is said to it
/// rather than every line in every channel. Direct messages always do.
pub fn addressed(message: &Message, bot: Id<UserMarker>) -> bool {
    !message.author.bot && (message.guild_id.is_none() || message.mentions.iter().any(|mention| mention.id == bot))
}

/// Which chat a message belongs to: the peer its endpoint names, and the
/// thread inside it, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub peer: SafeToken,
    pub thread: Option<ThreadRef>,
}

/// Where `message` is filed, given the channel its channel is a thread of.
///
/// - A guild thread is its parent channel plus the thread, so it has the
///   channel's access and a conversation of its own.
/// - A guild channel is itself.
/// - A direct message is its author. Discord gives a DM a channel id of its
///   own, unrelated to the user's id, so keying on the channel would mean no
///   seeded user could ever be recognized in their own DMs.
pub fn place(message: &Message, thread_parent: Option<Id<ChannelMarker>>) -> Place {
    match (message.guild_id.is_some(), thread_parent) {
        (true, Some(parent)) => Place {
            peer: SafeToken::from(parent.get()),
            thread: Some(ThreadRef::from(message.channel_id.get())),
        },
        (true, None) => Place {
            peer: SafeToken::from(message.channel_id.get()),
            thread: None,
        },
        (false, _) => Place {
            peer: SafeToken::from(message.author.id.get()),
            thread: None,
        },
    }
}

/// Why a guild message could not be placed yet: whether its channel is a
/// thread is unknown. Left for redelivery, never guessed: read as a plain
/// channel, a thread's message would land in a conversation, and an access
/// check, that are not its own.
#[derive(Debug, thiserror::Error)]
pub enum PlaceError<E: std::error::Error + 'static> {
    #[error("could not look up whether the channel is a thread")]
    Lookup(#[source] E),
    #[error("looking up whether the channel is a thread took longer than {0:?}")]
    TimedOut(Duration),
    #[error("a recent lookup failed; not asking Discord again for a while")]
    CoolingDown,
}

/// Tells a thread from a channel, remembering each answer.
pub struct ThreadPlacement<T> {
    channels: T,
    /// Each guild channel's parent once looked up (`None` for one that is not
    /// a thread). Never evicted: a thread never changes parent nor a channel
    /// its kind, and it holds one small entry per channel the bot was spoken
    /// to in.
    parents: RefCell<HashMap<Id<ChannelMarker>, Option<Id<ChannelMarker>>>>,
    /// Until when no lookup is attempted after one failed, so while Discord is
    /// unreachable a message fails fast instead of holding up admission for
    /// every chat behind it.
    cooling_until: Cell<Option<Instant>>,
}

impl<T: ThreadParent> ThreadPlacement<T> {
    pub fn new(channels: T) -> Self {
        Self {
            channels,
            parents: RefCell::default(),
            cooling_until: Cell::new(None),
        }
    }

    /// What answers the lookups.
    pub fn channels(&self) -> &T {
        &self.channels
    }

    /// The parent of `channel` if it was looked up already: `Some(None)` for a
    /// channel known not to be a thread.
    fn known_parent(&self, channel: Id<ChannelMarker>) -> Option<Option<Id<ChannelMarker>>> {
        self.parents.borrow().get(&channel).copied()
    }

    /// The channel `message` is in a thread of, if it is.
    pub async fn thread_parent(&self, message: &Message) -> Result<Option<Id<ChannelMarker>>, PlaceError<T::Error>> {
        if message.guild_id.is_none() {
            return Ok(None);
        }
        let channel = message.channel_id;
        if let Some(known) = self.known_parent(channel) {
            return Ok(known);
        }
        if self.cooling_until.get().is_some_and(|until| Instant::now() < until) {
            return Err(PlaceError::CoolingDown);
        }
        let looked_up = tokio::time::timeout(THREAD_LOOKUP_TIMEOUT, self.channels.thread_parent(channel)).await;
        let failure = match looked_up {
            Ok(Ok(parent)) => {
                self.parents.borrow_mut().insert(channel, parent);
                return Ok(parent);
            }
            Ok(Err(e)) => PlaceError::Lookup(e),
            Err(_) => PlaceError::TimedOut(THREAD_LOOKUP_TIMEOUT),
        };
        // Messages are admitted concurrently, so another lookup of this channel
        // may have been answered while this one was failing. The answer does
        // not change, so it is this message's too, and Discord is reachable.
        if let Some(known) = self.known_parent(channel) {
            return Ok(known);
        }
        self.cooling_until.set(Some(Instant::now() + THREAD_LOOKUP_COOLDOWN));
        Err(failure)
    }
}
