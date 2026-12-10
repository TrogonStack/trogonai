Before you finish a change, run the narrowest `mise run check:*` task that
covers it (`mise run check` when it spans stacks), and report the real result,
including failures you did not cause.

For a Rust fix, show that its new test fails without it:
`mise run rust:fix-proof <crate> <test-filter> <file>:<line>[-<end>]` (add
`--base origin/main` when the fix replaced a line). Only `PROVEN` counts.

Follow repository ADRs during implementation and review.

When an experiment or benchmark compares conditions, follow the
[run controlled experiments](.agents/skills/run-controlled-experiments/SKILL.md)
skill and the Measurements section of `experiments/README.md`.

For mise automation layout, also follow the shared
[mise tasks and shared code ADR](https://github.com/straw-hat-team/adr/blob/main/src/adrs/6647967335/README.md)
and [reserved repository directories ADR](https://github.com/straw-hat-team/adr/blob/main/src/adrs/9316364013/README.md).

Shared agent skills live in `.agents/skills`, and `.claude/skills` links to it.
Add one with `mise run skills:add <source> <skill>`, which records it in
`skills-lock.json`; commit both, and never edit an added skill by hand. Name
personal skills `internal-*` so git ignores them.
