# Record a domain question and its answer

Use requirements manifest version 2 when a rule depends on a named domain
decision. A question can remain open while unrelated implementation and
verification work proceeds.

These are committed authoring records. The requirements report does not
authenticate the named person or role, approve an answer, authorize
administrative action or waive a proof obligation. Runtime decisions retain
their existing journal and review owners.

## Keep the question open

A version 2 manifest has `version`, `requirements` and `decisions`.
Each requirement also has a `decisions` list of IDs. Keep the other
[requirement fields](trace-requirements.md) unchanged.

For example, a discovery-only rule can link an unanswered question without
inventing a check, implementation or owner:

```json
{
  "version": 2,
  "requirements": [
    {
      "id": "already-dispatched",
      "given": "An occurrence may already have been dispatched",
      "when": "The schedule is removed",
      "then": "The agreed external-effect policy applies",
      "checks": [],
      "implementation": [],
      "assumptions": [],
      "unknowns": [],
      "decisions": ["dispatched-effect-policy"]
    }
  ],
  "decisions": [
    {
      "id": "dispatched-effect-policy",
      "question": "What should happen to an occurrence already dispatched before removal?",
      "state": "open",
      "responsible": null
    }
  ]
}
```

Use an actual responsible domain expert or role when known. An explicit
`null` records that this is still unassigned. The report shows “We don’t know”
for the question and retains the affected requirement's `open-decisions`
gap.

Several requirements may reference the same decision. The full report
also retains decisions that are not linked yet. Filtering requirements
does not skip validation of other rules or decision records.

## Retain an answer and its reason

When the responsible expert supplies an answer, replace that decision with
an `answered` record. Keep its ID and question. Supply a nonempty
`responsible`, `answer` and `rationale`, then commit the change.

An open record must not contain answer fields. An answered record must
contain the answer, rationale and responsible role or person. Unsupported
states, duplicate IDs and references to absent decisions fail validation.
A version 1 manifest continues to use its existing fields and report.

Inspect the committed result:

```sh
"$TROGON" verify requirements
"$TROGON" verify requirements --only already-dispatched --json
```

The version 2 JSON report identifies its schema and labels decision authority
`declared-only`. Answering the question removes its open-decision gap.
It does not establish an assumption, prove the requirement or upgrade a
model result to an implementation guarantee. A new commit needs fresh
evidence for that commit.

An answer can require revising the linked Given/When/Then rule or its checks.
Keep those edits under review together. This command does not decide
whether the answer and the rule agree.

Verification opt-outs remain outside this manifest. An answered domain
question cannot silently become permission to accept an unproved or
contradicted guarantee.
