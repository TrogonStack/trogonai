# Collect and recheck local evidence

Use the [evidence runner](../../evidence.py) from the repository root to retain a producer's output and the exact inputs checked by its adapter. The [producer reference](../reference/producers.md) lists prerequisites and exclusions. Keep the local evidence store private. Logs can include host paths and tool diagnostics.

## Inspect a retained run

Use a private directory on a local filesystem with hard links, directory locks and file synchronization. A run stages each object before linking it under its digest. The receipt becomes visible after the runner reads back the inputs, outputs and artifacts and rechecks the working files. If another run of that producer has already published, the delayed writer must start a fresh run.

```sh
STORE=.trogonai/verification/evidence
python3 -B projects/verification-platform/evidence.py --store "$STORE" run journal-lean
python3 -B projects/verification-platform/evidence.py --store "$STORE" inspect "$RECEIPT"
python3 -B projects/verification-platform/diagnostics.py --store "$STORE" --json
```

Set `RECEIPT` to the digest printed by the run. Keep the entire store, including `inputs/`. Version 2 retains each directly tracked input under its SHA-256. Missing or changed bytes invalidate the receipt. Inspection requires the original canonical JSON bytes and complete receipt fields. Reformatting a receipt, adding an approval or changing its merge reference cannot create a new valid decision. Older receipts can describe a historical run when their program definition still matches. A change to the runner requires a fresh check.

[Diagnostics](diagnostics.md) rebuilds the view from stored receipts without launching a checker. An interruption can leave unreferenced objects. Those objects grant no approval. A local receipt covers the recorded inputs and controls. Release decisions stay in the project journal.

## Check a store implementation

```sh
python3 projects/verification-platform/evidence.py preflight
python3 projects/verification-platform/evidence.py run decider-store --timeout 1800
```

The runner invokes the [store suite](../../../../.config/mise/tasks/verification/decider-store). The suite exercises the real JetStream adapter through testcontainers. It checks abstract Lean laws, bounded TLC models and Rust test cases separately. The runner checks the named inventory, retains the observed winning batch and preserves a second trace with just the replay suffix removed.

Save the printed `receipt` digest as `RECEIPT`. The default store is `.trogonai/verification/evidence`. To use another private directory, pass the same `--store PATH` before each subcommand.

```sh
python3 projects/verification-platform/evidence.py inspect "$RECEIPT"
python3 projects/verification-platform/evidence.py recheck-store "$RECEIPT"
```

Inspection checks object digests, the export manifest, the observations and the exact negative control. It reads the checkout and the retained files without launching any producer. Look at `changed` for direct input drift. Missing data or a changed conformance model blocks the check. The `artifacts` map identifies the retained files by digest, including `jetstream.json`, `omitted.json`, the model, configuration and diagnostics.

The recheck runs the repository's pinned `everystate` against both retained traces using the matching local model and configuration. Require exit 0 for the complete trace and exit 20 at the final observation for the omitted suffix. This reproduces conformance after the original temporary directory is gone. It does not repeat the broker race, simulate a partition or verify the Scheduler's stale resume behavior.

To export directly from the owner suite, set `TROGONAI_DECIDER_STORE_EXPORT` to a new directory under a private, existing parent. The suite refuses an existing destination. An interrupted export without a complete `manifest.json` is unusable. Running the suite without this variable leaves its regular cleanup unchanged.

## Race a resume against removal

Start Docker. From the repository root, run the native integration test with the pinned Rust toolchain.

```sh
(cd rsworkspace && mise exec -- cargo test --locked -p trogon-verification --test scheduler_resume)
```

The [test](../../../../rsworkspace/crates/verification/trogon-verification/tests/scheduler_resume.rs) first accepts a valid resume. It then pauses the schedule and holds a second resume after the decision. Removal must win the append. The held write must conflict at the original position. A new reader must recover the deletion and return the same history after refusing another resume.

The comparison also checks that omitting the removal event breaks recovery even when the final position looks current. Record the tested Git commit with the result. The test covers a local JetStream instance. Cluster failure and effects already dispatched to workers remain outside this check.

## Check the complete Scheduler orderings

Run `python3 -B projects/verification-platform/evidence.py run hydro --timeout 1800` locally. The runner compares Hydro’s exhaustive input counts with all three [Scheduler cases](../../../hydro-verification/tests/decisions.rs).

| Scenario | Commands per client | Required orderings |
| --- | --- | --- |
| Removal | 4 and 4 | 70 |
| Duplicate creation | 3 and 3 | 20 |
| Missing schedule | 2 and 3 | 10 |

Each ordering preserves both clients’ command order. The count distinguishes which client sent a command even if both clients supplied identical commands. The runner executes one scenario at a time to keep each test name, exhaustive input count and execution count together. A filtered run, missing case or count assigned to the wrong scenario fails the check. The evidence retains the flow, build script, Rust toolchain pin, Scheduler domain and command sources. Use the separate [JetStream test](#race-a-resume-against-removal) for contention at append time.

## Check a Scheduler journal

```sh
python3 projects/verification-platform/evidence.py run scheduler-journal --timeout 1800
```

Review `lean_model`, `tlc_model`, `counts` and `rust_tests` in the observation. A forged confirmation should violate `ConfirmedExact` in the designated control. That counterexample concerns the deliberately broken protocol. Recovery witnesses and the guarded model have their own recorded expectations.

## Inspect a compiler-derived proof

Follow the [Scheduler proof setup](../../../scheduler-proof/SETUP.md) and run the appropriate source producer to create its local proof artifacts. Only run a new extraction when you intend to replace the previous producer receipt.

```sh
mise run verification:scheduler-proof
mise run verification:journal-source-proof
```

Import existing results with the matching commands below. Each invokes the owner's `--check` validation, which checks the current source, tool and generated artifact identities. It leaves existing proof artifacts in place.

```sh
python3 projects/verification-platform/evidence.py run scheduler-proof
python3 projects/verification-platform/evidence.py run journal-source-proof
```

An `owner-freshness-only` observation preserves the owner receipt, theorem and control inventories, generated file digests, assumptions and tool digests. It records a freshness check at collection time. Inspection alone cannot establish that the toolchain or transitive dependencies still match. Repeat the owner validation after a change. Keep the producer's generated files for another freshness check or a manual audit.

All collected receipts remain advisory. Independent verification and review are separate decisions.
