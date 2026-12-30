---
term: "Decider"
section: "Event sourcing and the decider"
order: 1
---

# Decider

A Rust command type that implements `Decider`. Its state starts from `Default`
and evolves as events are replayed. Before each decision,
[`state.terminal_outcome()`](../architecture/decider.md#when-state-is-terminal)
reports how the stream ended, if it has ended. Otherwise `decide` evaluates the command.
