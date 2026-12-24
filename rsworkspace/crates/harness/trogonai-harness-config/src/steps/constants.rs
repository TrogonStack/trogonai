use super::MaxAgentSteps;

/// The cap one turn of a child session runs under when nobody set one.
///
/// A root turn in an editor is watched by the person who started it, so it
/// runs unbounded unless they say otherwise. A child is watched by nobody while
/// it runs, and a child that loops would otherwise spend the parent's budget without end, so it
/// gets a cap generous enough for real delegated work. `max_subagent_steps: 0`
/// still lifts it.
pub const DEFAULT_SUBAGENT_STEPS: MaxAgentSteps = MaxAgentSteps::from_count(100);

/// The cap one turn of a headless run (`ask`, and the `pr` and `issue`
/// workflows) goes by when nobody set one.
///
/// Nobody watches a headless run while it works, so a turn that loops would
/// spend without end. Real tasks fit well inside it: on the real-repo bug-fix
/// suite, uncapped runs took a median of 17 steps and at most 94.
/// `max_agent_steps: 0` still lifts it.
pub const DEFAULT_HEADLESS_STEPS: MaxAgentSteps = MaxAgentSteps::from_count(200);
