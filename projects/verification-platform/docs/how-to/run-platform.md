# Run the verification platform locally

Start at the repository root with the repository toolchain, Docker and its local socket available. The test suite starts its own NATS servers. It needs no access to a shared account.

[Start a signed release](workflow.md) to use the [dashboard](dashboard.md) with [local product adapters](connect-products.md), an independently [signed build](build-candidate.md) and [scheduled reports](report-live.md). The tests below can also run independently with fixture observations.

## Follow a Scheduler release

```sh
mise run --skip-tools check:verification-platform
mise run --skip-tools artifacts:wasm-components
(
  cd rsworkspace
  mise exec -- cargo test --locked -p trogon-verification --features scheduler-target
)
```

The first command checks discovery and evidence collection with fixtures. The second builds `rsworkspace/dist/decider/schedules.wasm`. The last runs the [Rust suite](../../../../rsworkspace/crates/verification/trogon-verification/tests). Run it with `--test journey` to repeat just the two release scenarios.

Follow the [release test](../../../../rsworkspace/crates/verification/trogon-verification/tests/journey.rs) alongside the [Scheduler example](../tutorial/scheduler-release.md).

1. A reviewer admits a claim with a budget. A work scan reserves the cost and offers a task. A contributor takes it and hands in a package. A verifier records a separate result. Acceptance and publication require explicit decisions.
2. The example checks the design before implementation, the integrated source after review and the artifact before release. The journal records each decision with its receipt and any resulting work.
3. The [local target](../../../../rsworkspace/crates/verification/trogon-verification/tests/support/local.rs) installs the approved component, runs Wasmtime conformance checks, probes the installation and routes only the authorized generation. The test compares the routed bytes with the built component and repeats each delivery to exercise recovery.
4. Replay reconstructs `DeploymentCompleted` without issuing another operation. A credible finding then blocks current use of the affected proof. The second scenario withdraws evidence earlier. The original approval receipt remains readable and deployment is denied.

The broker, Object Store, Wasmtime checks and local routing are real. The test supplies identities, proof observations, Atlas input, Board and Harness responses and external provider observations. It does not launch a hosted Scheduler or send production traffic. [Run the owner checks separately](evidence.md) to obtain real producer evidence. Their local receipts are advisory.

## Check recovery of proof submissions

Start Docker and run the focused test from the repository root.

```sh
(cd rsworkspace && mise exec -- cargo test --locked -p trogon-verification --features scheduler-target --test proof_recovery)
```

The [writer tests](../../../../rsworkspace/crates/verification/trogon-verification/tests/proof_recovery/submissions_tests.rs) drop a reply after submitting an evidence reference. After the writer restarts, retrying the original command must recover the original receipt. A changed reference or invalid generation cannot take its place. The tests also exercise a renewed lease, late timer, preserved handoff notes, an expired verifier grant, replacement work and contradictory independent verdicts.

Each test uses bound writer grants on local JetStream. The broker stays up while writers restart. These cases do not establish broker failover, independent account permissions or recovery of a partially transmitted object.

## Register a project over NATS

Use a **disposable, isolated JetStream account** with support for a wildcard expected-last-subject-sequence check. Configure each terminal through [the NATS client settings](../../../../rsworkspace/crates/platform/trogon-nats/src/settings.rs), including `NATS_URL`, `NATS_CREDS` and the appropriate TLS trust settings. Keep credentials outside the repository. Run the following examples from `rsworkspace`. Define this helper in each terminal.

```sh
verification() {
  mise exec -- cargo run --locked -q -p trogon-verification --features scheduler-target -- --project demo "$@"
}
```

1. As the account operator, run `verification init` once. This provisions account storage and checks the broker guard. It does not create a business project. Keep the returned `incarnation` string intact, including spaces. Set `INCARNATION` to that value in each operator or writer shell. The default is one replica. For an isolated three-node cluster, pass `--replicas 3` before each operator and writer subcommand.
2. Grant one client identity permission to publish to **only** `trogonai.verification.v1.command.demo.manage` and receive its own replies. Deny direct journal, object, administration and other grant access. Give the trusted writer the matching subscription, reply and storage permissions, including the isolated guard probe. The broker ACL is the identity boundary. Never share this grant between actors or start replicas with different bindings.
3. In the writer terminal, bind that subject to the actor `maintainer` and the role `owner`. Leave it running.

```sh
verification --incarnation "$INCARNATION" serve manage maintainer owner
```

In the client terminal submit [the registration command](../../examples/register.json) twice.

```sh
verification submit manage ../projects/verification-platform/examples/register.json
verification submit manage ../projects/verification-platform/examples/register.json
```

Both calls should return the same `ProjectRegistered` receipt, including its project position and broker sequence. The CLI converts diagnostic JSON into a [typed command](../../../../proto/trogonai/verification/v1alpha1/journal.proto). The server supplies the principal. Use a new command ID for changed intent. After a timeout, retry the unchanged command under the original grant. A refusal receipt is a final decision and causes the CLI to exit unsuccessfully.

In the operator terminal, inspect the result and run a bounded work scan.

```sh
verification --incarnation "$INCARNATION" inspect
verification --incarnation "$INCARNATION" process --limit 32
```

A new project has position one and no outstanding proof work. Inspection folds the retained history without issuing commands. Processing can commit work from current state. Repeat the scan as needed. This is a manual processor.

## Disable direct reads on existing streams

The previous provisioning code enabled direct reads on `OBJ_VERIFICATION_EVIDENCE`, even with one replica. A replica can serve older metadata while it catches up. The verifier now requires both `allow_direct` and `mirror_direct` to be off on the evidence stream and `VERIFICATION_JOURNAL`. New accounts already use these settings.

1. Stop verification writers and clients. Confirm the NATS CLI context points to the enrolled account. For a local repository session, stop the launcher and use a single loopback broker with the original session’s `data` directory. Never start two brokers on the same directory.
1. Inspect each stream with `nats stream info "$STREAM" --json`, setting `STREAM` to its name. Match the journal creation time to the saved incarnation. Record both streams’ creation times, last sequences and message counts. Stop if storage is missing or the identity differs. Keep the original journal, bucket and incarnation.
1. For each stream with either flag enabled, preview the edit. The CLI can exit with status 1 when it displays differences.

   ```sh
   nats stream edit "$STREAM" --no-allow-direct --no-allow-mirror-direct --dry-run
   ```

1. Check that only the direct read settings would change. Repeat the command without `--dry-run` and confirm the edit. Recheck both flags and the recorded stream values. Give trusted readers access to `$JS.API.STREAM.MSG.GET.OBJ_VERIFICATION_EVIDENCE` for metadata reads.
1. If needed, [upgrade the guard probe](#upgrade-a-memory-backed-guard-probe). Run `verification --incarnation "$INCARNATION" inspect` with the original project and replica count. Check the project history and read back a known evidence object if the bucket contains any. Confirm its digest against the journal before restarting writers. Stop any temporary local broker before restarting the launcher.

## Upgrade a memory-backed guard probe

The verifier uses `VERIFICATION_GUARD` to check that JetStream rejects stale writes across subjects. A memory-backed stream can lose its definition on broker restart. New accounts use file storage with a 60-second message lifetime.

If an existing account still uses memory storage for this probe, have the storage operator perform the upgrade. Leave `VERIFICATION_JOURNAL`, the `VERIFICATION_EVIDENCE` bucket and the recorded incarnation intact. Never run `init` to recover missing storage.

1. Stop verification clients and writers for the account. Check the journal creation time against the enrolled incarnation and record the last sequence of `VERIFICATION_JOURNAL`. Stop if the identity differs or evidence storage is missing.
1. Inspect `VERIFICATION_GUARD`. Confirm that its only subject is `trogonai.verification.v1.probe.*.*.*`, its storage is memory and it has no consumers, sources, mirror, transforms or republishing rules. Wait for the probe messages to expire and confirm the stream is empty. If anything differs, investigate before making changes.
1. Replace only this empty probe with a file-backed stream of the same name and subject. Match the journal replica count. Use limits retention, a 60-second maximum age, 10,000 messages, 4 MiB, discard new and publish acknowledgements. The [probe configuration](../../../../rsworkspace/crates/verification/trogon-verification/src/jetstream/guard.rs) defines these settings.
1. Run `verification --incarnation "$INCARNATION" inspect` with the original project and replica count. This runs the cross-subject probe on reconnect. Check the project history in the output. Compare the journal’s last sequence in JetStream with the value you recorded before restarting writers. The project’s `head` can be lower if another project wrote the last record.

## Attach evidence and deliver work

Stage a private file of up to 64 MiB with `verification --incarnation "$INCARNATION" stage "$FILE"`. The operator verifies the readback. Include the returned generation, digest and length together as one entry in the command's `pins` array. Use the digest as `SubmitWork.artifact` or the verifier's `RecordSupport.receipt` or `RecordRefutation.receipt`. Staging alone does not accept a claim. The [proof commands](../../../../proto/trogonai/verification/v1alpha1/proof.proto) and [worked submission](../tutorial/verification-task.md) describe the remaining inputs and reviewer roles.

For a project with approved runtime work, select an existing operation ID from `inspect` and use a private existing directory for `TARGET_ROOT`. Keep that directory across retries. A newly registered project cannot run this command until the release has authorized an installation.

```sh
verification --incarnation "$INCARNATION" target "$TARGET_ROOT" "$OPERATION" --component dist/decider/schedules.wasm
```

Omit `--component` for probe, route, containment or readback of a prior operation. A missing receipt after an uncertain call blocks automatic redelivery. Resolve the prior attempt before authorizing a retry. Delivery settlement alone cannot advance the deployment. Submit the corresponding independent observations from the [deployment contract](../reference/event-model/delivery.md).

To exercise the separate one-replica report ledger with synthetic deliveries, use fresh occurrence keys in a disposable account with provisioning rights.

```sh
verification report-fixture wasmcloud weekly 1
verification report-fixture kubernetes weekly 2
```

These commands record simulated provider lifecycles. They do not allocate a lease or contact either provider. Review [production acceptance cases](../reference/event-model/validation.md) before considering any live integration.
