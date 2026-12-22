# Declared verification targets

The requirements and retained-evidence reports include the configured target
of each check. This lets a reviewer compare the agreed rule with the formal
proposition, model configuration or executed scenarios.

Target metadata is a declaration. Its `authority` is `declared-only`.
A producer result describes what was checked against that declaration.
Neither establishes that the natural-language requirement and the
implementation have the same meaning.

| Method | Target metadata | What to review |
| --- | --- | --- |
| Lean | Theorem names, complete expected statements and statement-binding state | Check the quantified domain and every hypothesis. The existing checker compares the printed proposition when a statement is pinned. |
| TLC | Positive configuration, control configuration and expected control violation | Read the model, bounds and invariants in the configurations. The expected control violation is not an inventory of every property checked. |
| Hydro | Cargo manifest, target, scenario and control names, expected execution counts | Read the assertions and confirm the finite execution counts. These are execution observations, not universal proofs. |

## Lean statement binding

A check with a complete `statements` map reports `statement_binding: pinned`.
The existing Lean checker requires the printed proposition for each named
theorem to match the configured statement, including its hypotheses.

A legacy check without that map reports `statement_binding: unpinned`.
Its retained result can still describe the named theorem and control.
It does not establish that the intended proposition was independently pinned.

The [work preview](../how-to/plan-verification-work.md) proposes
`pin-statement` work once per unpinned Lean check in the linked dependency
closure. That work remains even when a legacy check has valid retained
evidence.

Adding the expected statements removes the pinning gap. It leaves
assumptions, source correspondence, decision authority and other missing
evidence unchanged. Pinning a model proposition is not a proof about the
original Rust implementation.

## Inspect declarations and results together

Before running a check, use `trogon verify requirements --json` to inspect
the declared target. After a full check on the same commit, both
`requirements` and `explain` show the target alongside validated retained
observations.

For retained evidence, the target comes from the check specification in the
validated evidence packet. A declaration with no result remains visibly
unexecuted. A weaker proposition under an unchanged theorem name must not
inherit a result for a different specification.
