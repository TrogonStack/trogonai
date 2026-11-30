//! Constants for the `ask::subagent_child::outcome_tests` module.

pub(super) const CHILD_SAYS_DONE: &str = "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"done\"}\n\ndata: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\ndata: [DONE]\n\n";
