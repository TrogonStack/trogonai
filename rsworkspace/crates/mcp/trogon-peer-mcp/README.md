# Peer native connector reference

This library implements the `peer_prompt_hook` MCP tool for native
`UserPromptSubmit` delivery. It uses the repository's locked rmcp SDK and accepts
an injected backend implementing the typed enrollment, preparation, roster,
send, status, heartbeat, detach and application-acknowledgment ports with generated
peer request/reply contracts. `RpcPeerBackend` delegates to `PeerRpcClient`.
`trogon-peer-mcp` is the Unix stdio executable. `serve_connector` provides reusable
transport/lifecycle composition. Credentials are issued outside this crate.

`PeerMcp::new` validates installation, connector, collaboration and display-name
configuration with the core peer value objects. The first valid prompt hook
reserves the connector for one native session. Each prompt re-enrolls or
revalidates that session before preparing a batch. Another native session is
rejected before accessing the backend. Backend enrollment must return a valid
attached lease for the configured connector and the same stable peer identity.

Hook inputs contain only `session_id`, optional `prompt_id`, and the exact
`UserPromptSubmit` event name. Unknown fields are rejected. Human prompts,
working directories, transcript paths, and caller-selected sender identities
are not forwarded.

Prepared message recipient and collaboration must match the bound enrollment
and connector configuration. The shared `trogon-peer-context` renderer checks
assignment consistency, required provenance, escaping, and rendered byte bounds.
The result is one MCP text item containing native hook JSON with
`hookSpecificOutput.additionalContext`. The adapter returns the backend's same
unacknowledged assignment on retry and records no acknowledgment of its own.

A connector-written reply guide precedes the rendered batch. It names the bound
peer id and says not to send to it, lists each sender's peer id with its roster
display name, says how to answer with `peer_send`, and gives the exact
`batch_id` to acknowledge, warning that newer messages wait until then. Display
names are peer-chosen labels and are quoted as bounded, markup-escaped JSON
strings. When a sender has no known name, the hook reads one roster page within
at most 500 ms of its budget; a slow or failed roster leaves the sender unnamed
and never costs the delivery.

Prompt hook backends must yield: the two-second budget is cooperative, so a
`PreparePeerBatch` or `EnrollPeer` future that blocks the executor cannot be
interrupted. A reply that completes only after the deadline is reported as a
deadline, never as a delivery.

Tool failures become MCP application error results with bounded messages and a
stable `structuredContent.code` from `PeerMcpError::code()`, so callers can
distinguish failures without matching diagnostic text. Host hook failures keep
static messages. Model tool failures are written for the model to recover:
- Invalid arguments name the unknown, missing or mistyped field, suggest the
  right name for common aliases such as `content` or `receiver`, list the
  fields the tool takes and show a working example call.
- A malformed `recipient_peer_id` reports its length. A send to the bound peer
  id is refused before the backend with `own_recipient`. Both list the peers
  last observed in the roster.
- A failed send to a peer id absent from a complete roster page becomes
  `unknown_recipient` and lists the valid recipients. Otherwise the uncertain
  `send` outcome stands.
- A failed acknowledgment of a batch id this connector did not deliver becomes
  `unknown_batch`, says not to retry, and names the batch still waiting, if any.
  A failure for the delivered batch keeps the retryable `acknowledge` outcome. Typed
backend sources remain available through the direct `invoke` API; peer bodies
are excluded from adapter `Debug` output. The backend remains responsible for
durability, current authorization, generation fencing, content retrieval and
digest verification. Retry content unavailability preserves the backend's
existing preparation record.

Model-facing `peer_roster`, `peer_send`, `peer_status`, and
`peer_acknowledge_batch` require a native hook binding. Their arguments cannot
replace its attachment, sender, principal, native session, or collaboration.
Core value objects validate peer identities, idempotency keys, reply references,
and batch identifiers; message text is bounded to 2 KiB of UTF-8 bytes and has
redacted `Debug` output. Pagination fields remain opaque service query inputs;
the backend validates cursor ownership and current visibility.

These tools return metadata only. Message bodies, internal content references,
digests, and hook context are excluded from their results. Send/status receipts
must name the bound sender and configured collaboration, and send receipts must
match the requested recipient and byte count. Application acknowledgment succeeds
only after the backend returns the requested batch with an acknowledgment fact.
An unconfirmed send or acknowledgment is reported explicitly; retries retain
the original key or batch. No local success or stronger delivery fact is invented.

A local attachment reference is routing state, not proof of current authority.
The backend checks policy and live attachment generation for every operation.
The authoritative service retains generation, lease and durable-delivery decisions.
There is no separate body-pulling tool in this adapter.

Native IDs are observations from an owner-controlled client connection. This
adapter does not attest that a call originated in a particular host hook or
isolate hostile programs running under the same local user. A parsed ID, successful
MCP response, or prepared batch does not prove that the host inserted context or
that a model understood or acted on it.

## Runtime configuration

Set every peer setting explicitly. `RuntimeConfig::from_env` uses the existing
peer value objects and shared NATS configuration factory. It rejects missing or
invalid identity, routing, availability and anonymous authentication settings.

| Setting | Required value |
| --- | --- |
| `PEER_TENANT_ID` | Tenant token, including in tenant-account mode |
| `PEER_ACCOUNT_MODE` | `tenant` or explicit test-only `shared_fixture` |
| `PEER_CALLER_ID` | Broker-granted caller token |
| `PEER_CONNECTION_ID` | Broker-granted connection token |
| `PEER_INSTALLATION_ID` | Stable persistent installation identity |
| `PEER_COLLABORATION_REF` | Authorized collaboration reference |
| `PEER_DISPLAY_NAME` | Bounded peer display name |
| `PEER_AVAILABILITY` | `ready`, `busy`, `blocked`, or `draining` observation |
| `PEER_TEAM_CHANNEL` | Optional; set to `1` to advertise Team channel tools. Off by default. |
| `PEER_TEAM_WORK` | Optional; set to `1` to advertise Team work tools. Off by default. Independent of channel. |
| `PEER_TEAM_JOB` | Optional; set to `1` to advertise Team job tools. Off by default. Independent of channel and work. |
| `PEER_TEAM_PROJECT_ID` | Required when any Team opt-in is enabled. Trusted Project scope; never a tool argument. |
| `PEER_TEAM_ID` | Required when any Team opt-in is enabled. Trusted Team scope; never a tool argument. |

When enabled, channel tools are `team_channel_list`, `team_channel_read`,
`team_channel_join`, `team_channel_leave`, `team_channel_mark_read` and
`team_channel_post`. Work tools are `team_work_list`, `team_work_get`,
`team_work_claim`, `team_work_renew` and `team_work_complete`. Job tools are
`team_job_get`, `team_job_submit_step_result` and `team_job_submit_review`.
They reuse authenticated `ChannelRpcClient`, `WorkRpcClient` and `JobRpcClient` with the connector's
requester identity. Tool arguments never accept caller, actor, project, team,
tenant or connection overrides. Both lists return summaries without message content.
For joined channels, `team_channel_list` can return `unread_posts`, including
your own posts after the saved cursor. Archived channels retain this count.
An absent count means the host did not supply one. Listing never advances the cursor.
For `team_channel_list` and `team_work_list`, use `{}` for the legacy full list of
at most 128 entries, or request a page with `{"page_size":32}`. If the response
includes `next_after_channel_id` or `next_after_task_id`, pass its value as
`after_channel_id` or `after_task_id` alongside `page_size` to continue. Each page
rechecks access or eligibility. To continue `team_channel_read`, send the last
returned post revision as `after_revision`. Only `team_channel_mark_read`
advances the durable reader cursor.
A work row with `private_only: true` requires the recipient Session's
`team-peer run-role` worker. The generic `team_work_claim` cannot take it.
These tools cannot start a turn or perform administration.

`NATS_URL`, `NATS_CREDS`, `NATS_NKEY`, `NATS_USER`, `NATS_PASSWORD`, `NATS_TOKEN`,
`NATS_JWT`, `NATS_SEED`, `NATS_CA`, `NATS_CERT`, `NATS_KEY` and
`NATS_TLS_DISABLED` follow the shared
[NATS configuration reference](../../platform/trogon-nats/README.md).
Secret values and opaque secret references remain on that factory's path.
TLS remains the default; disabling it is only for explicit local debugging or
tests. The executable installs a stderr tracing layer that accepts only its static
connector diagnostics. Dependency events and environment-selected trace levels
are excluded. Stdout carries MCP protocol only.

The issuer must actually restrict the configured credential to its caller and
connection grants. Configuration does not establish credential authority.
The generated connector ID belongs to this runtime and differs from the
issuer-chosen connection token and persistent enrollment identity.

## Lifecycle and deadlines

No enrollment happens at launch. A valid native prompt reserves one session
before enrollment, so a cancelled or uncertain enrollment cannot switch the
process to another native session. The complete prompt operation, local lock
wait, enrollment, preparation and rendering result included, has a two-second
deadline. Retry the same prompt identity. A timeout proves no remote absence
and never acknowledges a batch.

After valid enrollment, the runtime sends heartbeat observations every two
seconds. The service owns the ten-second lease. Heartbeats carry the configured
availability and no activity timestamp, condition or model progress assertion.
Lifecycle operations serialize with prompt work. An older enrollment generation
cannot replace a newer locally observed generation.

`peer_detach_hook` accepts only `session_id` and the exact `SessionEnd` event.
Malformed and wrong-session requests fail before backend access. Unbound
`SessionEnd` is idempotent and does not enroll. A bound detach terminally stops
new prompts and heartbeats before waiting for remote work. Its total budget is
one second, including synchronization. Repeats after confirmation are local
no-ops. Unconfirmed detach retries retain the same attachment; lease expiry is
the fallback. If a prompt reserved the native session but enrollment has no
confirmed attachment, detach and shutdown remain unconfirmed. Durable enrollment,
inbox and acknowledgment facts stay owned by the service.

EOF, SIGINT and SIGTERM cancel native work and attempt bounded detach. Unix
stdio uses readiness-based nonblocking pipes, avoiding a blocking stdin thread
that could survive a signal while the host keeps the pipe open. Other platforms
currently return an explicit unsupported transport error. Connection startup is
bounded to two seconds; service cleanup and connection drain each have a finite
one-second budget. These transport bounds do not create delivery facts.

## Evidence boundaries

The [opt-in installed-host fixture](../../../../docs/how-to/run-peer-native-host-acceptance.md)
runs the published plugin against a disposable authenticated broker. It is
separate from ordinary test runs because it makes bounded model calls.

The executable tests run the repository rmcp client over real child-process
stdin/stdout, authenticated TLS/nkey broker grants, `PeerRpcApplication` and
JetStream. Disposable content, policy, catalog and presentation adapters use
explicit test-support ports. They are not production implementations. No test
establishes process-crash presentation-cache durability.

The [native plugin package](../../../../plugins/claude/peer/README.md) forwards
only native identity fields. Package validation and MCP success do not establish
actual host callback execution, context insertion, model spend or vendor
attestation. Production content/key/cache/catalog/policy infrastructure, trusted
reconciliation scheduling, independent verification and final host acceptance
remain separately owned work.
