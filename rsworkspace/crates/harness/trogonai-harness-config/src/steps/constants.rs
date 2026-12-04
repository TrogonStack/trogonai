use super::MaxAgentSteps;

/// The cap one turn of a child session runs under when nobody set one.
///
/// A root turn is watched by the person who started it, so it runs unbounded
/// unless they say otherwise. A child is watched by nobody while it runs, and a
/// child that loops would otherwise spend the parent's budget without end, so it
/// gets a cap generous enough for real delegated work. `max_subagent_steps: 0`
/// still lifts it.
pub const DEFAULT_SUBAGENT_STEPS: MaxAgentSteps = MaxAgentSteps::from_count(100);
