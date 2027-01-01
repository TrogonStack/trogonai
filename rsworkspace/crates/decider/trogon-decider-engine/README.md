# trogon-decider-engine

This internal crate creates `TerminalCheck<State>` for the terminal rule and
`Active<State>` for an admitted command. It evaluates the complete decision,
including its `Act` steps. The native runtime and WASM guest share this code
so they admit commands and apply events in the same order.

Implement commands with [trogon-decider](../trogon-decider/README.md).
Execute native commands with [CommandExecution](../trogon-decider-runtime/README.md).
Domain tests use [trogon-decider-testing](../trogon-decider-testing/README.md) as a dev-dependency.
