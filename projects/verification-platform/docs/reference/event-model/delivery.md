# Release and deployment contracts

[System architecture](../../explanation/system-architecture.md) · [Change](change.md#change) · [Coordination](../coordination.md) · [Production](production.md)

These are proposed decisions for delivering a Decider. Source links identify what the current hosts do. A reviewer can publish a reusable guarantee without releasing software. A release owner can approve an exact build only after checking the evidence for its intended use. A runtime observer must still establish what actually served requests.

## Identities and authority

Use the [shared envelope and rejection rules](streams.md#rules-shared-by-the-handlers). A row specifies a separate command decision. Fold the Given facts locally. Supply other authorities' facts as verified inputs. A rejection creates no release or deployment event and no work. The [project journal](journal.md#record-forms) retains final refusal receipts. Record a real negative result, including an inconclusive probe, even when it prevents progress.

| Identity | Source and captured contents | Used by |
| --- | --- | --- |
| `candidate_ref` | Change supplies `change_id`, `design_ref`, `source_ref`, code review, policy, gate and exact design and implementation decisions | Builder selects immutable inputs. Reviewer compares the built revision and all requirements against current evidence |
| `target_id` | Project policy binds one stable destination to one project, tenant and environment. Bind the tenant account, command route, writable history, consumer ownership and deployment authority. Prohibit aliases to the same writers across projects | Deployment serializes competing releases. Switching packaging preserves the target when writers share history |
| `plan_ref` | Release operator signs and pins target, expected previous generation and observed baseline, mode, desired configuration, permitted builder, platform, dependency closure, test and probe inventories, compatibility rules, deadlines and recovery policy | Release approval signs the entire plan. Adapter compares desired state with observed state before mutation |
| `artifact_ref` | Builder hashes final bytes and records digest algorithm, size, media type and platform. Signed provenance binds source tree, generated inputs, dependencies, compiler, flags, build environment, builder and output digest | Checker fetches and rehashes bytes. Installer and runtime observer verify the same digest. A tag cannot identify bytes |
| `deployment_ref` | Observer captures `target_id`, `generation`, `release_id`, `artifact_ref`, effective configuration digest, host build, observed instance identities, route binding and activation receipt | Probes, traffic checks, [production findings](production.md#finding) and recovery retain the exact activation, including one subsequently halted |

Use an explicit empty baseline and generation zero for a new destination. Adopting a running service requires a signed inventory of actual writers, routing, existing bytes, configuration and history. Never infer an empty target from a missing projection. A configuration change requires a new plan. Retain prior artifacts, configuration and records through the recovery window and while any live target, decision or investigation references them.

## Release

Address `release/{release_id}` within the project. A release concerns one immutable candidate, build result and target. Promoting an existing build to a different environment uses a fresh release with its own checks and approval. A reproduction after a failed build uses a new release linked to the failure.

| Given / minimal state | When / actor and input | Then / recorded payload | Reject example |
| --- | --- | --- | --- |
| Absent | Release operator · `RequestBuild` (candidate, plan, build key, optional predecessor) | `BuildRequested` (candidate_ref, plan_ref, target_id, build_key, predecessor_id?) | Source closure differs from the confirmed candidate |
| Pending build key, candidate and plan | Builder · `RecordBuild` (key, bytes, provenance) | `BuildRecorded` (build_key, artifact_ref, provenance_ref) | Rehash mismatch, wrong builder or another result already won |
| Pending build key | Builder · `FailBuild` (key, terminal diagnostic) | `BuildFailed` (build_key, diagnostic_ref) | Lost response with no terminal observation |
| Absent | Release operator · `RequestRollback` (prior deployment, retained build, current candidate, recovery plan, cause) | `RollbackRequested` (prior_deployment_ref, artifact_ref, provenance_ref, candidate_ref, plan_ref, target_id, cause_ref) | Prior bytes missing or verified source differs from retained provenance |
| Built or restoring, artifact and plan, no verdict | Artifact checker · `RecordArtifactChecks` (inventory, outcomes, compatibility report, checker attestation) | `ArtifactChecksRecorded` (artifact_ref, inventory_ref, results_ref, compatibility_ref, checker_ref, outcome) | Different bytes or self-attestation by the builder |
| Open request, passing checks, candidate, plan and artifact | Release owner · `ApproveRelease` (current evidence packet, remediation grants, signed decision, expiry) | `ReleaseApproved` (target_id, candidate_ref, plan_ref, artifact_ref, packet_ref, grant_refs, approval_ref, expires_at) | Dependency withdrawal, missing grant, stale generation, waiver for a required claim or unsigned exception |
| Open unapproved request | Release owner · `DeclineRelease` (reason) | `ReleaseDeclined` (reason) | Approval already committed |
| Active approval | Release owner · `WithdrawRelease` (approval, reason) | `ReleaseWithdrawn` (approval_ref, reason) | Refers to another approval |

Only an open, unapproved release accepts build and check results. The build key is the operation key for one bounded invocation in an isolated workspace. The plan selects compile or retrieve by digest. Retrieval preserves original provenance and checks the bytes against the current candidate. A callback after termination stays in the operation log. An unknown outcome requires readback. Only an authoritative positive result advances the release. A build failure or decline ends this request. A failed or incomplete check blocks approval permanently for this attempt.

The checker compares every declared item and control with the signed plan. Record `pass`, `fail` or `inconclusive` with the actual inventory and missing items. Include the target's trust and access policy, command and event codecs, old histories, snapshot compatibility, pending journals, timer checkpoints, resource limits and expected rejections. Reject unplanned migrations. If compatibility needs a data migration, require a separately reviewed change and its own evidence before retrying. An incompatible snapshot can be discarded only with a demonstrated complete replay path.

The release owner is independent of the author, contributor, builder and checker. Sign the scoped release ID, candidate, artifact, plan, proof and test packet, applicable grants and expiry. Validate signatures and issuer status at each protected action. Resolve the entire required set, including design checks before implementation, source checks after implementation and conditional bindings. A published theorem supplies only its defined premise. Scope narrowing, mismatched revisions, contradictory evidence or missing external gates block release.

A superseded or stopped change, invalid candidate or obsolete policy cannot supply a new approval. An incident hold permits isolated preparation and tests with no target access. Before approval or promotion require [remediation authorization](production.md#finding) for every matching operational hold. Bind each grant to current finding evidence, release ID, target, baseline generation, candidate, artifact, restrictions and expiry. This cannot repair defective evidence. Recheck all pins, holds and expiry at approval, start, effect authorization and completion. Guard each publish with the [last matching project sequence](../coordination.md#transaction-contract), including when no Deployment history exists yet. A conflict requires fresh evaluation. The target independently enforces generation and expiry when acting. Approval expiry prevents further promotion. A running process continues unless separately contained.

## Deployment

Address `deployment/{target_id}` within the project. A successful start advances the generation once and binds that approval to the new generation through the signed baseline. A settled generation has either completed without subsequent drift or halt, or reached confirmed containment with no later drift. A new drift after containment requires a fresh halt and readback. Keep the last completed deployment, actual observed baseline and proposed activation distinct. A halted attempt may already have served traffic.

Each command after start supplies and records `generation`. The target and generation must match, including for a delayed halt. An operation carries the target, generation, deadline, intent digest and stable `operation_key` for its phase. Match each effect result to its authorized operation. A drift report can also identify an unrequested change. Authenticate observers separately from operators.

| Given / minimal state | When / actor and input | Then / recorded payload | Reject example |
| --- | --- | --- | --- |
| Absent or settled target, last generation, prior completion and actual baseline | Rollout controller · `StartDeployment` (approved release, expected generation, fresh baseline) | `DeploymentStarted` (generation, release_id, approval_ref, plan_ref, artifact_ref, previous_deployment_ref?, baseline_ref) | Other rollout active, prior operation uncertain or baseline changed |
| Started, approved plan and baseline | Rollout controller · `AuthorizeApply` (current authority, installation operation) | `ApplyAuthorized` (generation, authority_ref, operation) | Target cannot fence stale writers |
| Apply authorized, expected artifact and configuration | Runtime observer · `RecordActivation` (operation key, readback, isolation proof) | `ActivationObserved` (generation, operation_key, deployment_ref, isolation_ref) | Different bytes or production delivery already enabled |
| Observed activation, outstanding probe slot and authorized probe plan | Probe runner · `RecordProbe` (activation, slot, operation key, outcome, evidence) | `ProbeRecorded` (generation, deployment_ref, slot, operation_key, outcome, evidence_ref) | Another activation or duplicate slot with conflicting evidence |
| Activation, complete passing probes, current plan | Rollout controller · `AuthorizeTraffic` (current authority, routing operation) | `TrafficAuthorized` (generation, deployment_ref, authority_ref, operation) | Failed, missing or expired probe, open hold without current grant |
| Traffic authorized, activation, no hold preventing completion | Runtime observer · `CompleteDeployment` (operation key, live readback, observation window) | `DeploymentCompleted` (generation, deployment_ref, operation_key, routing_ref, health_ref) | Routes still reach previous generation, wrong timer owner or incomplete observation |
| Outstanding operation, no final observation | Reconciler · `ReportUncertainty` (key, last observation, reason) | `DeploymentOutcomeUnknown` (generation, operation_key, observation_ref, reason) | Final result already known |
| Current generation and expected state | Runtime observer · `RecordDrift` (expected state, conflicting inventory) | `DeploymentDriftDetected` (generation, expected_ref, observed_ref) | No attributable difference or untrusted reporter |
| Current generation, including completed, no unsettled halt | Incident authority · `HaltDeployment` (reason, cause) | `DeploymentHalted` (generation, reason, cause_ref) | Old incident targets a different generation |
| Halted, outstanding operations and last observed route | Runtime observer · `ConfirmContainment` (settled operations, fence and actual baseline) | `ContainmentConfirmed` (generation, settlements_ref, fence_ref, baseline_ref) | Active old worker can still mutate the route or outcome remains unknown |

Only the named phase can advance. A halt or drift blocks all forward commands, including late completions. A missing result blocks the next phase until resolved. For a failed or expired rollout, enter containment even if the approval expired before activation. Retain failed outcomes and accept readback, withdrawal and containment under separate incident authority despite lost promotion rights. The incident lead or a policy-bound incident processor may exercise that authority.

### Dispatch and interruption

1. The controller reserves the generation against the signed baseline. The target adapter serializes operations for that writer set and persists its highest permitted generation, halted state and operation receipts. Every writer, including a manual repair path, must obey the same fence. An older token must fail even after process restart. A central generation counter alone cannot stop a delayed remote apply.
1. A live processor submits each recorded intent after validating current authority and the deadline. Apply may stage bytes, drain previous writers, stop them and start the isolated candidate. It may not enable user traffic or dispatch production timers. Persist a receipt per external step under the operation key and step name. Compare the provider's observed revision before every mutation. A partly completed operation leaves the baseline uncertain.
1. On activation the approved plan permits only its named, bounded probes. Derive one operation key per generation and slot. Persist the intent before sending it. A failing or inconclusive probe immediately disallows traffic. After all pass, `TrafficAuthorized` permits the scoped routing change and activation of the declared timer owner. Observe every endpoint and the required health interval. The plan defines the interval, maximum error rate, minimum observations and deadline. Missing samples cannot establish success.
1. Lost response or an ambiguous provider result freezes forward progress. Read by operation key, digest, generation and observed provider revision. A verified success resumes at the matching observation command. A definite failure or conflicting state requires a halt. If absence is provable and the original permission remains valid, retry the same intent and key. Otherwise keep the outcome unknown and escalate. A timeout alone cannot establish absence.
1. Drift, a failed probe, an applicable hold without a valid exception or withdrawal of the active release blocks new promotion immediately. The incident authority issues a halt for an identified affected generation or a failed rollout. An ambiguous route requires investigation before mutating any target. An obsolete request cannot halt a successor. A halt forbids new promotion and authorizes containment only. Fence the generation at the adapter, isolate the route, suspend dispatch, reconcile prior operations and inspect all remaining writers. Retain the actual inventory even if unexpected. A signed observation of isolation and settlement permits a recovery generation. Until then the UI must show possible exposure.

The journal and external runtime cannot commit atomically. A withdrawal can race an already dispatched effect. Always retain late observations with their original generation and operation. If a matching activation or traffic result arrives after halt, store it in the settlement record, expose any interval of service to incident review and keep the halt. Never relabel those bytes as a completed rollout. A provider without fencing and trustworthy readback can support manual investigation only.

### Rollback and repair

For example, generation 8 activated build B after build A and failed a probe. Halt 8 and confirm containment. To restore A, recover its immutable bytes and original source provenance. If its earlier candidate is obsolete, create a new Change for that source against current requirements and confirm it with fresh applicable evidence. Verify A can process all writes through containment, including new event variants, pending wakeups and interrupted deliveries. Recheck that history after draining and before switching writers. A report based on an earlier high-water mark must account for the entire intervening suffix.

An approved rollback consumes a fresh generation 9 and runs the same probes and live checks. The earlier deployment is a provenance reference only. If A cannot read B's history or meet today's requirements, keep affected traffic isolated and build a compatible successor instead. Never rewind product events, restore old consumer offsets blindly or replay effects to repair a code deployment. Reconcile already dispatched work with its product owner.

## Adapter contracts

### Wasmtime Decider

- **Existing publication.** The [Scheduler component](../../../../../rsworkspace/wasm-components/trogon-schedules-decider/src/lib.rs) bundles Create, Pause, Remove and Resume. The [publisher](../../../../../rsworkspace/cli/trogon-decider-publish/src/lib.rs) runs the supplied [conformance suite](../../../../../rsworkspace/cli/trogon-decider-test/schedules.yaml) in strict mode, loads the bytes in Wasmtime, derives the module reference and writes to JetStream Object Store. The example reference `scheduler.schedules@0.1.0` maps to `scheduler.schedules/0.1.0` in the default `DECIDER_MODULES` bucket. [Repeating a reference can replace it](../../../../../rsworkspace/cli/trogon-decider-publish/tests/gate.rs). Publishing does not switch a running host.
- **Proposed installation.** Run the gate in isolation for artifact checks. During authorized apply, use the publisher with the identical tested bytes and pinned suite. Restrict writes to the deployment adapter and reserve a unique descriptor version per distinct build. Verify any existing key before accepting an idempotent retry. Refuse different bytes under an occupied key. Retain an immutable copy outside that mutable key. Require a digest check on the exact buffer handed to Wasmtime on each start and an attested loaded digest for readback. A separate download before startup leaves a replacement race.
- **Existing startup and required policy.** The [Decider host](../../../../../rsworkspace/crates/decider/trogon-decider-nats-server/src/runtime.rs) fetches configured references at startup, checks descriptor name and version and rejects wildcard tenancy. Install a scoped authorizer in place of the default `AdmitAnyPrincipal`, restrict NATS subjects and use one tenant account. Verify the full module set and command routes. [Event subjects](../../../../../rsworkspace/crates/decider/trogon-decider-nats-server/src/event_subject.rs) use module name and stream identity. A new descriptor version still reads existing history. Check compatible snapshot use or bounded full replay.
- **Deployment boundary.** A guest supplies decisions. A separate owner must provide the required query, timer, journal and delivery functions. A target lacking those functions cannot claim equivalence to the full native Scheduler. [wasmCloud Sandbox work](../../../../../docs/architecture/sandbox/wasmcloud-provider.md) runs downstream workloads under separate leases.

### Signed Scheduler route

The [packaged Scheduler](../../how-to/package-scheduler.md) uses one dedicated verification project per release and destination. The [route contract](../../../../../proto/trogonai/verification/v1alpha1/journal.proto) records the publisher's decision in that project's existing journal. The loopback qualification step and the permission to serve have different lifetimes.

| Given | Command or observation | Recorded or observed outcome |
| --- | --- | --- |
| Completed Scheduler release, live design and source guarantees, matching merged tree | The operator prepares a request against the current head. The publisher checks the target, report and expiry, then signs `AuthorizeRoute`. | `RouteAuthorized` pins the release position and digest, generation, deployment, artifact, target, base, candidate, merge, report and expiry. Its evidence pins bind the merged report and signature. |
| An ambiguous acknowledgement | Submit the same request and signature. | Recover the existing receipt. Reuse of the command ID with changed intent fails. |
| A live route and a later expiry | Publish a newly signed `AuthorizeRoute` against the new head. | The grant changes only expiry. A different destination, generation, report or artifact requires a fresh release. |
| A pod starts or restarts | The verifier replays the journal, checks the enrolled identities and signed decisions, then rehashes the component. | A matching route file allows the Scheduler to attempt startup. Neither replay nor a file by itself authorizes a command. |
| A hold, withdrawal or other unexpected decision wins the project guard | The next authorization sees a changed project head. | The route closes. The dashboard preserves the historical grant and shows the blocked state. Check outstanding effects before repair. |

The [route verifier](../../../../../rsworkspace/crates/verification/trogon-verification/src/workflow/route/serve.rs) checks the current head on each request. It revalidates evidence on head changes and at least once a minute while reachable. A route grant has a maximum lifetime of 30 days. A renewal must overlap. The project guard orders verification decisions. It does not atomically commit a Scheduler event in another stream or recall an external delivery.

### Native Scheduler on Kubernetes

The [native service](../../../../../rsworkspace/crates/scheduler/t3code-scheduler/src/main.rs) runs command and query handlers and the execution processor under [single-instance leadership](../../../../../docs/how-to/run-t3code-scheduler.md#start-the-service). It can also run under a non-container supervisor. For Kubernetes the proposed controller pins the image by digest, records the selected platform image and binary digest, applies one replica with `Recreate`, and checks workload UID, resource version, Pod identity and actual image. Drain old subscriptions and workers, verify prior termination and wait for lease acquisition and projection recovery. Never force-delete a lease to accelerate cutover.

A Kubernetes readiness condition alone cannot fence a NATS subscription or stop a timer. The proposed adapter must restrict command ingress to a probe principal and keep production wakeups, deliveries and checkpoint advancement paused until authorized. The current service starts these workers together. Until this separation and generation enforcement are demonstrated, block automatic promotion. On leadership loss, close admission, identify the remaining owner and reconcile wakeups before resuming. A new process under an unexpected identity requires fresh observation and a new rollout if it falls outside the pinned activation.

### Probe evidence

Use a disposable owner, unique schedule IDs, dedicated delivery sink and no real report effects. Capture command bytes, original command ID and guard, endpoint identity, pre-state, retained subject positions, returned outcome and complete event suffix. Check history from the authoritative store after the operation settles. A lagging schedule view cannot certify an empty suffix. Bind the observation to the loaded artifact and configuration.

| Given | When | Required observation |
| --- | --- | --- |
| Removed schedule with confirmed history | Send Resume through the deployed command route | [Deleted refusal](../../../../../rsworkspace/crates/scheduler/trogon-scheduler/src/command_host/refusal.rs) on native or equivalent verified guest refusal, no new event. A transport error fails the probe |
| Paused unfinished schedule | Send Resume | Exactly one [ScheduleResumed](../../../../../rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/resume_schedule.rs) on that schedule |
| Disallowed owner | Try a foreign command | Denied before mutation with no disclosure of another owner's history |
| Superseded generation under an isolated target test | Submit a delayed installation request | Target rejects it without changing bytes, subscriptions or timer ownership |

The [guest bridge](../../../../../rsworkspace/crates/decider/trogon-decider-guest-sdk/src/bridge.rs) exposes a general `rejected` code with diagnostic details. If the probe requires a specific deletion reason, require a verified mapping or record the result as inconclusive. An unrelated domain rejection cannot satisfy that probe.

Use [the Scheduler retry contract](../../../../../docs/reference/scheduler.md) where supported. Preserve the original request on lost acknowledgement. Never refresh its guard to make a probe pass. A synthetic probe cannot establish arbitrary crash safety, eliminate every concurrency race or prove cancellation of an in-flight report.

## Views and processor tests

Rebuild from contiguous scoped histories. Report gaps and suppress dispatch during replay. Reconcile pending actions independently when live processing resumes. These projections inform users and processors. Every command rechecks its own authority.

| View and key | Input and use | Given / When / Then |
| --- | --- | --- |
| Release review by release ID | BuildRequested or RollbackRequested shows source, plan and predecessor. BuildRecorded, BuildFailed and ArtifactChecksRecorded expose provenance, controls, compatibility and blockers. ReleaseApproved, ReleaseDeclined and ReleaseWithdrawn show actor, expiry and reason alongside current holds | Given a passed packet, when an issuer is withdrawn before approval, show the invalidated dependency and deny approval even if the reviewer still sees green |
| Rollout console by target and generation | DeploymentStarted, ApplyAuthorized, ActivationObserved, ProbeRecorded, TrafficAuthorized and DeploymentCompleted show prior completion, desired bytes, actual activation, open probes and live routing separately | Given a successful upload, when the old host still serves, show the prior version and no completed replacement |
| Recovery queue by target, generation and operation | Outstanding intents, DeploymentOutcomeUnknown, DeploymentDriftDetected, DeploymentHalted and ContainmentConfirmed expose last receipt, affected routes, unresolved effects and recovery eligibility | Given lost routing acknowledgement, when an older completion arrives, retain its generation and keep this operation unresolved |

| Live processor | Trigger and action | Recovery test |
| --- | --- | --- |
| Build and artifact workers | Read pending review entries. Build or retrieve once, request independent checks and report the exact inventory | Given a restart after upload, when the same build key returns, read the signed receipt and avoid another build |
| Rollout controller and target adapter | Read an approved release, reserve the target, submit authorized phases and reconcile operation receipts | Given competing approvals for the same baseline, when both try to start, only one advances the generation |
| Runtime observer and probe runner | Read active target and required slots. Compare actual state, report each outcome, then inspect the live route | Given one missing observation, when the window ends, block completion and raise the failed rollout for containment |
| Reconciler and incident authority | Read overdue intents, holds, withdrawals and drift. Reconcile uncertain effects and issue scoped halts | Given an active halt, when an old worker returns success, record exposure and require positive containment evidence before recovery |
