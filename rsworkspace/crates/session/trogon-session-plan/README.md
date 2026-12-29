# Registered Session plan verification

This crate decodes immutable Session plan artifacts and implements the admission
port used by `trogon-session-store`. Storage continues to retain an opaque
`StoredSessionExecutionPlan`; interpreting its bytes requires the exact
registered contract selected by the host.

`RegisteredPlanDecoder::compiled_contract()` identifies the compiled plan and
Agent configuration descriptor closure together with the versioned semantic
profile. `new` accepts that exact tuple. Admission hashes original artifacts,
preflights their protobuf encoding and retains their original bytes. Unknown
fields, repeated singular fields, conflicting oneofs and duplicate map keys are
refused before a decoder can discard them. Alternate legal encodings retain
their distinct original artifact identity.

## Default admission profile

The default `PlanAdmission` profile admits native runtime settings interpreted by an exact
registered `RuntimePlanInterpreter`, immutable checkout projections, bounded
closed variable bindings and original root delegate declarations. Delegation
joins the original parent configuration, selected binding, parent plan digest,
exact resolved child revision and the child's original configuration labels.
Every recovery performs current target admission again.

Tool, skill, memory, connection, transitive and unavailable dependency
resolutions remain represented by the wire contract and are refused by this
admission profile. Managed model routes, platform compaction, work contracts,
platform harness execution and candidate execution are also refused. Adding a
capability requires its actual resource and runtime adapters with their complete
source and interpretation checks.

## Managed primary model admission

`ManagedPlanAdmission::new` requires a host registration matching
`RegisteredPlanDecoder::managed_primary_contract()`. The separate digest binds
the default structural contract and the managed profile. Each admission path
rejects plans registered for the other profile.

A registered extension can use one primary route with no provider subject.
Supported protocols are OpenAI Responses and Chat Completions, Anthropic
Messages, Gemini GenerateContent and Bedrock Converse and Model Invoke.
This profile refuses auxiliary models, dependencies,
delegation, platform compaction, work, candidates and platform harness plans.
It checks the same original Session inputs, checkout and native settings on
creation and when authorizing a Ready attempt.

The host supplies a `ManagedPlanSourceLease`. Its `primary_model` method must
derive the selection and parameters from the authenticated Agent configuration
and resolve the route independently against the approved catalog, driver,
connection and credential binding. The lease must cover that policy and those
sources until the operation completes. The plan must match the entire result.

Pass the verified source, a separate model policy lease and a
`ManagedPrimaryModelResolver` to `ManagedVerifiedPlanSourceLease::new`.
The resolver receives the authenticated Agent configuration, revision and
project. Resolve the primary model from those settings and the model owner's
catalog and credential policy. Use the returned lease for admission. Either
owner can withdraw it, and the earlier deadline applies.

For an Agent whose settings contain a `ModelSelection`, construct
`ManagedPrimaryResolver::new(project, revision, route)` from the model
owner's approved route. The resolver checks the original settings bytes
against the route digest before decoding them. It also checks the catalog
version and definition digest. The host must authorize the connection,
driver and credentials independently of the submitted plan.

Register `ModelSelectionRuntime` with the authorized extension, the
`ModelSelection` and `google.protobuf.Empty` contracts and an immutable
working directory. This interpreter accepts provider defaults only. It
checks the original selection before projecting the original bytes as
the effective runtime configuration. It rejects variable bindings,
dependencies and checkout substitutions. The deployment still verifies
the checkout root and filesystem access.

Implement `ManagedUserMessageWriter` for prompt submission. Its lease
must authorize this caller to supply this user message for the current
attempt. Grant this permission independently from generation authority.

To record a generation, implement `ManagedAssistantWriter` on the plan
owner. Authorize the caller for the current attempt and generation, and
return a live policy lease. The managed profile accepts only the pinned
primary model with provider defaults. Reading a Ready plan alone grants
no write permission.

Implement `ManagedOutcomeWriter` for the trusted runtime that records
terminal results. Check the authenticated writer, attempt, original
command and observed result against the admitted start. The admission
adapter checks the pinned model and default settings again. A grant to
start generation alone cannot settle its outcome.

`ManagedReadyPlanIdentity` exposes the Session key, project, Agent revision,
resolved primary model and SHA-256 digests. The selection and route digests
cover their original nested protobuf payloads, excluding field tags and length
prefixes. The plan digest covers the entire original plan. The Session runtime
must verify the live execution attempt. A grant issuer must bind the identity
to that attempt and the caller's proof key, and the model gateway must recheck
authority and current provider standing at use.

## Host integration obligations

`PlanOwners` has no production default. Its adapters must read authenticated
original Agent revision and configuration artifacts, enforce current lifecycle,
project, caller and target policy, and retain all original source and policy
leases. Checkout admission must establish the actual immutable checkout root,
filesystem contract and symlink containment. A revision, digest, relative path
or copied plan declaration cannot establish those facts.

## Checked owner composition

`ReadyPlanOwners::new(namespace, source, plans)` is the narrow Broker-facing
startup boundary. It requires a `SessionSourceAuthority` and a `ReadyPlanSource`
bound to the same `NatsToken`, rejects a cross-namespace Session key before
calling either owner, and requires the plan's Session id, Agent revision,
configuration digest, project and candidate to match the authenticated owner
lease. `PlanOwnerSet` adds a `DelegationAuthority` for hosts that support
delegation. `ReadyPlanOwners` refuses delegation instead of weakening it.

`VerifiedPlanSourceLease` checks the retained original configuration digest and
runtime registration before exposing owner-provided bytes. `CombinedLease`
retains independent source, registry and policy leases with the earliest
deadline and withdrawal from any member. Neither type supplies an owner.

For one managed Session, call `RegistryReadyPlan::new` with its exact
Session key, the plan digest from the authorized inventory, the retained
Agent revision, an independent model policy lease and a resolver. Use
`ScopedSessionSource::new` to bind one to sixteen distinct authenticated
principals to live grants for that same key. Pass the source to
`RegistryReadyPlan::with_source` to obtain `ReadyPlanOwners`.

`ManagedTurnOwners` is the production write wrapper for one authorized
managed turn. Keep `ReadyPlanOwners` read-only. Build `ManagedTurnPins`
from `ManagedTurnPinParts` with the reader, a distinct outcome writer,
Session key, plan digest, Ready attempt id, Started digest, turn id, user
and assistant message ids, and the SHA-256 of the canonical prompt text.
Pair those pins with an independent revocable grant and a Model Access
`SealedTurnOutcomeEvidence` implementation that verifies Complete bytes
against the sealed completion journal. The wrapper implements
`ManagedUserMessageWriter`, `ManagedAssistantWriter` and
`ManagedOutcomeWriter` for that exact turn, retains the grant on every
source lease, refuses delegation and never treats the turn grant itself as
outcome proof.

Each grant must retain its original decision across clones. Withdrawing the
executor's grant leaves an independently authorized reader's grant intact.
Reapproval requires a new grant. On recovery, reopen the registry and
configuration readers, acquire fresh decisions and compare the recovered
plan with the authorized digest. Never source that digest from the history
being checked. The host owns caller authentication and current placement.

`PlanSourceLease` exposes the original configuration and the exact runtime
registration under that retained authority. `RuntimePlanInterpreter` must
validate the complete native settings against its registered descriptor and
semantics, validate its supported integrations, and derive the exact effective
configuration. Matching hashes alone cannot implement an interpreter. A future
candidate adapter must additionally prove the original delta and eligibility;
matching a candidate reference does not supply that proof.

## Agent configuration artifact storage

`AgentConfigurationArtifactStoreConfig` is an explicit stream name, subject
prefix and replica requirement. It has no production default. The provisioning
helper creates or validates a file-backed, non-expiring stream with delete,
purge, rollup and eviction protections. Writer and reader opens never provision
or repair that stream, and both revalidate its current profile before use.

`AgentConfigurationArtifactWriter::store_once` is the write capability for the
real Agent configuration owner. After authenticating the artifact owner and
validating the configuration contract, that owner can store an admitted
`StoredAgentConfiguration` before issuing its `AgentConfigurationRef`. No such
production Agent configuration service exists in this checkout, so this crate
does not supply the caller identity, contract admission, Agent revision or
lifecycle authority. Holding the writer and its JetStream credentials is the
only storage authority represented here.

Writes require non-empty configuration bytes up to 65536 bytes, an exact
`sha256` digest declaration of 32 bytes, and a match with the actual SHA-256 of
those original bytes. The subject is derived from that digest and the write uses
`Nats-Expected-Stream` plus `Nats-Expected-Last-Subject-Sequence: 0`. Retries
reconcile the exact subject and payload: identical bytes are idempotent, while
different bytes at the same content address conflict. The original
`configuration_bytes` are never decoded or re-encoded for identity.

`AgentConfigurationArtifactReader` is independently opened and lookup-only. It
requires the requested reference and stored declaration to match, verifies the
stored bytes against their actual SHA-256, rejects malformed or ambiguous
records, and returns only `StoredAgentConfiguration`. It does not claim Agent
revision, lifecycle, caller, plan, checkout, dependency or runtime authority,
and it does not decode `AgentConfiguration`.

## Agent revision history owner

`AgentRevisionHistoryConfig` is an explicit stream name, subject prefix and
replica requirement. It has no production default. The subject binding is
`{prefix}.{hex(agent_id)}`, exposed through `AgentRevisionSubjects` for a real
writer and reader to share. Use `provision_agent_revision_history_stream`
during operator setup. `AgentRevisionWriter::open` only opens existing storage.

The registry service must verify key possession, the derived Agent ID and
fork provenance, then authorize the caller, proposal and lifecycle transition
before using the writer. The writer resolves the configuration artifact,
checks the previous revision and appends under an
exact subject sequence. It confirms the recorded event by reading history
again. An identical retry returns the original revision even after a later
activation. Command IDs are scoped to one Agent. A changed payload for that
Agent with the same command ID conflicts.

For archive and unarchive, call `AgentRevisionReader::head` to obtain
the latest revision, current lifecycle and stream position together.
After authorizing the change, pass that position to
`AgentLifecycleCommand::expected_position`. Call `AgentRevisionWriter::archive`
or `AgentRevisionWriter::unarchive` with the command. Retain the position
and command ID for retries. An archive followed by an unarchive leaves
the revision number unchanged but advances the stream position twice.
A delayed command using the old position cannot archive the Agent again.
A retry of a recorded command returns its original position. Read the
head again to learn the current lifecycle.

The writer checks replay capacity and the protected history profile before
append. Reopen the reader and writer after a stream replacement. The
configuration owner must call `AgentConfigurationArtifactWriter::store_once`
and retain its lease before issuing an `AgentConfigurationRef`. Opening a
reader never provisions or repairs either stream.

`AgentRevisionReader` reads the complete subject history from the beginning,
requires the observed high-watermark to match the last replayed event, rejects
unknown event types, malformed or truncated history, illegal lifecycle
transitions, non-contiguous revisions, duplicate proposal activations, and
inexact revert targets. Unknown lifecycle values and missing history fail
closed. `resolve` returns the exact recorded revision and current lifecycle;
`read` additionally verifies the complete `AgentRevisionRef`, including its
configuration digest; `read_active` gates new work on ACTIVE; and
`read_configuration` joins the exact original bytes through an independently
opened `AgentConfigurationArtifactReader`.

The artifact reader only looks up bytes by content address. The registry
owns revision history and lifecycle. The host supplies current project,
checkout and target policy, the registered `RuntimePlanInterpreter` and the
authenticated Session fact codec.

## Retaining an Agent revision for a Session

Pass an independently authorized project, revision and deadline to
`AgentRevisionPlanSource::admit`. The source checks the provisioning parent,
ACTIVE lifecycle and original configuration in protected storage. The parent
records creation placement. The caller must also check current placement and
Session access. A later revision leaves an authorized older pin intact.
Archiving the Agent withdraws its leases even after an intervening restore.
Restoration requires new admission.

Clones share up to 256 active monitors per source. Each monitor checks the
registry and artifact after a 250 ms interval by default. A failed read,
a closed monitor or a missed freshness deadline ends authority. The default
read timeout is five seconds. Each lease expires at the earlier of its own
deadline and the configured lifetime, capped at one hour. Dropping the last
lease for a pin stops its monitor.

The admission result retains the original leases across subsequent Session
sealing, native append and reconciliation. Original deadlines never renew, and
withdrawal narrows authority. The store also requires an application-owned
`SessionFactCodec` implementing authenticated canonical sealing. Admission does
not start an execution attempt or produce Ready evidence.

## Verification scope

Public tests exercise original artifact and declaration joins, typed refusal,
variable validation, lease withdrawal and the complete admitted-plan to native
JetStream child-recovery path. Resource owners, the native runtime interpreter
and the fact codec in those tests are explicit fixtures. These component tests
do not establish a deployed registry or policy adapter, production encryption,
a runnable registered runtime, host measurement, Ready, or complete platform
conformance.
