# Broker permissions

This guide defines the NATS subject boundary between the engine, clients, and
workers. The engine owns the workflow stream, the state bucket, and durable
consumers. Clients and workers should only publish requests, receive replies,
and receive worker deliveries. They do not need the JetStream management API.

For deployment, storage, backup, and recovery context, see the
[self-hosting guide](self-hosting.md).

The lists below come from `conformance/permissions/observed.json`. That file
records the broker trace, permission denials, resource snapshots, engine
revision, and artifact hashes from a real run.

## Subject notation

- `<origin-token>` is the token in `workflow.requests.<origin-token>`. The
  Python SDK uses unpadded base64url for ordinary origins and a bounded digest
  for very long origins.
- `<group-token>` is the token in `workers.<group-token>`, using the SDK's
  `worker_subject` rules.
- `_INBOX.>` covers both NATS client inboxes and the SDK's custom
  `_INBOX.<uuid>` push subscriptions.
- The check uses origin and group `permissions-smoke`. Its request subject is
  `workflow.requests.cGVybWlzc2lvbnMtc21va2U`, and its delivery subject is
  `workers.permissions-smoke`.

When a deployment cannot enumerate origins or groups, the corresponding
`workflow.requests.>` and `workers.>` wildcards are the practical alternative.
They grant access across origins or groups and should be treated accordingly.

## Authentication limitation

The engine and CLI currently connect with `async_nats::connect(url)`. The
locked `async-nats` 0.42 path does not turn URL userinfo into CONNECT
credentials. A direct engine probe with
`nats://operator:password@host:port` was rejected with `authorization
violation`.

The disposable check therefore uses NATS `no_auth_user: operator` for the
engine, repair, and status processes. This still applies the operator
permissions to those connections. It is not a production configuration: any
unauthenticated caller that can reach such a broker inherits the operator
role.

A restricted deployment needs explicit username/password or credentials-file
support in the engine and CLI before those processes can authenticate as
ordinary NATS users. The role table below is the intended policy once that
support exists. The SDK client and worker flows do authenticate with
username/password URLs.

## Client permissions

A NATS-request client starts work, reads promises, registers listeners, and
settles promises. It needs no JetStream API access.

| Operation | Subjects |
| --- | --- |
| Publish | `workflow.requests.<origin-token>` |
| Subscribe | `_INBOX.>` |
| JetStream API | None |

A Connect/HTTP client sends those operations over HTTP. The standard
`handle.result()` push path still subscribes to `_INBOX.>`, so its NATS
permission is:

| Operation | Subjects |
| --- | --- |
| Publish | None |
| Subscribe | `_INBOX.>` |
| JetStream API | None |

An HTTP-only client that polls `promise.get` until settlement needs no NATS
connection, publish permission, or subscribe permission. The check runs this
case with a user denied all NATS publish and subscribe subjects.

A client can register an application-chosen listener address with
`promise.register_listener`. The receiving application must then be allowed to
subscribe to that address, and the engine must be allowed to publish to it.
The check uses the client's own `_INBOX` address, so it does not cover
additional listener subjects.

## Worker permissions

With the NATS request transport, worker control messages, heartbeats, and
settlement use the request subject. With Connect/HTTP, those operations leave
NATS entirely.

| Transport | Publish | Subscribe | JetStream API |
| --- | --- | --- | --- |
| NATS requests | `workflow.requests.<origin-token>` | `_INBOX.>`, `workers.<group-token>` | None |
| Connect/HTTP | None | `workers.<group-token>` | None |

The check observes `task.acquire`, `task.heartbeat`, and `task.fulfill` through
a worker running longer than one heartbeat interval. It also settles a promise
through the client identity. Neither identity creates a stream, bucket, or
durable consumer.

A worker that registers an application-chosen listener address needs the same
additional subscribe access as a client. The engine needs publish access to
that address.

## Durable objects

The existing origin request subject carries `object.get`, `object.commit`,
`object.turn`, `object.turn.commit` and `object.invoke`. A caller with access
to this subject can read and replace object state, acquire turns and submit,
inspect, claim or cancel [actor invocations](durable-actors.md) within the origin.
Turn tokens protect against stale writers. They grant no access control. The same operations share the HTTP listener.
Keep both behind the trusted application boundary. SDK views and handler
names do not restrict a caller with direct transport access.

## Compensation operations

Compensation adds no broker subject. Its NATS operations use
`workflow.requests.<origin-token>` exactly like promise, task, signal, and
cancellation operations, and the Connect operations use the existing HTTP
listener. Client, worker, and operator permissions therefore stay the same.

The leased compensation writes are `compensation.begin`,
`compensation.action_report`, and `compensation.intervention_open`;
`compensation.resolve` is an operator operation by contract, but the current
transport has no authenticated principal that can enforce that distinction.
`compensation.get` is a read. Granting access to the request subject grants
all of them. Broker credentials are not an authorization boundary between
worker and operator callers in this slice.

## Operator and engine permissions

The operator policy below covers stream and KV provisioning, stream
configuration reconciliation, consumer fetch, the engine's state-blob
maintenance, `repair`, `status --origin`, and `status --all`. The same policy
is applied to the engine connection.

Publish allow list:

```text
$JS.API.INFO
$JS.API.STREAM.INFO.WORKFLOW
$JS.API.STREAM.CREATE.WORKFLOW
$JS.API.STREAM.UPDATE.WORKFLOW
$JS.API.STREAM.PURGE.WORKFLOW
$JS.API.STREAM.MSG.GET.WORKFLOW
$JS.API.STREAM.INFO.KV_WORKFLOW_STATE
$JS.API.STREAM.CREATE.KV_WORKFLOW_STATE
$JS.API.STREAM.PURGE.KV_WORKFLOW_STATE
$JS.API.STREAM.MSG.GET.KV_WORKFLOW_STATE
$JS.API.DIRECT.GET.KV_WORKFLOW_STATE
$JS.API.DIRECT.GET.KV_WORKFLOW_STATE.>
$JS.API.CONSUMER.CREATE.WORKFLOW.>
$JS.API.CONSUMER.LIST.WORKFLOW
$JS.API.CONSUMER.INFO.WORKFLOW.>
$JS.API.CONSUMER.MSG.NEXT.WORKFLOW.>
$JS.API.CONSUMER.CREATE.KV_WORKFLOW_STATE
$JS.ACK.WORKFLOW.>
$KV.WORKFLOW_STATE.>
_INBOX.>
workers.>
workflow.internal.noreply
workflow.requests.>
workflow.timeouts.>
```

Subscribe allow list:

```text
_INBOX.>
```

The code paths below need permissions outside the recorded policy because the
smoke flows do not exercise them:

- Timer reconciliation reads the latest scheduled message for a timer subject
  on `WORKFLOW`. That request uses `$JS.API.DIRECT.GET.WORKFLOW.>`.
- The engine publishes `unblock` messages to application-registered listener
  addresses. Grant each concrete destination in addition to `workers.>`.

Why the less obvious entries are present:

- `$JS.API.DIRECT.GET.KV_WORKFLOW_STATE` and its suffix form are used by
  direct state reads, including the blob garbage-collection control key.
- `$JS.API.STREAM.MSG.GET.KV_WORKFLOW_STATE` and
  `$JS.API.STREAM.PURGE.KV_WORKFLOW_STATE` are used by state-blob
  maintenance.
- `$JS.API.CONSUMER.CREATE.KV_WORKFLOW_STATE` is used by the KV key listing
  behind `status --all`. A read-only status command therefore needs an
  ephemeral consumer-create permission.
- `$JS.API.CONSUMER.LIST.WORKFLOW` is used by `status --all` to inspect
  durable consumers.
- `$JS.API.CONSUMER.INFO.WORKFLOW.>` is used by `pending` to observe each
  partition consumer's pending and acknowledgement counts.
- `$JS.API.STREAM.UPDATE.WORKFLOW` is used when a restarted engine reconciles
  the existing stream.
- The engine publishes responses to `workflow.internal.noreply`. `repair`
  sets that reply address when it republishes a retained request. Timer and
  schedule requests also use it.
- JetStream stores the partitioned request subject, for example
  `workflow.requests.0`. Repair therefore needs `workflow.requests.>`, not
  only the original client request subject.

If the engine is started with `--max-deliver`, its advisory observer also
needs subscribe access to
`$JS.EVENT.ADVISORY.CONSUMER.MAX_DELIVERIES.>`. The check does not exercise
that option. The check uses the default non-debug server path; debug watches
are outside this permission set.

## CLI command roles

The role column describes the intended broker policy. The authentication
limitation above applies to every CLI process today.

| Command | Role | Reason |
| --- | --- | --- |
| `connect-serve` | Operator | Provisions streams, KV state, and consumers |
| `serve` | Operator | Provisions streams, KV state, and consumers |
| `dev` | Operator | Starts a local disposable broker and provisions it |
| `repair` | Operator | Reads retained JetStream messages and republishes requests |
| `status` | Operator | Reads KV state and, with `--all`, stream consumers and KV keys |
| `promises get`, `promises create` | Client | Uses the request/reply plane |
| `promises register-callback`, `promises register-listener` | Client | Uses the request/reply plane |
| `promises search`, `promises inspect`, `promises journal`, `promises runs` | Client | Uses the request/reply plane |
| `tasks get`, `tasks create`, `tasks search` | Client | Uses the request/reply plane |
| `tasks acquire`, `tasks release`, `tasks heartbeat` | Worker | Uses worker control requests |
| `tasks fulfill`, `tasks suspend`, `tasks fence` | Worker | Settles or advances leased work |
| `tasks halt`, `tasks continue` | Client | Uses the request/reply plane |
| `schedules get`, `schedules create`, `schedules delete`, `schedules search` | Client | Uses the request/reply plane |
| `invoke` | Client | Creates a promise for execution |
| `versions check` | Client | Searches promises through the request plane |

There is no engine CLI command for the normal worker receive loop. Workers run
in the SDKs and subscribe to their delivery subject.

## Runnable check

From the repository root:

```bash
mise exec -- python3 conformance/permissions/run.py
```

The runner builds the engine unless `--skip-build` is supplied. It then:

- Starts a disposable NATS 2.14.6 container with JetStream, random loopback
  ports, runtime-generated passwords, and per-role authorization.
- Starts the engine under the operator policy and restarts it to exercise
  stream reconciliation.
- Runs the Python SDK from `sdks/python` with
  `mise exec -- uv run --frozen ...`.
- Runs NATS-request and Connect/HTTP smoke flows with the same `client` and
  `worker` identities.
- Repeats the Connect flow with a publish-free client and worker, then runs an
  HTTP-only polling client with all NATS publish and subscribe access denied.
- Observes a successful worker heartbeat.
- Runs `repair` in dry-run and republish modes, plus `status --origin` and
  `status --all`.
- Attempts a JetStream stream create as the client and requires a permission
  violation.
- Snapshots streams, KV buckets, and durable consumers before and after all
  SDK processes, and fails on any difference.
- Parses NATS permission violations and the broker trace. Only the deliberate
  negative case may appear as a violation.

`observed.json` records the engine commit and dirty state, a working-tree
digest, artifact hashes, the exact permission configuration, per-identity
observed operations, flow results, repair/status results, resource snapshots,
and denials seen while tightening the policy.

## Observed result

The recorded run passed:

| Check | Result |
| --- | --- |
| NATS-request client and worker | Passed, including client settlement |
| Connect/HTTP client and worker with the same identities | Passed |
| Connect client without NATS publish permission | Passed |
| Connect worker without NATS publish permission | Passed |
| HTTP-only polling client with all NATS access denied | Passed, with no NATS connection |
| Worker heartbeat | Observed |
| Repair dry run and republish | Passed |
| `status --origin` and `status --all` | Ready |
| Client JetStream stream create | Denied |
| SDK-created streams, buckets, or durable consumers | None |

Before and after the SDK processes, the broker contained stream `WORKFLOW`,
bucket `WORKFLOW_STATE`, and durable consumer
`WORKFLOW/workflow-consumer-0`. The sets were identical.

## Limits

- The evidence covers NATS 2.14.6 and the Python SDK. Other SDKs have their
  own conformance matrices.
- Credential-based engine and CLI operation could not be verified because the
  current CLI connection path does not authenticate with URL userinfo.
- The operator policy covers provisioning, stream configuration
  reconciliation, repair, and status. Timer reconciliation,
  application-registered listener destinations, debug watches, and the
  optional max-deliveries advisory are not exercised.
