use crate::Evolve;
use std::ops::Deref;

/// Describes when a stream can no longer accept commands.
///
/// An open-ended stream uses [`std::convert::Infallible`] and returns `None`.
pub trait Terminal: Sized {
    /// A compact reason the instance ended, such as `VaultUseAttemptOutcome::Succeeded`.
    /// Use unit variants and keep payloads in the state returned to the caller.
    ///
    /// ```compile_fail,E0277
    /// use trogon_decider_engine::{Terminal, TerminalCheck};
    /// struct Binding;
    /// impl Terminal for Binding {
    ///     type Outcome = String;
    ///     fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
    ///         None
    ///     }
    /// }
    /// ```
    type Outcome: Copy + Eq + std::fmt::Debug + Send + Sync + 'static;

    /// Classifies a decision at admission or after its complete event batch.
    /// Return `None` while the stream can still accept commands.
    ///
    /// ```compile_fail,E0308
    /// use trogon_decider_engine::Terminal;
    /// fn bypass<S: Terminal>(state: &S) {
    ///     S::terminal_outcome(state);
    /// }
    /// ```
    ///
    /// ```compile_fail,E0599
    /// use trogon_decider_engine::Terminal;
    /// fn bypass<S: Terminal>(state: &S) {
    ///     state.terminal_outcome();
    /// }
    /// ```
    fn terminal_outcome(state: TerminalCheck<Self>) -> Option<Self::Outcome>;
}

/// A read-only borrow supplied by the engine to the terminal rule.
///
/// ```compile_fail,E0451
/// use trogon_decider_engine::TerminalCheck;
/// fn forge<S>(state: &S) -> TerminalCheck<S> {
///     TerminalCheck { state }
/// }
/// ```
///
/// ```compile_fail,E0594
/// use trogon_decider_engine::TerminalCheck;
/// fn change(mut state: TerminalCheck<u64>) {
///     *state += 1;
/// }
/// ```
#[derive(Debug)]
pub struct TerminalCheck<'a, S> {
    state: &'a S,
}

impl<'a, S> TerminalCheck<'a, S> {
    /// Delegates this check to a nested state with the same lifetime rule.
    pub fn outcome_for<T: Terminal>(self, select: impl FnOnce(&S) -> &T) -> Option<T::Outcome> {
        terminal_outcome(select(self.state))
    }

    /// Borrows the state for pattern matching.
    pub fn into_state(self) -> &'a S {
        self.state
    }
}

impl<S> Deref for TerminalCheck<'_, S> {
    type Target = S;

    fn deref(&self) -> &Self::Target {
        self.state
    }
}

/// Runs the domain rule at a decision boundary.
pub fn terminal_outcome<S: Terminal>(state: &S) -> Option<S::Outcome> {
    S::terminal_outcome(TerminalCheck { state })
}

/// The state required by a decider for initialization, replay and command admission.
pub trait DeciderState<Event>: Default + Evolve<Event> + Terminal {}

impl<S, Event> DeciderState<Event> for S where S: Default + Evolve<Event> + Terminal {}

/// A state checked for admission to a single decision.
///
/// [`crate::evaluate_decision`] creates this borrow after checking admission
/// once for the entire decision, including any [`crate::Act`] steps.
/// Callers cannot wrap an unchecked state themselves.
///
/// ```compile_fail,E0451
/// use trogon_decider_engine::Active;
///
/// fn unchecked<S>(state: &S) -> Active<S> {
///     Active { state }
/// }
/// ```
///
/// A decision can read the checked state but cannot mutate it.
///
/// ```compile_fail,E0594
/// use trogon_decider_engine::Active;
///
/// fn change(mut state: Active<u64>) {
///     *state += 1;
/// }
/// ```
#[derive(Debug)]
pub struct Active<'a, S> {
    state: &'a S,
}

impl<'a, S: Terminal> Active<'a, S> {
    pub(crate) fn try_new(state: &'a S) -> Result<Self, S::Outcome> {
        match terminal_outcome(state) {
            Some(outcome) => Err(outcome),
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
