# Harness fidelity cases

Independent, source-derived scenario inventory for FreeHand headless and default Pi print mode.

This directory is the contract for TODO-001 and TODO-002. Comparator and recorder workers consume it. Expectations come from the pinned sources, not from TrogonAI prompt builders, tool constructors, constants or serializers.

## Evidence

- `expectation_kind` is `source_derived`.
- `runtime_evidence` stays `unmeasured` in this source inventory. Keep
  [paired observations](../live/results.md) separate so a candidate run
  cannot redefine the expectations it is compared against.
- Exact prompt bytes stay a separate wording comparison. Cases record structure, placement, required fields and effects.

## Layout

- `inventory.json` for cases, finding map, pins and evidence policy
- `findings.json` for every audited finding from the FreeHand and Pi gap notes
- `scope.json` for explicit scope decisions for findings that are not baseline cases
- `schema/` for inventory and run-record schemas
- `fixtures/<id>/` for run record, digest and synthetic `tree/`
- `validate.py` for unique IDs, coverage and fixture integrity
- `tests/` for case validation tests

Validate with:

```sh
python3 experiments/harness-fidelity/cases/validate.py
python3 -m unittest discover -s experiments/harness-fidelity/cases/tests
```

Repeating a case restores the same initial workspace and home from `tree/` and checks the published digest.

## Synthetic replies

The recorder accepts a fixture's `run.json` directly. Each nonempty
`reply_script` exercises a synthetic exchange for that example. An empty
array marks a specialized driver. The recorder refuses to replay empty
scripts. The scripts do not implement every variant in a case.

Every run record carries a `driver` block. Restore the tree, then apply
trust, model, frozen time, host limits, cwd and home exactly as recorded.
Specialized drivers list the executable steps and the recorder limit that
kept the reply script empty. Runtime evidence stays `unmeasured`.

For an isolated FreeHand run, map `FREEHAND_HOME` to the fixture home.
Use a disposable repository for cases that require Git root discovery.
The snapshot digest covers file paths and bytes before any setup.

`publish.py` regenerates the inventory, scoring projection and fixture
trees. Use a clean checkout with no local data under `fixtures/`. Validate
the generated files and review the diff before adopting a new baseline.
