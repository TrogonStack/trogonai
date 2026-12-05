Before you finish a change, run the narrowest `mise run check:*` task that
covers it (`mise run check` when it spans stacks), and report the real result,
including failures you did not cause.

For a Rust fix, show that its new test fails without it:
`mise run rust:fix-proof <crate> <test-filter> <file>:<line>[-<end>]` (add
`--base origin/main` when the fix replaced a line). Only `PROVEN` counts.

Follow repository ADRs during implementation and review.

For mise automation layout, also follow the shared
[mise tasks and shared code ADR](https://github.com/straw-hat-team/adr/blob/main/src/adrs/6647967335/README.md)
and [reserved repository directories ADR](https://github.com/straw-hat-team/adr/blob/main/src/adrs/9316364013/README.md).
