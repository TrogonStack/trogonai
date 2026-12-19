# Connect Atlas, Board and Harness to a Scheduler review

Use this local run to follow a delayed Resume from a signed Atlas model to a Board task, a Harness edit and executable Scheduler regressions. The [reviewed release workflow](workflow.md) imports the resulting observations and applies separate proof, review and deployment gates.

Use a trusted checkout and a private workstation. The adapter starts a dedicated loopback JetStream server with its own store. Anyone with access to that loopback port can reach the broker. Atlas, Board and the scripted Harness provider use fresh process credentials. The adapter accepts no external endpoints. It needs no model account.

## Build the owners

Start at the TrogonAI repository root. Set `ATLAS_CHECKOUT` to a local checkout of [Atlas](https://github.com/TrogonStack/atlas). Install the tools selected by both repositories, including a Rust toolchain with the `wasm32-unknown-unknown` target, Python 3.11 or later, NATS Server and OpenSSL 3 or later with Ed25519 support. Use the same OpenSSL installation on the release operator's path.

```sh
(cd "$ATLAS_CHECKOUT/rsworkspace" && mise exec -- cargo build --locked \
  -p trogon-atlas-cli -p trogon-atlas-server)
(cd rsworkspace && mise exec -- cargo build --locked \
  -p board-demo --bin board-dev -p trogonai-harness-cli --bin trogonai-agent)
mise run --skip-tools harness:file-tool-components
mise run --skip-tools harness:component-contract-checker
(cd rsworkspace && mise exec -- cargo test --locked -p trogon-scheduler-domain \
  --lib resume_schedule::tests)
```

The final command warms the Cargo cache. The adapter tests a disposable copy with `--offline --locked`. Commit or select the intended Scheduler implementation and regression tests before starting. The adapter checks both files against the recorded Git revision.

## Inspect the rule before work starts

Choose the same project slug as the release workflow. Reserve the `rehearsal-` prefix for simulated review grants. Use a new directory for a new run and retain it through review.

```sh
umask 077
PROJECT=scheduler-local
PRODUCTS="$PWD/.trogonai/verification/products/$PROJECT"
ADAPTER=projects/verification-platform/integrations/products.py

mise exec -- python3 -B "$ADAPTER" design --project "$PROJECT" \
  --state "$PRODUCTS" --atlas "$ATLAS_CHECKOUT"
mise exec -- python3 -B "$ADAPTER" inspect --state "$PRODUCTS" --until design
```

The adapter applies the [Scheduler model](../../integrations/design.py) to a fresh Atlas writer. The signed baseline must cover the model and strategic checks and have no blocking findings. Inspect `atlas.json` in the private directory. The `removed` scenario must refuse Resume with `SCHEDULE_DELETED`. The `paused` scenario must emit `schedule.resumed`. Inspect the validation issues as well. Record the reported `design_ref` independently for comparison after implementation.

Pass `--products "$PRODUCTS"` to the workflow and stop for the design decisions. A partial read returns `complete: false`. The adapter itself cannot authorize work. Only proceed with the implementation after the design reviewer approves it.

## Open work and check the candidate

```sh
mise exec -- python3 -B "$ADAPTER" issue --project "$PROJECT" --state "$PRODUCTS"
mise exec -- python3 -B "$ADAPTER" run --project "$PROJECT" --state "$PRODUCTS"
mise exec -- python3 -B "$ADAPTER" inspect --state "$PRODUCTS"
```

The issue step is optional when collecting all remaining observations together. The adapter sends the scoped brief to [Board's local gateway](../../../../docs/how-to/board/run-for-development.md), queues the issue on its own thread and checks the worker's lease before launching Harness. Board accepts the candidate digest manifest and completes the task together with `CompleteWithReply`. The adapter reads the completed thread back. The local gateway lacks a directory of separate assignees, so this run exercises the native issue queue. The production path with a separately assigned task and linked issue artifacts remains unqualified.

The [Harness contract](../../integrations/candidate.py) protects a reference copy of the checked-in Resume Decider. A scripted provider directs the real Harness file tool to restore that source in a disposable workspace changed by the Scheduler proof's `acceptDeleted` mutation. The adapter compares the resulting bytes and runs the same Rust tests on both versions. The mutation must fail the deletion and replay cases while allowing a valid resume. Every restored test must pass. A build error, skipped oracle or timeout cannot establish the regression.

Compare the original design digest with the final `design_ref`. Inspect `change.patch`, `controls.json` and the observed Board completion. Resume the release workflow with the same `--products "$PRODUCTS"`. The workflow compares `resume_digest` to the independent Scheduler proof. The local key, controlled patch, static development identity and operator-owned receipt files establish a local exercise. They provide no independent production issuer, code authorship or build provenance.

## Resume or diagnose a run

Repeat the same command against the same private directory. Completed stages retain their references. A completed run only inspects receipts. Keep the JetStream store for pending operations. Use a fresh directory and project if a lease expires, the original source changes, or an attempt's outcome is uncertain. Preserve the original data for review.

Inspection checks each recorded file digest, the Atlas signature, task identity and epoch, the completed reply, the source bytes and the expected test outcomes. It does not launch product services or rerun tests. A holder able to replace the entire private directory can replace the locally trusted public key. Preserve reviewed digests outside that directory.

Run the opt-in round trip against new local services to test staging, restarts, idempotency and tamper detection.

```sh
VERIFY_LOCAL_PRODUCTS=1 ATLAS_CHECKOUT="$ATLAS_CHECKOUT" \
  mise run --skip-tools check:verification-platform
```
