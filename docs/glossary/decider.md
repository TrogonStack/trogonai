---
term: "Decider"
section: "Event sourcing and the decider"
order: 1
---

# Decider

A Rust command type that implements `Decider`. Its state starts from `Default`
and evolves as events are replayed. The pure function `decide` evaluates a command.
[`state.is_terminal()`](../architecture/decider.md#when-state-is-terminal) reports
when no future command can change the state.
