# Failure and security analysis

Research snapshot: 2026-11-06. See [method and scope](method.md) and the [research index](index.md).

## Interpretation

This document distinguishes observed code from inferred failure scenarios. It does not report a penetration test, an executed exploit, or a reproduced upstream bug. The goal is to define what the trogonai adoption must prove before trusting asynchronous external work.

The trust boundary is concrete: a remote producer can submit bytes and identifiers; the host decides which registered operation they belong to, whether the event can be durably accepted, and which current worker may act. A conversation transcript, callback URL, provider call ID, or ancestor list is not an authority token merely because it arrived through a familiar protocol.

## Source findings that constrain adoption

### Split history and processed-ID acknowledgement

**Verified source:** `HistoryManager::sync` first appends conversation messages, then writes processed IDs for user text and subscription events. It discards the latter call's result. Lambda uses DSQL for conversation data and DynamoDB for state. ([U02:627-671](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/event_processor.rs#L627-L671); [U18:52-62](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-lambda/src/event_handler.rs#L52-L62).)

**Failure hypothesis:** conversation append succeeds, the processed-ID update fails, and a later redelivery is evaluated without a retained input ID. The precise externally visible result depends on input kind, history matching, and subsequent actions; it must be reproduced before alleging a specific duplicate side effect.

**trogonai requirement:** exact identity acceptance and durable receipt cannot be split across uncoordinated stores without a recovery protocol. An uncertain write poisons or suspends the owner until reopen determines what persisted. Never infer durability from an in-memory `HashSet` or a swallowed error.

### Commit and network dispatch are separate actions

**Verified source:** the high-level step syncs history then calls `execute_action_with_error_result`. The RAP invocation helper sends a POST and interprets its returned status. ([U03:563-590](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/thread.rs#L563-L590); [U12:71-129](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/tools/rap_tool.rs#L71-L129).)

**Failure hypothesis:** a crash between sync and POST leaves an unsent durable call; a lost reply after server acceptance leaves an operation whose existence is unknown to the sender. Replaying the input, replaying the tool intent, and retrying the network call are different recovery decisions.

**trogonai requirement:** retain exact operation identity, dispatch state, and reconciliation information. Prefer a remote idempotency/status contract. If no proof is possible, report an indeterminate operation and wait for authorized reconciliation. Do not convert uncertainty into a confident error that invites a fresh mutating call.

### Subscription callbacks lack producer event identity

**Verified source:** RAP subscription messages have no per-event ID; the common bridge generates a fresh UUID for each arrival. ([U10:165-176](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/rap-protocol/src/lib.rs#L165-L176); [U09:43-57](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-rap-bridge/src/lib.rs#L43-L57).)

**Failure hypothesis:** one callback is delivered, the HTTP reply is lost, and the sender retries the same body. Both arrivals receive different internal IDs and can be treated as distinct events. A repeated legitimate event is also possible, so body equality alone cannot identify which case occurred.

**trogonai requirement:** require a trusted producer delivery ID or position for durable deduplication, or explicitly declare at-least-once event-trigger semantics and make downstream actions safe. A gateway may add a trusted source identity; a randomly generated receiver ID is not that proof.

### Local file-save failures are discarded

**Verified source:** the daemon's conversation and state snapshot helpers use `std::fs::write(...).ok()`. There is no write error in those helper return types. ([U23:348-374](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-daemon/src/memory_store.rs#L348-L374); [U23:1053-1062](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-daemon/src/memory_store.rs#L1053-L1062).)

**Failure hypothesis:** a full or unavailable filesystem causes a save failure while in-memory state progresses. A later restart can restore older data. This study did not inject that fault or inspect every persistence caller.

**trogonai requirement:** retain the stronger local acknowledged journal contract. Durable acceptance, checkpoint replacement, and external dispatch must not depend on ignored filesystem errors. Do not copy these helpers as a persistence implementation.

### Local callback admission assumes a local trust boundary

**Verified source:** the default listener binds loopback. The callback handler collects the body without an explicit size bound in that function, parses JSON, and logs malformed raw content. The simple HTTP client is unauthenticated. The CDK Lambda callback URL instead uses IAM authentication. ([U11:15-22](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/rap-client/src/callback_server.rs#L15-L22); [U11:101-132](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/rap-client/src/callback_server.rs#L101-L132); [U41:46-77](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/rap-client/src/http.rs#L46-L77); [U22:192-196](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/agent/lib/infinity-agents/index.ts#L192-L196).)

**Failure hypothesis:** exposing the local listener beyond its intended environment can permit unwanted message injection or resource consumption unless an outer boundary supplies authentication and bounds. A compromised local process is also outside a simplistic “loopback means trusted” assumption. There is no claim here that the deployed IAM endpoint is unauthenticated.

**trogonai requirement:** authenticate at the admitted transport, enforce byte and concurrency bounds before parsing, match registered producer and operation identities, avoid raw-body logs, and test outer middleware as part of the public ingress.

### Router admission errors fail open in the local implementation

**Verified source:** the local router checks whether an event's thread exists and is stopped. If either store query errors, it logs a warning and processes the event anyway so a transient store failure does not drop a real result. ([U04:304-358](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/local/router.rs#L304-L358).)

**Inference:** this is an availability choice, not a universal safe default for an authority boundary. Downstream preparation may still reject the input, but that is not the same as proving admission at the router.

**trogonai requirement:** distinguish unavailable authority from a missing event. Retain the event durably in a quarantined or retryable state if appropriate; do not execute while unable to establish authority. The host's no-authority result must remain fail closed.

### Unbounded queues and externally triggered fan-out

**Verified source:** the local router uses unbounded channels. The subscription protocol defaults non-associative events toward new child threads. The spec recommends limits but does not supply a complete shared admission scheme. ([U04:239-261](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/local/router.rs#L239-L261); [U04:359-364](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/local/router.rs#L359-L364); U35.)

**Failure hypothesis:** event bursts allocate large queues, load many histories, or create many model requests/children, even though idle identities are cheap.

**trogonai requirement:** separately cap encoded/decoded bytes, pending events, active sessions, model requests, tool processes, child fan-out, and retained receipts. Apply fairness and producer backpressure. A callback acknowledgement must accurately say whether work was durably accepted.

### Advisory cancellation is not a termination guarantee

**Verified source:** RAP cancellation may be ignored, and closure does not require automatic subscription cancellation. (U36; U35.)

**Failure hypothesis:** the agent stops but the remote operation continues producing effects or events. A late completion races cancellation, and a callback may arrive after subscription tracking was removed.

**trogonai requirement:** separate local revocation, remote stop request, terminal outcome, and resource cleanup evidence. Preserve tombstones so delayed events cannot resurrect closed work. Keep meaningful output and completed side effects visible even if the user cancelled before learning about them.

## Required failure behavior

| Trigger | Required observable behavior | Evidence to retain |
| --- | --- | --- |
| Crash before durable input append | No successful acceptance receipt; redelivery can retry the same identity | Store prefix and callback response |
| Append persisted, reply lost | Exact retry recovers original input receipt | Original identity, bytes digest, durable cursor |
| Same input ID, changed bytes | Conflict; no second logical input | Both digests and typed refusal |
| Crash after intent, before dispatch | Recover pending dispatch without inventing a new operation | Intent cursor, exact request, attempt state |
| Server accepted, POST reply lost | Reconcile same operation or expose indeterminate status | Remote acceptance/status evidence and operation ID |
| Duplicate completion | One logical completion; duplicate acknowledgement remains stable | Result identity and terminal state |
| Completion for another operation | Refuse before model-visible history or effects | Producer binding and scope mismatch |
| Worker takeover during callback | Durable input retained; stale worker cannot consume or publish | Epochs, acceptance receipt, claimant identity |
| Worker takeover during remote dispatch | No unsafe new dispatch; reconcile old operation | Original effect identity and takeover receipt |
| User stop before event activation | Event cannot restart the session unless policy authorizes it | Durable stopped/revoked state |
| Callback races subscription close | Deterministic winner and no resurrection | Generation, producer position, closure/tombstone |
| Out-of-order producer delivery | Reorder within a bound or reject/classify explicitly | Producer and arrival positions |
| Overflow | Explicit refusal/deferred status; no silent acknowledged loss | Capacity kind and queue depth |
| Storage unavailable | No authority inferred; pending evidence retained or caller gets failure | Actual store error and acknowledgement status |
| Guest drop | Behavior matches documented cancel or suspend ownership | Resource counts and operation lifecycle |
| Host restarts | Reconstruct admitted state without auto-replaying ambiguity | Journal snapshot/tail, claims, pending intents |
| Malformed or oversized image | Reject before unbounded decoding or model invocation | Byte bounds and refusal kind |
| UI disconnect/reconnect | No execution transition from observation replay | Work cursor versus observation cursor |

This matrix is a specification proposal. No row is marked passing by this research.

## Identity and authority threats

### Cross-session substitution

An attacker or buggy service changes `group_id` while retaining a valid tool ID. Admission must compare the authenticated producer's registered operation against the host-resolved session. The journal namespace cannot be selected solely from the JSON field. Validate on every callback, including progress, choice, final, and view messages.

### Replayed or conflicting identities

A stale callback can be authentic but no longer valid. Retain operation/subscription generation and terminal tombstones, and compare exact payloads for delivery retries. If receipts are bounded, expiry must not make an old effect executable as new. Define producer retention and callback expiry together. Receipt exhaustion should refuse new work rather than silently evict a still-replayable identity.

### Forged ancestry or user identity

`user_id` and `thread_ancestors` may help route or contextualize an invocation. They are not a replacement for canonical ancestry resolution, tenant ownership, or authentication. trogonai already checks child authority from host records and refuses escalation. Keep those checks at effect time, including when a callback resumes a saved operation. ([F17:1-24](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-subagent/src/authority.rs); [F17:83-109](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-subagent/src/authority.rs).)

### Callback destination abuse

A callback URL can contain secrets or point at an unintended internal service. A tool server that accepts arbitrary destinations can become an outbound request proxy. A runtime that follows arbitrary `response_url` fields can create the same problem in reverse. Resolve configured endpoints through host egress policy, constrain redirects, prevent credential forwarding across origins, and keep tokens out of logs and model context.

For a remotely hosted adapter, choose a network destination policy deliberately rather than copying local-loopback assumptions. DNS, redirects, address changes, and tunnel endpoints belong in deployment acceptance. No proof of these policies was performed in this study.

### Remote choices confused with approvals

A tool may request a user choice, but that message cannot create an approved mutation. Bind replies to the exact retained offer and operation. Validate source, callback expiry, and current authority after reconnect. A remote choice's default value is not a submitted answer. Repeated replies must settle the same question once and must not broaden the grant scope.

### Model/UI confusion

A tool's display text, diff, image, or view update may differ from its model-facing result. None establishes that a file changed. trogonai should render committed mutation evidence from its actual host outcome, preserve content digests, and escape untrusted text. An injected event pair must be marked as a projection, not interpreted as a model-originated privileged command.

### Secret and data retention

Do not persist callback bearer material, raw provider credentials, or arbitrary malformed request bodies into agent history or logs. Use host references to credentials. Apply separate policies to full private evidence, model context, user-visible output, telemetry, and exported traces. A callback body may contain sensitive tool output even when it fails parsing.

Durable subscriptions also need deletion and retention rules. Closing a session should not leave unlimited remote delivery, orphaned credentials, or permanently retained artifacts. Record which owner is responsible for stopping delivery and reclaiming state.

## Process and sandbox threats

Per-thread worktrees prevent accidental edit collision, but do not hide the host filesystem or environment. Infinity's reviewed sandbox profiles primarily constrain writes; the inspected backend can inherit environment and does not prove a blanket network denial. Unsupported platforms have an unsandboxed fallback warning. ([U26:104-122](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/sandbox-local/src/backend.rs#L104-L122); [U26:300-442](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/sandbox-local/src/backend.rs#L300-L442).)

Any trogonai adoption must keep host-approved executable/arguments/cwd/input, environment filtering, process-group ownership, wall-time and output bounds, and egress policy. A tool advertised as “read-only” can still run an external command unless the host enforces the actual effect surface. Do not grant process authority to a callback or display renderer.

If child output integration is added, verify base revision and preview immediately before applying. A child's successful test report is untrusted until accompanied by the requested validation receipt. Never auto-commit, auto-push, or merge as a side effect of thread completion.

## Migration is an additional recovery protocol

RAP defines a useful migration sequence and waits for server acknowledgements, but a partially completed migration can leave services split across hosts. (U37; U46.) A future trogonai relocation feature would need transfer identities, destination admission, source fencing, artifact digests, callback retargeting, resumable phases, and rollback or reconciliation rules.

Do not move a live process by pretending its conversation snapshot includes subprocesses, network sessions, leases, subscriptions, or approval continuations. The initial adoption should prove restart under one host-owned durable store before considering cross-host migration.

## Minimum security gate for a pilot

The first pilot uses a configured harmless read-only service with stable operation and delivery identity. It proves authenticated scope binding, bounded ingress, durable acknowledgement, duplicate and conflict handling, stale-owner exclusion, and safe cancellation reporting. It is not allowed to infer permission from protocol fields, expose a general callback listener by default, or run arbitrary provider-supplied destinations.

Mutation-capable remote tools, automatic child spawning, external human approvals, and multi-host relocation require additional acceptance beyond that pilot. Their absence should be an explicit unsupported capability, not a silent fallback to a less constrained native path.
