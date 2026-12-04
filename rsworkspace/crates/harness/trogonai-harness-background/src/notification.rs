//! Telling a person that runtime wants them.
//!
//! The sounds themselves live under the host, because playing one is a platform
//! job. What is written here is which sounds exist, when they are allowed, and
//! the seam a product surface implements to actually make them.

use trogonai_harness_contracts::AttentionKind;
use trogonai_harness_contracts::hook::DuplicateHandlerName;
use trogonai_harness_types::TurnId;

/// Which interruptions a person has agreed to.
///
/// Every gate starts closed. A person who has never been asked has not
/// consented, and the whole point of the feature is that it is wanted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Preferences {
    /// Make a sound when a turn finishes.
    pub turn_end: bool,
    /// Make a sound when a turn starts waiting on the person.
    pub attention_required: bool,
    /// Keep the ordinary gates and additionally play the direct cues.
    pub max: bool,
}

/// One sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Cue {
    /// Something finished.
    #[default]
    Success,
    /// Something failed.
    Error,
    /// The long one, for a turn that took a while.
    Bloom,
    /// A key going down.
    Press,
    /// A key.
    Click,
    /// A key coming back up.
    Release,
    /// A setting flipping.
    Toggle,
}

impl Cue {
    /// The name this cue is written down under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Error => "error",
            Self::Bloom => "bloom",
            Self::Press => "press",
            Self::Click => "click",
            Self::Release => "release",
            Self::Toggle => "toggle",
        }
    }
}

/// Why the person is being interrupted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The turn is over.
    TurnEnd,
    /// The turn is waiting on them.
    AttentionRequired,
}

impl Kind {
    /// The name this kind is written down under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::TurnEnd => "turn_end",
            Self::AttentionRequired => "attention_required",
        }
    }
}

/// One interruption, and the sound it makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Notification {
    /// Why the person is being interrupted.
    pub kind: Kind,
    /// What they hear.
    pub cue: Cue,
}

impl Notification {
    /// An interruption that makes the ordinary sound.
    #[must_use]
    pub const fn new(kind: Kind) -> Self {
        Self {
            kind,
            cue: Cue::Success,
        }
    }
}

/// Whoever can actually make a sound on this machine.
///
/// Queueing and playing are separate calls because they answer to different
/// clocks. A notification is queued the moment the turn reaches the state that
/// warrants it, and it is played once whatever is on screen has finished being
/// drawn, so a sound never lands ahead of the thing it is about.
pub trait NotificationProvider {
    /// Prepares whatever the platform needs before a sound can be made.
    ///
    /// # Errors
    ///
    /// Returns [`DuplicateHandlerName`] when the hooks this provider registers
    /// are already registered.
    fn configure(&self) -> Result<(), DuplicateHandlerName>;

    /// Records which interruptions the person has agreed to.
    fn set_preferences(&self, preferences: Preferences);

    /// Which interruptions the person has agreed to.
    fn preferences(&self) -> Preferences;

    /// Whether the direct cues are on.
    fn max_enabled(&self) -> bool;

    /// Holds one notification until the screen has caught up.
    fn queue(&self, notification: Notification);

    /// Reports that the screen has caught up.
    fn presentation_finished(&self);

    /// Plays whatever is being held.
    fn flush(&self);

    /// Plays one cue, subject to the ordinary gates.
    fn play_cue(&self, cue: Cue);

    /// Plays one cue, subject to the direct-cue gate.
    fn play_max_cue(&self, cue: Cue);

    /// Reports that a turn has started waiting on the person.
    fn dispatch_attention_required(&self, turn_id: TurnId, kind: AttentionKind);
}

#[cfg(test)]
mod tests;
