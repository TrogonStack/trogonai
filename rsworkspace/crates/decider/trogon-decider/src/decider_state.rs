use crate::Evolve;
use std::ops::Deref;

/// Describes when a stream can no longer accept commands.
///
/// The outcome belongs to the state. An open-ended stream uses
/// [`std::convert::Infallible`] and explicitly returns `None`.
pub trait Terminal {
    /// The domain value that explains how this instance ended.
    type Outcome: Clone + std::fmt::Debug + Send + Sync + 'static;

    /// Borrows the existing outcome, or returns `None` while commands are possible.
    fn terminal_outcome(&self) -> Option<&Self::Outcome>;
}

/// The state required by a decider for initialization, replay and command admission.
pub trait DeciderState<Event>: Default + Evolve<Event> + Terminal {}

impl<S, Event> DeciderState<Event> for S where S: Default + Evolve<Event> + Terminal {}

/// A state checked for admission to a single decision.
///
/// The checked borrow is the only way to pass state to [`crate::Decider::decide`].
/// Use [`crate::evaluate_decision`] to run the whole decision, including any
/// [`crate::Act`] steps, with one admission check.
#[derive(Debug)]
pub struct Active<'a, S> {
    state: &'a S,
}

impl<'a, S: Terminal> Active<'a, S> {
    /// Checks the state and returns its existing outcome if it has ended.
    pub fn try_new(state: &'a S) -> Result<Self, S::Outcome> {
        match state.terminal_outcome() {
            Some(outcome) => Err(outcome.clone()),
            None => Ok(Self { state }),
        }
    }

    /// Returns the checked state for pattern matching or borrowing.
    pub fn into_state(self) -> &'a S {
        self.state
    }
}

impl<S> Deref for Active<'_, S> {
    type Target = S;

    fn deref(&self) -> &Self::Target {
        self.state
    }
}
