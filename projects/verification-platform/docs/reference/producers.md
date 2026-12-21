# Existing verification producers

[Documentation](../README.md) · [Run focused examples](../how-to/first-check.md)

Use `python3 projects/verification-platform/catalog.py show ID` from the repository root. The [catalog](../../catalog.json) describes checks in your checkout. The [CLI](../../catalog.py) derives the supported scopes, entrypoints and commands from a reviewed inventory. A tool filter includes mixed suites that also exercise other methods.

| ID | Best question to ask | Inputs and limits |
| --- | --- | --- |
| `tla-check` | Does refreshing the original position admit a duplicate? | [TLC launcher](../../../../.config/mise/tasks/tla/check) with the guarded and mutated journal configurations. Docker, pinned Java image and checked TLC jar. Bounded protocol evidence. |
| `decider-store` | Can a reader decide from a different history than the position it guards? | [Store suite](../../../decider-store-contract/README.md) combines abstract Lean laws, TLC store and recovery configurations, Rust adapters and trace conformance. Includes a control omitting a winning suffix. |
| `scheduler-journal` | What if a wakeup loses a commit reply and restarts? | [Journal suite](../../../decider-store-contract/JOURNAL.md) checks preparation, the original request, confirmation, crash witnesses and selected live storage behavior. No cluster failover guarantee. |
| `journal-source-proof` | How is a recovery argument tied to the Rust caller? | [Journal extraction](../../../scheduler-journal-proof/README.md) checks supported compiler projections. Keep `FinderSound` and `BackendReceiptValid` explicit. Journal selection and arbitrary backend behavior remain outside the theorem. |
| `scheduler-proof` | Does a removed schedule reject resume for every finite suffix? | [Source proof](../../../scheduler-proof/README.md) checks projected lifecycle, completion and selected wire behavior. The Rust compiler, Charon and projection are trusted. Storage and dispatch require separate evidence. |
| `durable-nats-lean` | What do the settlement, clock and lease transitions imply? | [Lifecycle proof](../../../durable-nats/lean/README.md) checks hand-translated transitions, inventoried source hashes, axioms and mutation witnesses. Equivalence to the Rust implementation remains open. |
| `durable-nats-tlc` | Can a delayed wake, stale read or repeated delivery break a modeled rule? | [Dedicated task](../../../../.config/mise/tasks/check/durable-nats-tlc) checks bounded protocols, required violations, witnesses and a specific trace against a Rust test. Preserve the named checks beyond the generic TLC launcher. |
| `hydro` | Can another client's commands violate a scheduler rule? | [Local experiment](../../../hydro-verification/README.md) explores finite orderings in an isolated Rust project. Actual Decider calls run in the host assertion closure. Each decision and fold is serialized. |
| `proof-orders` | Can competing requests overspend a proof budget or let an expired lease submit work? | [Local Hydro and Rust check](../../../hydro-verification/README.md#check-proof-funding-and-lease-races) pairs six funding orders with six expiry orders and replays every accepted event. It runs without JetStream and produces no Scheduler receipt. |

## CLI behavior

- `list` prints commands and scopes. `--tool tla`, `--tool lean` and `--tool hydro` select by method.
- `show ID` adds prerequisites, limits, controls, guide, launcher and source paths. `list --json` returns an array. `show ID --json` returns an object. The `local_only` flag identifies the explicit Hydro restriction. A false value grants no CI approval.
- `check` validates the known IDs, scope sets, references, executable launchers and the focused journal pair's expected declarations. It does not check installed tool versions or run any producer.
- Exit 0 means the requested catalog operation succeeded. Exit 1 reports invalid catalog data. Exit 2 reports incorrect usage.

## How to extend each method

### TLA+ and TLC

Start from a small [protocol and configuration](../../../../tlaworkspace/README.md). Name the actors, state, initial condition, actions, invariants and any fairness assumptions. Model a lost reply separately from a rejected write. Give each config an expected result and an explicit root module when several share a directory. Pair the intended behavior with a mutation or a reachability witness. Pass untracked files explicitly during development. The default [configuration list](../../../../.config/mise/tasks/tla/configs) includes tracked files only.

Keep the invariant name, bounds, constants and the full counterexample when available. The generic launcher reports a summary. A future importer requiring the original trace will need a producer change. A missing trace cannot be reconstructed from a state count.

### Lean

Choose the subject before writing a theorem. A law about [abstract histories](../../../decider-store-contract/StoreLaws.lean), a [hand translation](../../../durable-nats/lean/Lease.lean) and a [compiler-derived projection](../../../scheduler-proof/Properties.lean) need different correspondence evidence. Use the owner's toolchain and axiom policy. Include a named negative control and a positive case that rules out vacuous success.

For the scheduler proof projects, run the normal gate to extract sources and generate evidence. The documented `--check` mode checks existing evidence for freshness. Keep the generated definitions, theorem inventory, tool identities and results of controls together. Preserve the [journal CI check](../../../../.config/mise/tasks/github/workflows/ci-journal-source-proof/check) independently of local selection.

### Hydro

Start from the [decision scenarios](../../../hydro-verification/tests/decisions.rs). Define ordered commands per client, the initial state, an independently observable property and the typed outcomes to check. Include at least one accepted operation as well as the relevant rejection. Record the selected scenario and actual exhaustive input count. A change in scenario bounds needs review even if the new test passes.

Use the [local launcher](../../../hydro-verification/.config/mise/lib/verify) through mise or its explicit manual Bazel target. Preserve the isolated toolchain and refusal under `CI` or `GITHUB_ACTIONS`. The harness tests neither worker crashes nor JetStream delivery. The [owner guide](../../../../docs/how-to/verify-scheduler-with-hydro.md) describes how to extend it.
