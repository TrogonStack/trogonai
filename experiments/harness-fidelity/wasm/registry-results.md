# Persistent WASM agents and production plan admission

This report describes the original closed-component measurement. The
[current hosted proof](extended-results.md) adds signed requests, policy
checks and streamed history. Configured commands now require signers.

An agent registered in JetStream ran by public identity alone from a
separate process. When the agent changed, a new session used the new
revision. The original session resumed with its original settings and
performed no second edit.

[Run the proof](README.md#register-an-agent-in-jetstream) with Docker
and the repository tools. The proof uses a disposable file-backed
JetStream server. The configured registry commands use separate
operator-supplied streams and survive driver exit.

## What changed

The [guest](src/plan.rs) now calls the
[production plan decoder and source checks](../../../rsworkspace/crates/session/trogon-session-plan/src/source.rs)
compiled without the native transport feature. It verifies the original
configuration bytes, immutable revision, project, session, checkout,
implementation and runtime contracts. Its interpreter validates the
settings and derives the effective configuration. The guest checks the
filesystem contract and working directory. Each restart must also match
the exact plan in the checkpoint.

The [registry](src/registry.rs) derives the public JWK from an Ed25519
`did:key` and folds protected Agent events with the
[production registry state machine](../../../rsworkspace/crates/session/trogon-session-plan/src/registry.rs).
It uses the active revision for a new session. A continuation can select
an earlier revision only with the matching checkpoint and receipt. Inline
registrations cannot claim a persistent identity.

The [storage adapter](../../../rsworkspace/crates/session/trogon-session-plan/src/revision_owner/storage.rs)
stores immutable configuration bytes before publishing a revision. The
write checks the stream and last position of that agent's subject. A
losing writer may leave an unreferenced configuration. It cannot replace
the winner's revision. The stream position and revision number are
independent.

## Observations

The [registration driver](registry.py) held the linked component, identity,
workspace, script and grants fixed. It changed only the command setting
between revisions. The ordered activation required a new revision and
proposal ID. This is a lifecycle test. The separate [command control](prove.py)
checks both execution orders.

| Operation | Observation |
| --- | --- |
| Provision the [external agent](hybrid.json) | Revision 1 offered Pi file tools and FreeHand Bash. Bash required `command` and `description`. The edit changed one file. |
| Activate Pi command presentation | Revision 2 kept the file tools. Bash required only `command`. The new session produced the same edit. |
| Resume both sessions | Each reported its original plan, revision and settings. Both resumed without a mutation grant and made no file changes. |
| Attempt an invalid transition | An absent agent, a reused revision, a gap, a missing proposal and a reused proposal all failed. |
| Attempt a substituted launch | A stale revision for new work, the wrong configuration and a switched plan on restart all failed before a tool effect. |
| Race two activations | One writer won. A fresh production reader recovered both the original revision and the winner with the correct configuration bytes. |

Two independent disposable registry runs produced identical event and
plan digests. A separate check used the configured CLI against a local
test server. The registering process exited. A new process and NATS
connection loaded the agent without the input JSON and passed the edit
and restart. A duplicate registration left one event in history.

## Boundaries

All candidate configuration decisions, plan admission, agent work and
checkpoint checks ran inside the linked WASM component. Its only export
was `run` and it had no imports. The trusted driver transported inputs
and checked the component digest. The native adapter handled JetStream
I/O and enforced storage integrity. No native agent executed.

This checks the unmanaged registered extension profile in the
`harness-fidelity` project. The operator holds the storage capability
and must authorize the caller, placement, identity and proposal. A public
key or proposal ID alone cannot prove possession or approval. History is
read at each launch. This path does not hold a distributed policy lease
during a turn or provide the Broker's authenticated Ready workflow.

The configured command runs the controlled edit workload. The frozen
protocol inventory uses isolated registrations and the same admission
code. It does not create a JetStream agent for every fixture. Session
checkpoints still travel through the trusted driver. Only agent history
and configuration artifacts are persisted here. The CLI passes the
history to Wasmtime in a bounded invocation, so large histories may hit
the OS argument limit before the storage limit. No production cluster
or live model was used.

## Evidence and controls

The production crate tests exercise registered admission with and
without the native transport feature. They check duplicated fields,
incorrect original bytes, wrong checkout, revision and project, changed
effective settings and unsupported capabilities. Separate WASM probes
refused an archived agent, a changed parent project, mismatched public
identity, duplicate provisioning and an inline claim to a registry ID.

The registration proof ran on 2026-12-19 from 10:10:12 to 10:10:55 UTC.
It used Wasmtime 46.0.1 with an 8 MiB stack, compiler caching and
800 million fuel units per invocation. The storage test used a single
disposable NATS 2.14.2 server with one replica. The native
[storage tests](../../../rsworkspace/crates/session/trogon-session-plan/tests/registration_storage.rs)
also covered an unrelated write between revisions and simultaneous
activation attempts.

During an earlier run Bazel refreshed the workspace lockfile. The
measurement guard detected the source fingerprint change. We kept the
diagnostic captures and repeated the measurements on the refreshed
tree. The linked WASM digest was unchanged. The registration runs
before and after the refresh produced the same plan and event digests.

| Input or private capture | Revision or SHA-256 |
| --- | --- |
| Measured base | `5eb11cf23f32ebb7f5f9093b57cb1b62df9295d4` |
| Local source changes | `84de94bf509c179fd0d24e5d35bbb3a585ad49eadba156cd7e5cb2cbd25ca700` |
| Linked component | `21de29fb2e40c1e08b96f0dad0ad421fcaefd9bc90b997f0651d40baa4fd84da` |
| Guest | `a199f27bb45cc2927d1e10ac0724cfeb5aa202b8c6fca24524963ed1aa0e38e7` |
| Provider | `83ae2788899a53998845797121b97fe6add1f7b66295165f5c26ba647bbdf29e` |
| Utility | `2546cd6022219407b9a86cb58dc74bc8283ac2ae9c176980176d7cdf7a60e3eb` |
| Durable registration | `1eec0362360f1728b7676f2cfa3323e166fe0350be47e12d97f955e57ff47103` |
| Inline registration | `0421a9883e079b0ee9f11809868a4195f6d433c147deef796a6bb698b166c78a` |
| History control | `4bf42914e9ccd2635a6b237276b014aee596c4480cb376e509a108933d009a62` |
| Composition | `d1f3750b3deecfa1a760823bc46a2c4bc98cad1bac5a2729f2694f7608d1e06d` |
| Protocol replay | `062329ffb232b2778c10e5fe6a7be0e502a00736b9ce286d85635995456191f3` |

## Regression results

All 60 composition trials passed in 90 turns, including 30 read-only
restarts. Both missing imports failed before execution. The inline
registration controls and all four paired history controls passed.

All 28 FreeHand and 23 Pi scenarios matched on all four repeats.
The 204 independently admitted plans covered 212 guest turns. The
observer checked 516 request records directly. Another 4,000 step-limit
records matched on full body digest, input count and remaining fields.
Answers, workspace digests and recovery files matched the recordings
and the [previous configuration build](plan-results.md).

The [replay](README.md#replay-the-recorded-freehand-and-pi-scenarios)
used five workers from 10:10:28 to 10:16:06 UTC. The other drivers ran
serially alongside it. Submission order reversed on even repeats.
Invocation limits matched the previous build. Build checks and an
earlier replay shared the machine. The runs compare behavior only.

After advancing to `e7cb3268ff27844409201363608e03e251abc8a9`, the
rebuild reproduced all four component digests and WIT interfaces.
The registry proof reproduced the same event and plan digests.
The first repeats of FreeHand fallback compaction and Pi print
continuation matched again.

| Follow-up capture | SHA-256 |
| --- | --- |
| Registry | `9e18838c481a4ce1e0d43df6f23b11d6b30d79c6a4712b765fa4dcd4dd2e911b` |
| Focused replay | `fd1794c4e4e447e456b15e6a93bf3f2d8ca30d33eed34f99180d8a210b6ccbd0` |
