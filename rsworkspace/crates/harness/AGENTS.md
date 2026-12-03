The harness crates are an embeddable coding-agent core with native CLI, terminal, and WebAssembly component consumers. Preserve observable behavior, file formats, and wire protocols when changing internals.

## Before declaring work ready

Run `mise run check:rust` (see the root `AGENTS.md`), then these from `rsworkspace`, and state which ones you ran. "It compiles" is not a report.

1. `cargo clippy -p <crate> --all-targets --all-features -- -D warnings` for every crate you changed
2. `cargo test -p <crate> --all-features` for every crate you changed
3. `mise run github:workflows:ci-harness:wasm-build` for any change to a host-independent crate
4. For a fix, show that its new test fails without the fix: `mise run rust:fix-proof <crate> <test-filter> <file>:<line>[-<end>]` comments out the lines that connect the fix, runs the test, and restores them. If the fix replaced a line, add `--base origin/main` to put the old line back instead. Quote the test and the assertion it prints. Only `PROVEN` counts: a test that still passes, or fails only by timing out or not compiling, does not prove the fix.

## Rules that are not negotiable

- **No `std::fs`, `std::process`, `std::net`, `std::time::SystemTime::now`, or an HTTP client in a host-independent crate.** Reach the outside world through `trogonai-harness-host` traits. The wasm32 build in CI exists to catch violations; do not work around it by feature-gating the platform call.
- **No `unsafe`.** Each crate denies it.
- **No cycles.** If crate A needs a type from crate B and B already depends on A, the type belongs in `trogonai-harness-contracts`. Check the direction before adding a dependency to fix a compile error.
- **`trogonai-harness-tooling` never names a concrete tool.** Register tools from `trogonai-harness-core`.
- **No async runtime in a host-independent crate.** `tokio` belongs to binaries and native hosts.
- **Public items are documented.** `missing_docs` is a warning and CI denies warnings.

## Conventions

- Newtypes over bare strings for identifiers. A `SessionId` and a `ToolCallId` must not be interchangeable.
- Model an invalid state out of existence before validating against it. `ToolRisk` is one enum rather than two booleans for exactly this reason.
- Errors: `thiserror` per crate, with variants a caller can act on differently. Do not collapse distinct failures into one `String` arm.
- A failure the model caused (unknown tool, bad arguments, denied call) is a `ToolResult` it can correct, not an `Err` that aborts the turn.
- No emoji in code, output, or docs.

## Tests

Test against the real `Dispatcher` and real tools using the `memory` feature of `trogonai-harness-host`. Exercise capability boundaries through those implementations; do not add a mock that bypasses the dispatcher.

Name tests as the claim they make: `an_unresolved_ask_is_treated_as_denied`, not `test_ask`.
