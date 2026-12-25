# Bind a requirement to a formal statement

Use manifest version 3 to name the exact Lean proposition a requirement
depends on. Each binding must match an independently pinned statement in
the committed check configuration, including its hypotheses.

Set `TROGON` to your trusted executable and install the pinned Lean tools
as described in the [repository CLI guide](repository-cli.md). Run this
example in a consuming Git repository without a verification configuration.

## Generate the starter requirements

For a new checks project, generate the known Lean model rules and their
exact statement bindings together:

```sh
"$TROGON" verify init --project schedules --example lean --requirements
git add .config/trogon verification
git commit -s -m "test: retain Lean starter requirements"
"$TROGON" verify requirements
"$TROGON" verify plan
"$TROGON" verify check
```

Review the generated version 3 `.config/trogon/requirements.json` alongside
`.config/trogon/verify.json`. The requirements describe the starter model,
leave `implementation: []`, and explicitly ask which production implementation
should implement each rule. They remain unproved declarations.

`--requirements` requires the checks profile and a Lean example. You may
combine other examples, but the generated requirements bind only the known
Lean rules. The command refuses existing or linked destinations before
writing the batch. It does not infer requirements from your application.

The remaining steps show how to write a binding manually in a separate
fresh repository. Omit `--requirements` on that path.

## Configure and review the target

Create the Lean starter:

```sh
"$TROGON" verify init --project schedules --example lean
```

Review the generated `removal` check in `.config/trogon/verify.json`.
Its theorem inventory and expected statements include:

```json
{
  "theorems": ["removalPreventsResume", "pausedAllowsResume"],
  "statements": {
    "removalPreventsResume": "canResume Schedule.deleted = false",
    "pausedAllowsResume": "∀ (s : Schedule), s = Schedule.paused → canResume s = true"
  }
}
```

Keep the paused-state hypothesis when associating the positive rule.
A theorem name alone does not pin that proposition. Review the expected
statement in the check configuration separately from the requirement.

## Record the binding

Write this complete `.config/trogon/requirements.json`:

```sh
cat > .config/trogon/requirements.json <<'JSON'
{
  "version": 3,
  "requirements": [
    {
      "id": "paused-resume-permitted",
      "given": "The modeled schedule state s is paused",
      "when": "The model evaluates whether s may resume",
      "then": "canResume s returns true",
      "checks": ["removal"],
      "implementation": [],
      "assumptions": [],
      "unknowns": ["Which production implementation should implement this model rule?"],
      "decisions": [],
      "obligations": [
        {
          "check": "removal",
          "theorem": "pausedAllowsResume",
          "statement": "∀ (s : Schedule), s = Schedule.paused → canResume s = true"
        }
      ]
    }
  ],
  "decisions": []
}
JSON
git add .config/trogon verification
git commit -s -m "docs: retain the proposition behind paused resume"
"$TROGON" verify requirements --only paused-resume-permitted
"$TROGON" verify plan --only paused-resume-permitted
"$TROGON" verify check
"$TROGON" verify requirements --only paused-resume-permitted --json
```

The example leaves implementation discovery open with
`implementation: []`. The reported requirement remains unproved.

Each `obligations` entry has exactly `check`, `theorem` and `statement`.
The check must already appear in the rule's `checks` list and use Lean.
The theorem must belong to that check's inventory, and the statement must
exactly match its configured pin. Duplicate check/theorem pairs, unsupported
methods and altered propositions are rejected. A rule may declare up to
64 bindings; each statement is limited to 4096 bytes.

## Preserve discovery and revision boundaries

Every version 3 rule must contain `obligations`, even when it is empty.
An empty list produces `missing-formal-obligations`; independent model
checks and submission can continue while the requirement remains unproved.
Missing bindings do not become waivers. Versions 1 and 2 retain their
advisory traceability behavior.

Check and submit validate the complete version 3 manifest before running
checks or starting review. An invalid unselected rule cannot be hidden by
`--only`. Editing a committed version 3 manifest locally to version 1 or 2
does not bypass validation.

When the intended proposition changes, review the requirement, the full
statement and the check configuration together, then commit a new revision.
Do not reuse an observation for a weaker statement under the same theorem
name.

## Interpret the result

A matching binding establishes that the requirement declaration names the
configured formal target. The owning Lean checker separately compares the
printed proposition when it runs. This does not prove that the natural-language
rule means the same thing, that the original Rust implements it, or that
Atlas approved it. It grants no separate approval or publication authority.

Read the [declared target scope](../reference/check-targets.md), retain
[domain decisions](record-domain-decisions.md), and inspect
[remaining work](plan-verification-work.md) alongside the binding.
