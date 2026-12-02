//! One turn of a conversation: the message it answers, or the messages of one
//! album, which a platform delivers one file at a time.

use std::cell::{Cell, RefCell};

use async_nats::jetstream::Message;
use tokio::sync::Notify;
use tokio::time::Instant;
use trogon_channel::{ConversationKey, InboundEvent};

use crate::constants::ALBUM_QUIET;
use crate::intake::Intake;

/// A `/new` and whether its sender may use it, settled once on admission so
/// the lane and the turn act on the same answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NewSession {
    Authorized,
    Refused,
}

/// Where an admitted message goes in its chat's lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admission {
    /// Behind everything already there.
    Queue,
    /// Ahead of what is waiting, stopping the turn that is running. For an
    /// authorized `/new`, which is usually sent to escape that turn.
    Preempt,
}

/// One message as delivered, beside what it decoded to. Delivered, answered and
/// acked on its own, whatever turn it is part of.
#[derive(Clone)]
pub(crate) struct Inbound {
    pub(crate) msg: Message,
    pub(crate) event: InboundEvent,
    pub(crate) new_session: Option<NewSession>,
}

/// The messages of a turn as the one event the agent is prompted with, or
/// `None` of no messages. A message delivered twice is in it once.
pub(crate) fn merged(batch: &[Inbound]) -> Option<InboundEvent> {
    let (first, rest) = batch.split_first()?;
    let mut event = first.event.clone();
    let mut seen = vec![&first.event.message_ref];
    for part in rest {
        if !seen.contains(&&part.event.message_ref) {
            seen.push(&part.event.message_ref);
            event.absorb(part.event.clone());
        }
    }
    Some(event)
}

/// What a turn's messages ask of its session: authorized if any of them is.
pub(crate) fn new_session(batch: &[Inbound]) -> Option<NewSession> {
    let mut asked = batch.iter().filter_map(|inbound| inbound.new_session);
    let first = asked.next()?;
    Some(asked.fold(first, |settled, next| match settled {
        NewSession::Authorized => settled,
        NewSession::Refused => next,
    }))
}

/// A decoded message waiting for, or holding, its chat's lane, and whatever
/// joined it there. Shared rather than cloned: the lane keeps it for the
/// heartbeat while its turn runs.
pub(crate) struct Turn<R> {
    messages: RefCell<Vec<Inbound>>,
    pub(crate) reply_to: R,
    admission: Cell<Admission>,
    /// Raised when a `/new` preempts this turn. The turn stops where it waits,
    /// at its prompt or for the rest of its album, so the writes around those
    /// are never cut short; raised anywhere else, the turn simply finishes
    /// first.
    pub(crate) stop: Notify,
    /// Set with `stop`, so a turn stopped before it started (waiting for room
    /// under the turn limit) ends at once instead of doing a turn's work first.
    pub(crate) stopped: Cell<bool>,
    /// The conversation the message belongs to, worked out once.
    key: ConversationKey,
    /// When the last message joined.
    joined_at: Cell<Instant>,
    /// Set once the turn has its messages: one that arrives later is a turn of
    /// its own.
    sealed: Cell<bool>,
}

impl<R> Turn<R> {
    pub(crate) fn new(inbound: Inbound, reply_to: R, admission: Admission) -> Self {
        Self {
            key: inbound.event.conversation_key(),
            messages: RefCell::new(vec![inbound]),
            reply_to,
            admission: Cell::new(admission),
            stop: Notify::new(),
            stopped: Cell::new(false),
            joined_at: Cell::new(Instant::now()),
            sealed: Cell::new(false),
        }
    }

    /// The lane a message runs in: its conversation, which is its chat, or its
    /// thread on a platform that has them. Messages in one conversation must
    /// reach it in order; messages in two share nothing that needs ordering.
    pub(crate) fn lane(&self) -> &ConversationKey {
        &self.key
    }

    /// Where the turn goes in its lane: where the most urgent of its messages
    /// does.
    pub(crate) fn admission(&self) -> Admission {
        self.admission.get()
    }

    /// Whether `other` is more of the album this turn is still taking. A
    /// preempting message never is more of a turn already stopped, which would
    /// drop it.
    pub(crate) fn takes(&self, other: &Self) -> bool {
        if self.sealed.get() || self.key != other.key {
            return false;
        }
        if self.stopped.get() && other.admission() == Admission::Preempt {
            return false;
        }
        let (ours, theirs) = (self.messages.borrow(), other.messages.borrow());
        ours.first().zip(theirs.first()).is_some_and(|(ours, theirs)| {
            let (ours, theirs) = (&ours.event, &theirs.event);
            ours.album.is_some()
                && ours.album == theirs.album
                && ours.sender.platform_user_id == theirs.sender.platform_user_id
        })
    }

    /// Take `other`'s messages into this turn, which preempts from now on if
    /// `other` does.
    pub(crate) fn join(&self, other: Self) {
        if other.admission() == Admission::Preempt {
            self.admission.set(Admission::Preempt);
        }
        self.messages.borrow_mut().extend(other.messages.into_inner());
        self.joined_at.set(Instant::now());
    }

    /// Wait until no more of the turn's album has come for a while, or until
    /// the turn is stopped. A message received in that while counts even if it
    /// is still being admitted, since what album it is of is not known before.
    /// A message of no album is a whole turn already.
    pub(crate) async fn gathered(&self, intake: &Intake) {
        let in_album = self.messages.borrow().iter().any(|part| part.event.album.is_some());
        while in_album && !self.stopped.get() {
            let parts = self.messages.borrow().len();
            let quiet = async {
                tokio::time::sleep_until(self.joined_at.get() + ALBUM_QUIET).await;
                intake.caught_up().await;
            };
            tokio::select! {
                () = quiet => {}
                () = self.stop.notified() => {}
            }
            if self.messages.borrow().len() == parts {
                break;
            }
        }
    }

    /// Close the turn to more messages and hand over the ones it has.
    pub(crate) fn seal(&self) -> Vec<Inbound> {
        self.sealed.set(true);
        self.messages.borrow().clone()
    }

    /// Every message the turn holds, for its heartbeat.
    pub(crate) fn messages(&self) -> Vec<Message> {
        self.messages.borrow().iter().map(|part| part.msg.clone()).collect()
    }
}
