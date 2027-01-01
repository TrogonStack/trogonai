---
term: "Decider"
section: "Event sourcing and the decider"
order: 1
---

# Decider

A Rust command type that implements `Decider`. Its state starts from `Default`
and evolves as events are replayed. The engine checks the
[terminal rule](../architecture/decider.md#when-state-is-terminal) before
calling `decide`. Native callers receive `success.terminal_outcome` when
the command succeeds.
