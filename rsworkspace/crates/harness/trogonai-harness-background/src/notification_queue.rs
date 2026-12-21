//! Holding a notification until the moment it is worth making a sound.
//!
//! Only an interactive session ever gets one. A one-shot `trogonai-agent ask`, an editor
//! speaking the agent client protocol, and a subagent running inside somebody
//! else's turn all have nobody sitting in front of them, so a chime from any of
//! them lands in a room where it means nothing.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::{
    AttentionRequiredHandler, AttentionRequiredInput, HandlerError, HandlerName, Hook, PostTurnEndHandler,
    PostTurnEndInput, ScopeKind,
};
use trogonai_harness_types::TurnPresentationOutcome;

use crate::notification::{Cue, Kind, Notification, Preferences};

pub use crate::constants::{ATTENTION_REQUIRED_HANDLER, TURN_END_HANDLER};

impl Preferences {
    /// Whether this kind of interruption is one the person agreed to.
    #[must_use]
    pub const fn enabled(self, kind: Kind) -> bool {
        match kind {
            Kind::TurnEnd => self.turn_end,
            Kind::AttentionRequired => self.attention_required,
        }
    }

    /// Whether this kind of interruption is wanted from this kind of session.
    #[must_use]
    pub const fn enabled_for_scope(self, kind: Kind, scope: ScopeKind) -> bool {
        matches!(scope, ScopeKind::Interactive) && self.enabled(kind)
    }

    /// Whether sound is on at all.
    ///
    /// The master switch moves both gates together, so the turn-end gate stands
    /// in for "sound on" at the cue points that belong to neither hook.
    #[must_use]
    pub const fn sound_enabled(self) -> bool {
        self.turn_end
    }

    /// Whether the cues that only the loudest setting plays should be played.
    ///
    /// The master switch still wins: turning sound off silences these too, even
    /// while the flag that asked for them is still set.
    #[must_use]
    pub const fn max_enabled(self) -> bool {
        self.sound_enabled() && self.max
    }
}

/// How many of each sound are owed right now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Ready {
    /// Turns that finished well.
    pub turn_end_success: usize,
    /// Turns that finished badly.
    pub turn_end_error: usize,
    /// Turns that started waiting on the person.
    pub attention_required: usize,
}

impl Ready {
    /// How many sounds are owed altogether.
    #[must_use]
    pub const fn total(self) -> usize {
        self.attention_required
            .saturating_add(self.turn_end_success)
            .saturating_add(self.turn_end_error)
    }

    /// Whether nothing is owed.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.total() == 0
    }

    /// A person waiting on a question hears about it before they hear that a turn ended,
    /// because the question is the one that still needs them.
    pub fn deliver(self, player: &dyn CuePlayer) {
        for _ in 0..self.attention_required {
            player.play_attention(Cue::Success);
        }
        for (count, cue) in [(self.turn_end_success, Cue::Success), (self.turn_end_error, Cue::Error)] {
            for _ in 0..count {
                player.play(cue);
            }
        }
    }
}

/// Whatever can put a sound into the room.
///
/// It is a seam here because nothing in this crate should know which of those two a cue turns
/// into, and because the thing that does know is an unported unit.
///
/// Here it is an argument to the calls that play, so a queue that has never been given one
/// cannot exist and there is no once-only install to get wrong.
pub trait CuePlayer {
    /// Makes the sound this cue stands for.
    fn play(&self, cue: Cue);

    /// Rings the terminal bell and plays this cue when audio is available.
    fn play_attention(&self, cue: Cue);
}

/// What a person has agreed to hear, and what they are owed.
///
/// Here the guarding is the caller's, which is what a `&mut self` says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct NotificationQueue {
    preferences: Preferences,
    pending_turn_end_success: usize,
    pending_turn_end_error: usize,
    pending_attention_required: usize,
}

impl NotificationQueue {
    /// A queue owing nothing, for a person who has agreed to nothing.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            preferences: Preferences {
                turn_end: false,
                attention_required: false,
                max: false,
            },
            pending_turn_end_success: 0,
            pending_turn_end_error: 0,
            pending_attention_required: 0,
        }
    }

    /// Records which interruptions the person has agreed to.
    pub const fn set_preferences(&mut self, next: Preferences) {
        self.preferences = next;
    }

    /// Which interruptions the person has agreed to.
    #[must_use]
    pub const fn preferences(&self) -> Preferences {
        self.preferences
    }

    /// Whether the cues that only the loudest setting plays should be played.
    #[must_use]
    pub const fn max_enabled(&self) -> bool {
        self.preferences.max_enabled()
    }

    /// Whether sound is on at all.
    #[must_use]
    pub const fn sound_enabled(&self) -> bool {
        self.preferences.sound_enabled()
    }

    /// Whether this kind of interruption is one the person agreed to.
    #[must_use]
    pub const fn enabled(&self, kind: Kind) -> bool {
        self.preferences.enabled(kind)
    }

    /// Whether this kind of interruption is wanted from this kind of session.
    #[must_use]
    pub const fn enabled_for_scope(&self, kind: Kind, scope: ScopeKind) -> bool {
        self.preferences.enabled_for_scope(kind, scope)
    }

    /// Takes one notification, and says whether it can be heard yet.
    ///
    /// A turn ending has to wait for the screen; somebody being asked for
    /// something does not, because the question is the thing on screen.
    pub const fn queue(&mut self, notification: Notification, presentation_pending: bool) -> bool {
        match notification.kind {
            Kind::TurnEnd => {
                if matches!(notification.cue, Cue::Error) {
                    self.pending_turn_end_error = self.pending_turn_end_error.saturating_add(1);
                } else {
                    self.pending_turn_end_success = self.pending_turn_end_success.saturating_add(1);
                }
                !presentation_pending
            }
            Kind::AttentionRequired => {
                self.pending_attention_required = self.pending_attention_required.saturating_add(1);
                true
            }
        }
    }

    /// Whether the screen catching up has released a sound that was waiting.
    #[must_use]
    pub const fn presentation_finished(&self) -> bool {
        self.pending_turn_end_success != 0 || self.pending_turn_end_error != 0
    }

    /// Hands over everything that can be heard now, and forgets it.
    ///
    /// What the screen is still holding back stays counted, so a turn that ends
    /// mid-draw is heard on the next pass rather than dropped.
    pub const fn take_ready(&mut self, presentation_pending: bool) -> Ready {
        let ready = Ready {
            turn_end_success: if presentation_pending {
                0
            } else {
                self.pending_turn_end_success
            },
            turn_end_error: if presentation_pending {
                0
            } else {
                self.pending_turn_end_error
            },
            attention_required: self.pending_attention_required,
        };
        if !presentation_pending {
            self.pending_turn_end_success = 0;
            self.pending_turn_end_error = 0;
        }
        self.pending_attention_required = 0;
        ready
    }

    /// Plays everything that can be heard now, and forgets it.
    pub fn flush(&mut self, player: &dyn CuePlayer, presentation_pending: bool) -> usize {
        let ready = self.take_ready(presentation_pending);
        ready.deliver(player);
        ready.total()
    }

    /// Plays a cue right now, without waiting for the screen.
    ///
    /// They are gated on the master switch alone, because there is no turn or question for a
    /// finer gate to be about.
    pub fn play_cue(&self, player: &dyn CuePlayer, cue: Cue) {
        if self.sound_enabled() {
            player.play(cue);
        }
    }

    /// Plays a cue that only the loudest setting asks for.
    ///
    /// Silent unless sound is on and the person asked for every cue rather than only the ones
    /// that end a turn.
    pub fn play_max_cue(&self, player: &dyn CuePlayer, cue: Cue) {
        if self.max_enabled() {
            player.play(cue);
        }
    }
}

/// Which sound a finished turn makes, if it makes one.
///
/// A turn somebody stopped already made its sound when they stopped it, and a
/// turn that is only pausing is not finished, so neither is heard again here.
#[must_use]
pub const fn cue_for(outcome: TurnPresentationOutcome) -> Option<Cue> {
    match outcome {
        TurnPresentationOutcome::Completed => Some(Cue::Success),
        TurnPresentationOutcome::Failed => Some(Cue::Error),
        TurnPresentationOutcome::Interrupted | TurnPresentationOutcome::Paused => None,
    }
}

/// Wherever a notification goes once a hook has decided it is warranted.
pub trait NotificationSink: Send + Sync {
    /// Which interruptions the person has agreed to.
    fn preferences(&self) -> Preferences;

    /// Takes one notification, to be played when the screen allows.
    fn queue(&self, notification: Notification);
}

/// Asks for a sound when an interactive turn ends.
pub struct TurnEnd {
    name: HandlerName,
    sink: Arc<dyn NotificationSink>,
}

impl TurnEnd {
    /// A handler queueing into `sink`.
    #[must_use]
    pub fn new(sink: Arc<dyn NotificationSink>) -> Self {
        Self {
            name: handler_name(TURN_END_HANDLER),
            sink,
        }
    }
}

impl Hook for TurnEnd {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl PostTurnEndHandler for TurnEnd {
    async fn run(&self, input: PostTurnEndInput) -> Result<(), HandlerError> {
        if !self
            .sink
            .preferences()
            .enabled_for_scope(Kind::TurnEnd, input.invocation.scope.kind())
        {
            return Ok(());
        }
        let Some(cue) = cue_for(input.outcome) else {
            return Ok(());
        };
        self.sink.queue(Notification {
            kind: Kind::TurnEnd,
            cue,
        });
        Ok(())
    }
}

/// Asks for a sound when an interactive turn starts waiting on a person.
pub struct Attention {
    name: HandlerName,
    sink: Arc<dyn NotificationSink>,
}

impl Attention {
    /// A handler queueing into `sink`.
    #[must_use]
    pub fn new(sink: Arc<dyn NotificationSink>) -> Self {
        Self {
            name: handler_name(ATTENTION_REQUIRED_HANDLER),
            sink,
        }
    }
}

impl Hook for Attention {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl AttentionRequiredHandler for Attention {
    async fn run(&self, input: AttentionRequiredInput) -> Result<(), HandlerError> {
        if !self
            .sink
            .preferences()
            .enabled_for_scope(Kind::AttentionRequired, input.invocation.scope.kind())
        {
            return Ok(());
        }
        self.sink.queue(Notification::new(Kind::AttentionRequired));
        Ok(())
    }
}

#[expect(
    clippy::expect_used,
    reason = "callers pass the built-in handler name constants, which are valid handler names"
)]
fn handler_name(name: &str) -> HandlerName {
    HandlerName::new(name).expect("the built-in handler names are valid")
}

#[cfg(test)]
mod tests;
