Before you finish a change, run the narrowest `mise run check:*` task that
covers it (`mise run check` when it spans stacks), and report the real result,
including failures you did not cause.

Follow repository ADRs during implementation and review.

For mise automation layout, also follow the shared
[mise tasks and shared code ADR](https://github.com/straw-hat-team/adr/blob/main/src/adrs/6647967335/README.md)
and [reserved repository directories ADR](https://github.com/straw-hat-team/adr/blob/main/src/adrs/9316364013/README.md).
