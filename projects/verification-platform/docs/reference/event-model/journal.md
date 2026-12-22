# Project journal and transaction histories

[System Event Model](system.md) · [JetStream channels and append algorithm](../coordination.md#transaction-contract) · [Command tables](streams.md) · [Acceptance review](validation.md)

A reviewer has a complete Release packet. Before the reviewer approves it, a project owner withdraws a receipt. These actions address different logical histories. **They compete on the last JetStream sequence of the same project feed.** The authority for the next decision is the retained prefix of that feed.

## Record forms

A journal record is one versioned protobuf message. Use a discriminated union. Reject an impossible combination before publishing. Apply the same project guard to all forms.

| Result of the command | One stored record | Effect on replay |
| --- | --- | --- |
| Accepted | Envelope, command result, one named event, authorized work descriptors and any newly referenced objects | Advance the project and target versions once. Rebuild the result, required work and evidence dependencies from these bytes. |
| Final business refusal | Envelope and original refusal result on `result.<command>`, including the intended target and expected version | Advance the project position only. The refused target does not change. No domain event, object pin or pending work. |
| Matching prior command | No additional record | Read the original result. Return the original event identity and position if accepted. |
| Failed authentication or authorization, malformed input, overload or a reused ID with different intent | No additional record | Return the appropriate error. Preserve restricted security diagnostics separately. |
| Broker rejects the expected sequence | No record for this attempt | Reload the winning prefix and decide again. A broker conflict is internal to the writer. |
| Publish response lost | Unknown until reconciled | Recover the original result or retry under the same protocol. Never infer a new grant. |

The envelope binds account scope, project, schema, command ID, authenticated actor and delegation, semantic request digest, original expected logical version, cause, correlation, decision time, predecessor sequence, predecessor digest and next project position. The [domain event](streams.md#example-event-record) supplies its own identity, target, local version and typed payload. Derive first-recorded time and the assigned sequence from the original broker metadata. Preserve them during backup. Hash the exact stored application bytes for the successor link. The request digest excludes transport headers, delivery counters and the writer's internal project head.

Each work descriptor identifies the issuing fact, operation key, kind, destination, request digest, exact grant, prerequisite, slot, applicable generation and deadline. Derive the key from immutable identities. The issuer and policy determine permitted payloads. A processor can recompute pending work from these descriptors and later facts. A separate queue publish cannot be required to discover the obligation. A multi-step action records the next authorized intent only when its own prerequisites hold.

## Withdrawal against approval

Assume the demo project is at position 20. Its last message has physical sequence 84. The Release is at version 3, its artifact checks passed and its packet cites receipt E. The Project is at version 6. The authority reads the full matching prefix, including any safety holds.

| Action | Comparison and outcome | Resulting state |
| --- | --- | --- |
| Reviewer prepares `ApproveRelease` with command C | Reads head 84 and Release version 3. Nothing published yet. | Release remains at 3. |
| Another project writes | Broker assigns 85 to a different prefix. | Demo head stays 84. |
| Owner submits `WithdrawEvidence` for E | Compare demo head 84 and commit `EvidenceWithdrawn` at 86. | Demo position 21, Project version 7. E is immediately ineligible. |
| Reviewer publishes the prepared approval | The project guard expects 84 and observes 86. Broker rejects the attempt. | No `ReleaseApproved`, no receipt for C and no rollout intent from this attempt. |
| Writer catches up through 86 | The same C still expects Release version 3. Rechecking the packet finds the withdrawal. Commit a final refusal guarded on 86 at sequence 87. | Demo position 22, Release still at 3. Retrying C returns the same refusal. |

A check of the Release subject alone would still see its old version and permit the stale approval. Updating only the expected header to 86 would admit the same error. The losing proposal must be discarded.

### Approval wins first

Suppose approval instead wins at sequence 86 and its reply is lost. The owner replays, then withdraws E at 87. Redelivery of C recovers the recorded approval at 86. The reviewer sees both the original success and the current restriction. The queued evaluation of that release cannot start deployment under the revoked receipt. If an effect had already escaped, [reconcile and contain](delivery.md#dispatch-and-interruption) the observed generation. Replaying the withdrawal cannot reverse an external operation.

### Reserve a budget and open work

Two resolvers both see 60 minutes available and each proposes a different 40-minute authorization. One `WorkAuthorized` wins. Its receipt and the obligation to offer that work survive a crash before notification. The second resolver must now account for the reservation, leaving 20 minutes. Two dispatchers may propose `OfferTask` against the winning work key. They use the same command identity and original absence condition. The first creates `TaskOffered`. The other reads its receipt. [Task](streams.md#task) alone grants a contributor lease.

## Delivery and evidence maintenance

These operational histories use the same project journal. They make recovery decisions inspectable without creating another owner for claims, tasks, deployments or provider results. Internal follow-up commands use their own idempotent business keys. Reserve a Delivery history for a call outside the project journal. The receipt for each transition is part of that transition's record.

### Delivery

Address `delivery/{operation}`. The source is an outstanding descriptor in a committed record. Its first accepted delivery command consumes permission to **attempt** the call. Even a crash immediately afterwards can leave the outcome unknown.

| Given / minimal state | When / actor and input | Then / recorded payload | Reject example |
| --- | --- | --- | --- |
| No attempt, live descriptor, current prerequisites | Dispatcher · `BeginDelivery` (operation, source, digest, worker, cutoff) | `DeliveryStarted` (operation, source_ref, request_digest, worker, attempt, cutoff) | Prior start, wrong worker class, withdrawn authority or stale generation |
| Started, exact attempt, no final readback | Reconciler · `FlagDeliveryUncertainty` (operation, attempt, last observation, reason) | `DeliveryUncertain` (attempt, observation_ref, reason) | Already settled or mismatched attempt |
| Uncertain, original intent, limits, current grant | Reconciler · `AuthorizeRedelivery` (operation, prior attempt, absence and fence proof, worker, cutoff) | `RedeliveryAuthorized` (previous_attempt, attempt, proof_ref, worker, cutoff) | Old attempt may still act, uncertain absence or exhausted allowance |
| Started or uncertain, active attempt and operation digest | Reconciler · `SettleDelivery` (operation, attempt, provider receipt, disposition) | `DeliverySettled` (attempt, provider_ref, disposition) | Timeout alone, inconsistent remote identity or conflicting receipt |

Only a live winner with fresh authority may send the exact request. An authorized redelivery starts another attempt under the same external operation key and request digest. A redelivered broker message, repeated command receipt or lease timeout never authorizes another send. A replacement worker first reconciles the remote record. Record an unresolved authorized attempt as uncertain before considering redelivery. If the remote operation cannot be reliably fenced or looked up, stop automatic retries. Preserve late readback even after withdrawal. A settled delivery means acceptance, proved absence or conclusive refusal by the destination. The owning workflow still evaluates that result. For example, a build request can be delivered successfully while the build later fails.

The delivery worker cannot append a synthetic `DeploymentCompleted`. A separate observation command and validated proof are required. If the worker crashes between recording a provider receipt and submitting the observation, the pending set exposes the missing observation. Use the original operation and receipt to recover it. Suppress new sends for invalid or closed grants. Keep unsettled attempts in reconciliation even after cancellation.

### Object retirement

Address `object/{object_id}` for a unique, non-reusable object generation within this project. An accepted decision referencing previously staged bytes protects them as part of its own record. Before reclaiming abandoned or policy-expired content the retention processor must win a conditional append against that same project history.

| Given / minimal state | When / actor and input | Then / recorded payload | Reject example |
| --- | --- | --- | --- |
| No prior retirement, expired staging rights and no remaining required pins | Retention processor · `RetireObject` (object generation, digest, retention policy, eligibility proof) | `ObjectRetired` (object_ref, policy_ref, proof_ref, reason) | A live grant, release, review or required receipt still needs these bytes |

If a new pin wins, the losing cleanup must replay and keep the object. If retirement wins, new references to the retired identity must fail. The retirement contains a cleanup intent for exactly that generation. Reconcile deletion by identity after acknowledgement loss. Delete only under the storage owner's capabilities and preserve the permitted audit record. Reintroducing identical bytes requires a fresh identity and an independent eligibility check. Never let different projects share a deletable generation.

## Read models and live processor tests

| View and key | Source and reader | Given / When / Then |
| --- | --- | --- |
| Command result by project and command ID | Every admitted disposition with actor, target and request digest. Command service checks current read permission. | Given an acceptance and a later withdrawal, when the original request returns, show the original receipt. Recompute permission to act separately. |
| Project checkpoint by project and reader | Predecessor chain, logical versions, position and assigned sequence. Projection and command readers verify completeness. | Given records 20 and 22, when replay reaches the gap, recover 21 before advancing. Broker sequence 85 for another project is irrelevant. |
| External work by operation and attempt | Authorized descriptors, `DeliveryStarted`, `DeliveryUncertain`, `RedeliveryAuthorized`, `DeliverySettled` and owner receipts. Dispatcher and reconciler distinguish launch, observation and cleanup. | Given a committed start and a lost reply, when the durable consumer is recreated, read back the provider first. Do not send on replay. |
| Retention inventory by object generation | Accepted references, retention obligations and `ObjectRetired`. Retention processor checks the full current closure at the guarded write. | Given a cleanup candidate, when an active deployment pins it first, suppress deletion. A lagging inventory cannot authorize reclamation. |

These views are reproducible from the retained decisions and the named immutable evidence. An index cannot be trusted to prove absence beyond its verified watermark. External status still requires live reconciliation. See [coordination](../coordination.md#storage-lifecycle-and-recovery) for gaps, restore and cutover.
