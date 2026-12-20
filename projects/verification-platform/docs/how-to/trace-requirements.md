# Trace a requirement to its checks

Use `trogon verify requirements` in a clean repository with the `checks`
profile. The report joins an agreed Given/When/Then rule to its configured
checks, declared implementation references, assumptions and unanswered
questions. It works before a check has run. The inspection bootstrap uses installed tooling without automatically installing missing tools.

## Start before formal checks exist

For a new repository, initialize the checks profile without a starter:

```sh
"$TROGON" verify init --project orders
```

This creates `verify.json` with an empty checks list. Add a requirements
manifest whose rules explicitly use empty check and implementation lists
where work has not started. Commit both files before inspecting requirements.
The requirements view permits this discovery state. Commands that execute
or submit checks still require a nonempty configured check inventory.

## Record the rule

Create `.config/trogon/requirements.json`. For a repository whose
`verify.json` contains the Lean check `removal`, a rule could be:

```json
{
  "version": 1,
  "requirements": [
    {
      "id": "removed-stays-removed",
      "given": "The schedule has been removed",
      "when": "An old client requests a resume",
      "then": "The schedule remains removed",
      "checks": ["removal"],
      "implementation": [
        {
          "path": "src/scheduler.rs",
          "symbol": "ResumeSchedule::decide"
        }
      ],
      "assumptions": [
        "The supplied history contains every committed event"
      ],
      "unknowns": [
        "What should happen to an occurrence already dispatched before removal?"
      ]
    }
  ]
}
```

Replace the source path and symbol with the implementation in your repository.
The source file must be a regular committed file. The symbol is a declared
reference; this command does not establish that its behavior matches the rule.

Keep the check ID from the committed configuration. A requirement may name
different methods, but each must address that requirement. A link alone
does not establish that the theorem or scenario expresses the intended rule.

If a rule has no check or implementation yet, keep the fields present with `checks: []` and `implementation: []`. The report lists those missing links as gaps and leaves the requirement unproved. Other valid requirements remain inspectable. Record unanswered domain questions in `unknowns`; do not invent a check or implementation to fill the gap.

Commit the manifest and any referenced source changes, then inspect the report:

```sh
git add .config/trogon/requirements.json
git commit -s -m "docs: retain the rule behind schedule removal checks"
"$TROGON" verify requirements
"$TROGON" verify requirements --only removed-stays-removed --json
```

The whole manifest is validated before selecting a requirement. An invalid
unselected rule cannot disappear behind `--only`.

## Link named domain decisions

Use [manifest version 2](record-domain-decisions.md) to give a question a stable ID, name its responsible expert and retain an answer with its rationale. An unanswered question stays visible and does not close a proof obligation. Version 1 remains supported.

## Bind the exact formal statement

Use [manifest version 3](bind-formal-statements.md) to associate a requirement
with an already linked Lean theorem and its complete configured proposition.
Check and submit enforce each declared match, including hypotheses, before
execution or review. Empty bindings remain explicit gaps. Versions 1 and 2
remain supported; matching text does not establish requirement equivalence
or implementation correspondence.

## Find the next work

Use [`trogon verify plan`](plan-verification-work.md) to separate questions for a domain expert from proposed checks, assumption work and implementation bindings. It preserves missing work without executing or assigning it.

## Review a change

[Compare a new commit with a full check or submission](repository-cli.md#find-affected-checks-before-a-full-run)
using `trogon verify impact --since "$BASE" --json`. The separate
`requirement_impact` section uses committed rules, linked decisions, check
dependencies and the contents of linked source files at both revisions.
A changed file triggers review even if the named symbol did not change.
A removed rule is listed separately. This comparison does not transfer
approval or prove behavior.

## Inspect an Atlas origin

[Associate a supported Atlas scenario origin](inspect-atlas-origin.md) with a declared requirement under an independently selected issuer pin. The origin inspection preserves the original model reference and leaves semantic correspondence and approval unestablished.

## Read the evidence

Before a full check, the report identifies the configured checks as not run.
After running `"$TROGON" verify check`, rerun `requirements` on the same
commit. The report validates the retained full check and its evidence digests
before displaying the observations. It launches no producer and starts no
journal or review service.

If you went straight to `submit`, select its separate report explicitly.

```sh
"$TROGON" verify requirements --submission
"$TROGON" verify requirements --submission --only removed-stays-removed --json
"$TROGON" verify plan --submission
```

The JSON field `source` identifies `check` or `submit`. Without the flag,
it is `null` and linked checks show `not-run` until a full local check succeeds.
With the flag, a missing or damaged submission stops the command even if a
local check passed. Both views work with the dashboard stopped. Use
`verify confirm` with an exported receipt and the running service to check
current publication. Add [`--requirements`](repository-cli.md#approve-one-decision)
to see which published checks are linked to each rule.

A new commit needs its own report. Damaged evidence for the current commit
causes an error. It is not silently replaced by an older successful run.
The report includes the commit, tree, configuration and manifest digests and
the hashes of the referenced committed source files.

Inspect the [declared verification target](../reference/check-targets.md) beside each result: the complete pinned Lean proposition, TLC configuration and control expectation, or finite Hydro scenario inventory. The declaration does not establish correspondence to the rule.

Read the method scope with each result:

- Lean observations concern the named propositions in the supplied model.
- TLC observations concern the model and its explored configuration.
- Hydro observations concern the recorded finite executions.

All of these observations can pass while the implementation correspondence
remains unproved. The requirement report retains `unproved` and
`mathematical_verification: false` even when every linked check has evidence.
Assumptions remain assumptions. Unanswered questions appear as “We don’t know”.

This report supplies traceability for the future Atlas integration.
It does not import an Atlas design, prove a natural-language statement,
validate a human decision or opt-out, or change publication and release
decisions. The existing journal remains the authority for those decisions.
