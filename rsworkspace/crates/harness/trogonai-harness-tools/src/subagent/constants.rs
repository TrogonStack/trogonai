/// What the model is told the tool is for.
///
/// Kept under [`trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES`],
/// because a provider is sent no more than that: a longer one arrives cut off
/// mid-sentence, and what it loses is whatever was said last. What a field
/// means is said on the field, where it has a cap of its own.
pub(super) const SUBAGENT_DESCRIPTION: &str = "Delegate work to child sessions and manage them. When to use: independent work that can run apart from this turn, or a follow-up to a child you hold an id or agent name for. When NOT to use: work you can do directly, looking for children you were not given, or more than one operation in a call. Pass exactly one of request or command. request is the simple form: action run gives one task to a temporary child and waits for its result; action message talks to a named persistent child, creating it on first use and queueing feedback while it works. command is the full manager API, one branch per call: create returns a child handle without waiting, and inspect.wait is how to wait for a child's result in this turn, never a shell sleep or repeated polling. Write a task a child can act on alone: what to do, what to return, and where to stop. Only a few children run at once; a limit refusal (child_limit_reached, too_many_running_children) is not fixed by resending, so follow its result.";
