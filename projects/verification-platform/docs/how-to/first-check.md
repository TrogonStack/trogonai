# Find and run a focused check

[Documentation](../README.md) · [Producer reference](../reference/producers.md)

Start in the repository root. Pick the question that matches the change. These examples cover different questions and can run independently. A narrow check provides early feedback. Follow the owning project's full checks before relying on the change.

## Can a retry commit the same request twice?

```sh
python3 projects/verification-platform/catalog.py show tla-check
mise run --skip-tools tla:check tlaworkspace/decider-journal/Guarded.cfg tlaworkspace/decider-journal/RefreshGuard.cfg
```

Docker must be available. The launcher obtains pinned TLC tooling. Look for a pass on `Guarded` and a violation of `AtMostOnce` on `RefreshGuard`. Read the [model](../../../../tlaworkspace/decider-journal/JournalRecovery.tla) with the [control configuration](../../../../tlaworkspace/decider-journal/RefreshGuard.cfg). The control changes the guard used for recovery. If both configurations pass, the expected contrast is missing. Run the [journal suite](../../../decider-store-contract/JOURNAL.md) for the remaining protocol, Lean and Rust checks.

## Which Lean result can a caller use?

```sh
python3 projects/verification-platform/catalog.py show decider-store
mise exec github:leanprover/lean4@4.35.0-rc4 -- lean -DwarningAsError=true projects/decider-store-contract/StoreLaws.lean
```

Find `DeciderStore.immutableGuardAtMostOnce` in the axiom report. Read the [theorem and its definitions](../../../decider-store-contract/StoreLaws.lean). The proof uses the original guard. An application that refreshes it must supply a different argument. The focused invocation checks a file. The [owner's full task](../../../decider-store-contract/README.md) also checks the exact inventory, models, adapters and traces.

For Rust-linked scheduler claims inspect `catalog.py show scheduler-proof` from the project directory using Python. Follow the [tool setup](../../../scheduler-proof/SETUP.md) and run the full source proof before using its freshness check.

## Does removal remain terminal across client orderings?

```sh
python3 projects/verification-platform/catalog.py show hydro
mise run --skip-tools verification:hydro removal_stays_terminal_across_client_interleavings
```

Run locally. The nested project selects its own pinned compiler. The first run compiles generated simulation libraries. Check for the named passing test and a positive exhaustive input count. A zero-test filter is inconclusive even when Cargo exits successfully. To check all current scenarios, omit the test name.

The harness calls the production Deciders but serializes each decision and fold. Keep the separate [Hydro coverage limits](../../../../docs/how-to/verify-scheduler-with-hydro.md) with any result. A stale append needs an adapter or protocol check.

## Reproduction record

On 16 December 2026, with producer sources at `52499916aae203d80fc5281db937e37be3625277`, the focused journal model explored 41,264 distinct states under the guarded configuration. TLC found the expected `AtMostOnce` violation on the mutation. Lean reported no axioms for `immutableGuardAtMostOnce`. Hydro reported 70 removal executions, 20 duplicate-creation executions and 10 missing-schedule executions in the full local suite. Treat these as observations for that revision. State counts can vary with exploration order. No speed improvement or complete application proof follows from this run.
