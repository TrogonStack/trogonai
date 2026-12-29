use crate::Evolve;

/// State initialization, replay, and lifetime shared by deciders.
///
/// [`Default`] supplies the initial state and [`Evolve`] applies each event.
pub trait DeciderState<Event>: Default + Evolve<Event> {
    /// Returns `true` only when no future command can change this instance.
    ///
    /// A host can use this signal to release cached state. Return `false` for
    /// an open-ended lifetime or when this state cannot establish finality.
    fn is_terminal(&self) -> bool;
}
