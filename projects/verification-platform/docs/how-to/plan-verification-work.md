# Plan the work behind an unproved requirement

Use `trogon verify plan` after recording your
[requirements](trace-requirements.md) and any
[named domain decisions](record-domain-decisions.md).

```sh
"$TROGON" verify plan
"$TROGON" verify plan --only removed-stays-removed --json
```

The preview reads the same committed rules and validated local evidence as
the requirements report. It starts no proof, service, task assignment or
approval. The project journal remains the authority for work and decisions.

After `trogon verify submit`, use `trogon verify plan --submission` to plan
from the submitted evidence. This includes prerequisites of the selected
checks. The command validates the entire submission even with `--only`.
It stops if that report is missing or damaged. Omit the flag to plan from
a full local `check` or to discover work before running any checks.

## Find the question that needs an expert

The human-question group retains legacy unknowns and named open decisions.
It shows the responsible person or role when one has been recorded and
explicitly says unassigned otherwise. A shared decision appears once with
the requirements it affects. The full plan also shows unlinked open
decisions. A focused plan shows questions linked to the selected requirement.

An unanswered question does not erase the proposed engineering work.
The preview does not guess an answer, select an owner or decide which
engineering actions are safe to perform before an answer arrives.

Answer a named question in the committed decision record with its rationale.
The next plan no longer proposes asking that question. Assumptions and
implementation correspondence retain their separate obligations.

## Find the engineering gap

The engineering group proposes work to:

- Define a missing check or link a missing implementation.
- Run a check whose current full-run evidence is absent.
- Pin a missing Lean statement so its hypotheses can be reviewed independently.
- Establish an assumption instead of treating its text as proof.
- Supply a missing implication between a consumer and its premises.
- Prove correspondence between the agreed rule, checks and original code.

The dependency closure includes required premises, alternative routes and
declared implication checks. Background citations do not supply evidence.
Shared work has one proposed identity and lists the affected requirements.

When current full-run evidence is valid, the plan does not blindly propose
rerunning those checks. A missing implication or unproved correspondence
remains work even when every check has passed.

Suggested commands are argument arrays in JSON and shell-readable recipes
in text. They are independent recipes: running each separately can repeat a
shared dependency. The preview is not an execution scheduler.

## Retain the limits with the plan

Work IDs are deterministic within the declared subjects. They do not grant a
lease or authorize a dispatcher. Retain the report's commit, tree,
configuration and manifest digests when discussing its proposed work.

The whole requirements manifest is validated before filtering. Changed
or malformed current evidence stops the report. A new commit cannot use a
previous commit's report as current evidence.

Every proposed item stays `proposed`. The report remains advisory with an
unproved guarantee and `mathematical_verification: false`. Completing a
domain answer or running a model check does not by itself establish the
application's correctness.
