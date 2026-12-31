# Replay the verification controls

[Producer prerequisites](../reference/producers.md) · [Control manifest](../../control-fixtures.json)

Run from a trusted repository checkout. To check the reviewed inventory and
Lean input digests without starting a producer, run

```sh
mise exec -- python3 -B projects/verification-platform/control_fixtures.py
```

For a live replay, use a local machine with Docker, the pinned Lean toolchain
and the [Hydro prerequisites](../../../hydro-verification/README.md). The Git
history must contain the manifest's `producer_revision`. Use the checkout
containing the controls and matching producer sources. A shallow clone may
need additional history. Tracked producer inputs in both `HEAD` and the
working tree must match the recorded revision. Unrelated changes are allowed.
The runner refuses replay in CI.

```sh
mise exec -- python3 -B projects/verification-platform/control_fixtures.py --replay
```

A successful replay means each producer returned the expected status and
observation. The runner checks fixed commands and retains only the reviewed
output fragments in the manifest. It prints interpretations and discards raw
logs, temporary paths, timings and variable counterexample search counts.

- The TLC launcher checks the guarded journal and identifies `AtMostOnce` on
  the refresh mutation. The mismatch case changes only the expected property
  in a temporary copy. The launcher must report both names and exit with 1.
- Lean checks an absent declaration and an unrelated type error separately.
  The interruption case waits for the Lean program's startup marker before
  sending SIGINT to its own process group. Exit `-2` records the signal.
- The Hydro launcher passes an exact filter that selects no scenarios.
  Libtest exits successfully even though the run is inconclusive. A complete
  report must show zero tests before the summary with a positive filtered count.

Treat missing tools, incomplete output and source drift as replay failures.
These controls provide examples for interpreting results. A replay produces
no proof receipt or release approval.
