# Self-host durable-nats

Use this guide to run the engine and its NATS JetStream broker. It separates
the application author's workflow responsibilities from the operator's
deployment responsibilities, and records the readiness and recovery behavior
of the current engine.

The [release gate](release-gate.md) remains the release acceptance runbook. Use
it for artifact identity, compatibility evidence, failure rehearsals, and
sign-off. The [timer recovery guide](timer-recovery.md) covers upgrades from
older timer subjects. The restore procedure below covers custody of the
broker's durable state. Use the [source-pinned artifact guide](self-hosting/artifacts.md)
when building the server image or SDK package for a benchmark deployment.

## Deployment boundary

| Owner | Responsibilities |
| --- | --- |
| Application author | Write and register workflow functions. Choose origin and worker-group names. Configure the client and worker endpoints. Keep workers running and size their concurrency. Make external effects idempotent or reconcile them before retrying. Run SDK replay checks before changing workflow code. |
| Engine operator | Provide NATS with JetStream and durable storage. Run `serve` or `connect-serve`. Choose and preserve the partition layout. Configure broker accounts, subject permissions, TLS, HTTP ingress, resource limits, replicas, monitoring, backup, restore, and upgrades. Fence writers and workers during recovery. |
| Engine process | Bootstrap the streams, KV bucket, and request consumers described below. Consume requests, persist origin state, schedule timers, publish worker messages, and recover queued outbox work. It does not maintain a worker registry or provide a health service. |
| NATS | Persist stream and KV data, schedule delayed and cron messages, track consumer delivery and acknowledgement state, and apply subject permissions. |
| Worker process | Subscribe to its group, replay the workflow journal, execute application code, and heartbeat task leases. A replacement worker resumes from retained engine state; it is not restored from the engine backup. |

The application author does not create the broker streams or own broker
recovery. The engine operator does not decide whether an uncertain external
effect may be retried. Keep those decisions with the owner of the effect's
provider receipt.

## Endpoints

### Client requests

| Path | Endpoint | Notes |
| --- | --- | --- |
| Connect, gRPC, and gRPC-Web | `http://<engine-host>:<http-port>/durable_nats.v1.<Service>/<Method>` | Served by `connect-serve`. The default `--http-addr` is `0.0.0.0:8080`. Connect JSON, Connect proto, gRPC, and gRPC-Web share the listener. The engine serves plain HTTP; terminate TLS and authenticate callers at a trusted ingress or gateway. |
| NATS request/reply | Publish a request envelope to `workflow.requests.<origin-token>` with a `Workflow-Reply-To` inbox header | Used by the CLI, SDKs, and the engine's own timer and recovery messages. The reply arrives on the supplied inbox. Publish to the unpartitioned request subject, not to a partition subject. |
| Engine discovery | `EngineService/Info` over HTTP, or `engine.info` over NATS | Returns protocol version, engine version, instance ID, and capabilities for the responding instance. It is not a readiness or dependency check. |

The origin token is unpadded base64url of the UTF-8 origin for origins up to
1,024 bytes. Longer origins use `h1=<base64url-sha256>`. Keep the full origin
in application configuration. See [origin and worker routing](routing.md) for
the exact mapping and upgrade rules.

A Connect JSON create request uses the HTTP endpoint directly:

```sh
curl -X POST http://127.0.0.1:8080/durable_nats.v1.PromiseService/Create \
  -H 'Content-Type: application/json' \
  -d '{"origin":"my-app","id":"p1","timeoutAt":9999999999999}'
```

`serve` exposes only the NATS request path. `connect-serve` exposes both paths
against the same state. The NATS path is still required with HTTP clients
because timer delivery, outbox recovery, worker dispatch, and result
notifications use it.

### Worker delivery

Workers receive `execute` and `unblock` messages over core NATS on
`workers.<group>`. A group longer than 1,024 bytes, or one beginning with the
reserved `w1=` prefix, uses `workers.w1=<base64url-sha256>` instead. The
workflow's `workflow:target` tag must be the corresponding
`nats://workers.<group>` address. See [worker routing](routing.md#worker-subjects).

Python and Elixir workers use the `workflow-consumers` queue group. Rust and
TypeScript currently use a plain subscription. A worker needs the client
permissions below in addition to its delivery subscription. The SDK connect
configuration takes both the HTTP and NATS URLs; worker delivery always uses
NATS.

Worker registrations and available capacity are not retained in run state. A
targeted pending run with no other evidence therefore returns `unknown` with
`action: "check_workers"` from `promises inspect`.

See [Parked work](parked-work.md) for unreadable inputs, missing registrations,
delivery-cap advisories, and the dry-run and retry procedure.

## Broker prerequisites

Run NATS 2.14 or newer with JetStream enabled and durable file storage. The
engine also uses the JetStream message scheduler for `@at` timers and cron
schedules, and direct stream reads for timer reconciliation. `ensure_stream`
sets `allow_msg_schedules` and `allow_direct` on `WORKFLOW` while preserving
other existing stream settings.

Configure durable storage in the NATS server configuration. Use a configuration
file for authentication, TLS, account limits, clustering, and storage in a
long-lived deployment. `durable-nats dev` starts a disposable NATS 2.14.6
container with an ephemeral store and is not a production deployment mode. The
container goes when the command ends. If the command is killed or its terminal
closes, removing the container needs the `docker` CLI on `PATH`; without it,
remove the container named at startup by hand.

Set `--partitions` before the first bootstrap and keep it consistent across
every engine instance sharing the bucket. With no `--subscribe`, an instance
selects every partition. Use `--subscribe <index>` to assign a subset, and
ensure the union of selected indexes covers every partition. The engine does
not move partitions. Multiple engines can share each durable pull consumer.
Follow the [scale-out procedure](self-hosting/scale-out.md) when adding or
removing engines under load.

### Production settings for a three-zone deployment

Use a dedicated JetStream account with one file-backed broker per zone.
Place a single engine on each server node behind the HTTP load balancer.
Start with the following settings on 16-vCPU nodes with 27 GiB available to
the broker and engine together. Freeze the configuration across load points.
These are starting values for capacity testing. Size production deployments
from measured traffic, retained state, replay load and the required fault budget.

| Setting | Starting value | Reason |
| --- | --- | --- |
| Stream and KV replicas | `--replicas 3` | With one broker in each zone a quorum spans two zones and tolerates one lost replica. Verify placement and current followers on both streams before accepting writes. |
| Partitions | `--partitions 48` | Leaves eight partitions per engine for a six-engine static split. With shared consumers, all engines can process all partitions. |
| Partition concurrency | `--partition-concurrency 4` | Overlap broker waits for independent origins while bounding in-flight work. The shared consumer caps each partition fleet-wide at `2 ×` this value, so adding engines adds failover and pullers without increasing that acknowledgement ceiling. Watch the acknowledgement capacity and CAS conflicts. |
| Server memory | 24 GiB per broker, 3 GiB per engine | Reserve most of the node budget for JetStream indexes and file cache. Leave host and sidecar capacity outside this budget. |
| Storage | Persistent file volumes, one per broker | Budget each replica for the full retained stream and KV data, indexes, backlog, snapshots and recovery headroom. Stop admission before space runs out. |
| Broker sync | Keep the pinned broker's default `sync_interval` for replicated acknowledgements | An acknowledgement does not guarantee an fsync on each replica. For synchronous disk durability select `always` and qualify that policy independently. |
| TypeScript workers | `maxConcurrency: 32` per process | Bound active handlers and heartbeats for I/O-bound work. The SDK default is unlimited. Account for queued deliveries separately. |
| Result fallback | `pollIntervalMs: 500` | Keep the default when measuring lost notifications. A lower interval increases read load. |
| Failure detection | 30,000 ms TypeScript worker lease, 5,000 ms engine `--retry-ttl` | Keep the defaults so a transient pause does not immediately transfer ownership. A lost worker stops renewing its lease. Expiry reoffers eligible work immediately. Retry TTL rearms an unclaimed offer. |

A delayed retry can postpone an offer beyond lease expiry. A lost engine
can also delay a request until the broker's acknowledgement deadline.
Measure these events separately from worker failure. See
[lease limits](lease-limits.md) and [admission](admission.md).

For a retention window, measure bytes added per completed run on both
streams and multiply by accepted runs per second and window seconds.
Include unfinished runs separately. One origin per workflow bounds each
root independently. By default, engines can evict eligible settled runs
after five minutes or sooner under payload pressure. To retain complete
histories, set `--settled-run-retention 0s` on every engine and budget for
the full retry and result-read period. Avoid a blanket KV expiry on active
workflows. Follow the [writer upgrade rules](settled-run-retention.md#upgrade-every-writer-before-enabling-eviction)
before enabling eviction on an existing deployment.

### Resources the engine bootstraps

The following defaults were observed with NATS 2.14.6. Durations are shown in
the units returned by the NATS CLI.

| Resource | Configuration and ownership |
| --- | --- |
| Stream `WORKFLOW` | Subjects `workflow.requests.*` and `workflow.timeouts.>`. The request subject transform is `workflow.requests.*` to `workflow.requests.{{partition(N,1)}}`, where `N` is `--partitions`. Limits retention, file storage, one replica, `max_age: 0`, `max_bytes: -1`, unlimited message count and size by default, `discard: old`, `duplicate_window: 120s`, `allow_direct: true`, and `allow_msg_schedules: true`. Limits retention keeps acknowledged requests until a limit, storage pressure, or operator action removes them. The default zero age and negative size fields mean no engine-configured age or byte cap. |
| KV bucket `WORKFLOW_STATE`, stored as stream `KV_WORKFLOW_STATE` | Subject `$KV.WORKFLOW_STATE.>`. Limits retention, file storage, one replica, `max_age: 0`, `max_bytes: -1`, `max_msgs_per_subject: 1`, `discard: new`, `allow_direct: true`, and `deny_delete: true`. The one-message-per-subject setting is the KV history of one. Origin roots, state chunks, receipts, debug mode, clock probes, and outbox sweep leases all share this bucket and its stream sequence. |
| Durable pull consumer `workflow-consumer-<i>` on `WORKFLOW` | One per selected partition `i`, filtering `workflow.requests.<i>`. Explicit acknowledgement, deliver-all policy, instant replay, `max_ack_pending` twice `--partition-concurrency` (2 by default) across all engines sharing that consumer, and `max_deliver: -1` unless `--max-deliver N` is set. The observed default `ack_wait` is 30 seconds. The engine binds the same durable name on restart, preserving consumer state. |

The engine does not create a stream for `workers.<group>`. Worker delivery is
core NATS. Application listeners can also use other concrete NATS subjects;
the operator must permit those destinations explicitly.

Bootstrap is intentionally narrow:

- A missing `WORKFLOW` stream or `WORKFLOW_STATE` bucket is created. This is
  not treated as data loss, so an accidentally deleted resource can be
  recreated empty when permissions allow it.
- An existing `WORKFLOW` stream must have the requested subjects and partition
  transform. A mismatch stops startup. Existing retention, storage and
  limits stay unchanged.
- With `--replicas N`, both server commands require N replicas for the
  stream and KV bucket. An existing count mismatch stops startup. The
  engine does not resize live stores or validate KV history and limits.
  Omit the flag to preserve existing counts.
- A single replica is a bootstrap default, not a high-availability policy. Set
  the intended replica and storage configuration before accepting retained
  work, and verify it after every restore.

## Broker permissions

The engine does not authenticate HTTP requests or bind a request's envelope
origin to an authenticated principal or to the request subject. A NATS caller
that can publish any accepted request subject can put any origin in the
envelope. An HTTP caller that reaches the listener can also supply any origin.
Use broker accounts and a trusted gateway or equivalent deployment boundary
for isolation. Subject permissions limit the resources a caller can address,
but they do not establish origin ownership without a trusted proxy or
account-to-origin binding. The proposed principal-to-origin contract in the
[lifecycle specification](lifecycle-spec.md#proposed-origin-authorization-contract)
is not implemented as an engine authorization layer.

The engine and CLI currently connect with `async_nats::connect(url)`, which
does not turn URL userinfo into NATS credentials. The restricted-account
check uses `no_auth_user: operator` on a disposable loopback broker to
exercise the operator policy. That mapping is not a production configuration.
See [authentication limitation](broker-permissions.md#authentication-limitation)
before deploying with broker accounts.

The table uses the default `$JS.API` prefix and `_INBOX` reply prefix. Adjust
them for a custom JetStream domain or inbox prefix. Scope permissions to the
exact origins, groups, streams, and accounts in the deployment rather than
copying a broad wildcard policy. Every JetStream API operation listed also
needs permission to publish its request subject under `$JS.API` and receive
the response on the subscribed inbox.

The [broker permissions guide](broker-permissions.md) is the observed
reference. Its subject lists come from `conformance/permissions/observed.json`.
The table below is a per-role summary; use the guide's exact publish and
subscribe lists for policy configuration.

| Principal | Publish | Subscribe | JetStream and storage access |
| --- | --- | --- | --- |
| NATS client | With NATS requests, `workflow.requests.<origin-token>` for each allowed origin. With Connect/HTTP, no NATS request publish. | `_INBOX.>` for replies and push listeners, plus any application listener address the client registers. An HTTP-only polling client needs no NATS publish or subscribe permission. | None for promise, task, schedule, inspection, journal, and runs requests. Subject access alone does not authorize the envelope origin. |
| Worker | With NATS requests, `workflow.requests.<origin-token>`. With Connect/HTTP, none. | `workers.<group-token>` for its group, plus `_INBOX.>` when it uses NATS requests. Add any application listener address the worker registers. | No stream, bucket, or durable consumer creation. It reads and writes workflow state through engine requests, not direct KV access. |
| Engine | `$KV.WORKFLOW_STATE.>`; `workflow.requests.>`; `workflow.timeouts.>`; `workers.>`; every configured listener destination; `_INBOX.>`; `workflow.internal.noreply`; and `$JS.ACK.WORKFLOW.>`. | `_INBOX.>` for API responses and pull deliveries. With `--max-deliver`, `$JS.EVENT.ADVISORY.CONSUMER.MAX_DELIVERIES.>`. The check does not exercise this option. | The operator policy covers stream and KV provisioning, state-blob reads and purges, consumer create/list/pull, and status. Timer reconciliation also needs `$JS.API.DIRECT.GET.WORKFLOW.>`. The check does not exercise that read. |
| Operator CLI | `repair` publishes the retained request back to its `workflow.requests.>` subject. The engine publishes the response to `workflow.internal.noreply`. | Its own `_INBOX.>`. | Uses the operator policy. `repair --dry-run` needs `$JS.API.STREAM.MSG.GET.WORKFLOW`; `status --all` also needs `$JS.API.CONSUMER.LIST.WORKFLOW` and `$JS.API.CONSUMER.CREATE.KV_WORKFLOW_STATE`. Network backup needs the read rights of the NATS backup tool, which the check does not verify. |

An HTTP-only client still needs network access to the HTTP listener. A worker
needs NATS even when all of its request calls use Connect. Keep the engine's
publish permissions scoped to configured listener destinations; an
unrestricted `>` publish grant would let a compromised engine write unrelated
subjects.

## Startup and readiness behavior

There is no `/health`, `/ready`, or metrics endpoint. Startup has internal
readiness signals that gate the `Server started` message. `connect-serve`
prints that message only after the NATS consumers are created, the HTTP
listener is bound, and both transport tasks have started. It does not wait for
the first recovery sweep, prove clock synchronization, or prove that every
background permission is sufficient.

| Condition | Observed startup behavior | Status or health behavior |
| --- | --- | --- |
| NATS older than 2.14 | `serve` and `connect-serve` exit with `NATS 2.14 or newer is required for cron scheduling` before creating engine resources. | No health response is available. |
| NATS unreachable or JetStream unavailable | Connection or the initial stream API request fails and the process exits non-zero. | No health response is available. |
| `WORKFLOW` missing | The engine creates it with the requested partition transform. If creation is denied, startup exits with the NATS error. | A later `status --all` needs the stream and reports an error when it is absent. |
| `WORKFLOW` subjects or transform differ | Startup exits with `workflow stream subjects or partition routing differ from the requested configuration`. | `status` does not validate this configuration. |
| `WORKFLOW_STATE` missing | The engine creates the bucket. If creation is denied, startup exits with the KV error. | `status` reports the KV read error. |
| Scheduler cannot be enabled | Startup exits with `enable workflow message scheduling: <broker error>`, or with `workflow stream requires message scheduling support; use NATS 2.14 or newer` when the returned stream config has `allow_msg_schedules` false. | `status` does not inspect `allow_msg_schedules`. |
| Direct reads unavailable | `allow_direct` is set during bootstrap, but its returned value is not independently checked. Timer reconciliation later logs direct-read failures and leaves the registration for a later pass. | `status` does not inspect `allow_direct` or timer reconciliation health. |
| Bootstrap or consumer permission denied | The failing stream, KV, advisory subscription, or consumer operation returns an error and startup exits before the started message. Background clock, recovery, and garbage-collection failures after startup are logged and retried; they do not expose a readiness state. | `status --json` prints `ready: false` and an `error` string, then exits non-zero for a direct read failure. It does not provide a structured permission diagnosis. |
| Origin state exists but the engine is stopped | This is not an engine readiness check. | `status --origin <origin> --json` can return `ready: true` from the retained KV record even with no engine process. |
| `WORKFLOW` is deleted while the KV bucket remains | The next engine start can recreate an empty `WORKFLOW`. | `status --origin <origin>` can still report `ready: true`; `status --all` requires the stream and fails. |

The deleted-stream status behavior was exercised against a disposable broker.
After creating one promise and stopping the engine, deleting only `WORKFLOW`
produced the following results:

| Command | Exit | Observed result |
| --- | --- | --- |
| `status --origin probe --json` | 0 | `ready: true`, `origin: "probe"`, `pendingPromises: 1`, and the rest of the origin report. |
| `status --all --json` | 1 | `{"all":true,"error":"read workflow stream: jetstream error: stream not found (code 404, error code 10059)","origin":"","ready":false}` on stdout and the same error on stderr. |

Use process supervision and external dependency checks rather than treating
either command as a complete health probe.

## Operational visibility

### Check for outstanding work

Pause new submissions and wait for application dispatch to stop. Run
`durable-nats pending --nats-url "$NATS_URL" --partitions 48`, substituting
the partition count used at bootstrap. Require exit code zero and both
`stable` and `idle` true in the JSON response. A successful command can
report a busy deployment. Retry after the workload drains.

The command streams every retained origin, including records beyond the
`status --all` page. It counts pending promises (including timers), unfinished
tasks, schedules, object turns, actor invocations, unsent messages and timer
operations. Each partition contributes its pending and unacknowledged request
counts. These categories overlap. A timer can keep a run open while consumer
backlogs are empty. Retained, expired object turn registrations can conservatively
keep the result busy until the object is visited.

A missing consumer, wrong routing or unreadable state fails the command.
Changed workflow stream or origin write positions make the sample unstable.
Clock probes and sweep leases have separate subjects, but their maintenance
writes still advance the KV stream position. Pausing submissions does not pause
maintenance, so one unstable observation does not by itself mean application
work remains. Retry after maintenance quiets. The scan costs a read of the
current state of every origin. Run it between load steps. It cannot fence new
admissions or detect external operations, quarantined deliveries or work
already lost through retention. Keep the application check and inspect any
delivery-limit advisories before declaring a run drained.

### Diagnostic surfaces

| Surface | What it provides | Limits |
| --- | --- | --- |
| `durable-nats status --origin <origin> [--json]` | Revision, state size, pending and overdue promises and tasks, queued messages and timeouts, unknown-effect markers, and age gauges for one origin. | The `ready` value means the retained origin record was read. It does not check the engine, stream, scheduler, direct reads, consumer coverage, or permissions. |
| `durable-nats status --all [--json]` | A bounded aggregate of up to 128 origin inventories, consumer acknowledgement pressure, oldest-work gauges, truncation, corruption, inventory revision, and an inventory token. | Aggregate `ready` reflects corruption, truncation, and inventory change. It does not gate on scheduler support, direct reads, resource configuration, missing partitions, or consumer saturation. An inventory token expires after five minutes. |
| `durable-nats promises inspect <root-id>` | Root outcome or the retained reason for a wait: timer, approval, child, interrupted effect, or unknown. `--json` exposes the observations. | Inspection requests pass through normal engine processing. They can expire promises, migrate timers, persist state, and publish outboxes. They are not a lossless or non-mutating export. |
| `durable-nats promises journal <root-id>` and `promises runs --fn <name>` | Recorded children, version markers, in-flight markers, and filtered run inventories. | These views can omit data and have the same mutation caveat as inspection. Use them for diagnosis, not backup. |
| `durable-nats repair --stream-seq <seq> --origin <origin> --dry-run` | Reads a request quarantined at a configured delivery limit and prints a repair receipt. Omit `--dry-run` only after validating the request and reconciling external effects. | This is an operator repair path, not an automatic effect-reconciliation mechanism. See the [release gate](release-gate.md#rehearse-the-deployment). |
| Engine logs | Human-readable `tracing` output on stderr. `--log-level debug` adds request and recovery detail. A configured `--max-deliver` enables max-delivery advisory logging. | There is no engine metrics endpoint, JSON log mode, worker fleet view, or built-in alert policy. Default `max_deliver` is unlimited, so no max-delivery advisory is emitted unless a limit is configured. |
| NATS monitoring and JetStream API | Broker health, storage, account limits, stream state, consumer lag, and server logs. | These must be collected and alerted on by the operator. |

With the default unlimited delivery policy, the aggregate status output in the
restore demonstration reports `maxDeliver: 0` while the broker consumer config
reports `max_deliver: -1`. Read the broker consumer configuration when the
distinction matters.

## Backup and restore

Use the [release gate](release-gate.md#rehearse-the-deployment) for the release
evidence packet and acceptance criteria. The procedure here establishes the
operator-owned state boundary.

### Choose a complete, consistent mechanism

The demonstration uses a stopped JetStream storage-directory snapshot. It is
the same storage that NATS uses for both `WORKFLOW` and
`KV_WORKFLOW_STATE`, so one archive contains request messages, scheduled
timers, KV values and history, consumer state, state chunks, and receipts.
Stop NATS before copying the directory to obtain a quiescent filesystem
snapshot.

A network backup is also possible when it captures both streams and their
consumer state, or the whole account. Backing up only `WORKFLOW` omits the
authoritative origin state in `KV_WORKFLOW_STATE`. Keep the NATS version and
storage configuration compatible with the restore target.

### Capture

1. Record the engine binary or image digest, NATS version, effective engine
   flags, HTTP and NATS endpoints, origin names, worker groups, and partition
   assignments. Capture stream, KV, and consumer configuration alongside the
   data.
1. Stop or fence application clients and workers. Then stop every engine
   writer. Broker-scheduled messages can still append while NATS is running,
   so stop NATS or use a storage-consistent snapshot mechanism for a
   quiescent copy.
1. Preserve the complete JetStream store, or both streams and all consumer
   state with the chosen network backup. Record the archive digest, capture
   interval, stream sequence boundaries, and any capture errors. Do not purge
   data to make the capture look consistent.
1. Preserve application effect receipts separately. A restored journal does
   not prove whether an external provider applied an uncertain effect.

Useful configuration evidence includes:

```sh
nats -s <broker> stream info WORKFLOW --json > workflow-stream.json
nats -s <broker> stream info KV_WORKFLOW_STATE --json > kv-stream.json
nats -s <broker> consumer info WORKFLOW workflow-consumer-0 --json > consumer-0.json
durable-nats status --nats-url <broker> --all --json > status-before.json
```

### Restore and resume

1. Restore to an isolated destination first. Keep the old deployment fenced
   until the candidate inventory is validated. Do not restore over a live
   broker store.
1. Verify the NATS version, stream subjects and transform, scheduler and
   direct-read settings, storage, replicas, retention, KV configuration,
   consumer names, and partition coverage. A storage snapshot retains the
   source configuration; a network restore may need explicit overrides.
1. Start NATS and verify both streams and their consumers before starting an
   engine. Then start the engine and run `status --all --json` plus targeted
   `promises inspect` reads. Validate known terminal runs and every pending
   run that will resume.
1. Reconcile uncertain external effects before releasing workers. Keep stale
   workers fenced so they cannot write to the restored deployment or the old
   one. Start replacement workers only after the engine and broker checks
   pass.
1. Release application writers and workers, then monitor engine logs, status,
   consumer pending and redelivery counts, scheduled timers, and outbox
   recovery. Retain the restore receipt and any unresolved effect
   dispositions.

### Runnable demonstration

Run the demonstration from the component directory:

```sh
mise exec -- bash docs/self-hosting/restore-demo.sh
```

It builds the engine and the existing Rust recovery example, starts an
isolated NATS 2.14.6 container on random local ports, runs one workflow to
completion, and suspends another on an external approval. It stops workers,
engine, and broker; archives the JetStream directory; deletes the directory;
restores it; restarts the broker and engine; reads the completed run; and
settles the approval so a replacement worker completes the suspended run.
The disposable container and temporary files are removed on exit.

The recorded result is in
[restore-demo.out](self-hosting/restore-demo.out). In that run:

- The completed `order-completed` result was identical before and after
  restore.
- `order-suspended` remained `pending` with reason `approval` and wait
  `order-suspended-approval`. After restore, a replacement worker completed
  it after that wait was settled.
- The suspended workflow's ledger still contained one reservation, written by
  the original worker.
- `status --all --json` returned `ready: true`, `inventoryComplete: true`, and
  one request consumer. Both workflows used the `restore-demo` origin, so
  `originCount` was 1. The restored stream and consumer settings matched the
  defaults listed above.
- The backup archive SHA-256 was
  `eec56764d8afb2783e0860e4d4cd2a0d418184b0bb0fb81108b8d2c4e2be70f4`.
- Archiving took 122 ms. Restore through post-restore verification took
  4948 ms.

Those durations describe one local, single-node demonstration, not a recovery
objective. No writes were issued between capture and destruction. The
demonstration does not measure data loss with concurrent writers, clustered
NATS, online backup, cross-version restore, or timer firing after restore. It
exercises an external wait rather than a durable sleep.

## Recovery ownership by failure

| Failure | Automatic behavior | Owner and required action |
| --- | --- | --- |
| Engine process exits | Explicit-ack request deliveries remain in the durable consumer and can be redelivered. On restart, the engine binds the same consumers and resumes outbox recovery and timer reconciliation. | Operator restarts and supervises the engine. Investigate repeated request failures and configure a delivery limit if advisories are required. |
| Worker process exits | The task lease expires, the engine makes the task runnable, and a later delivery reaches a worker. Workflow replay uses the retained journal. | Application owner runs a replacement worker and reconciles any uncertain external effect before retrying it. |
| NATS connection or broker outage | Clients reconnect according to their SDK and configuration. Durable state remains in broker storage. Outbox and timer recovery resume after connectivity returns. | Operator restores broker service and verifies quorum, storage, consumer state, timers, and client connectivity before assuming progress. |
| Broker storage is lost | The engine can recreate missing resources, but cannot recreate lost workflow state. | Operator stops writers and restores the last complete backup. Application owners reconcile effects whose outcomes cannot be established from the restored records and provider receipts. |
| Request reaches a configured delivery limit | JetStream emits an advisory when `--max-deliver` is set; the engine logs the stream, consumer, sequence, and delivery count. | Operator inspects and reconciles the retained request, then uses `repair` if replay is appropriate. The default unlimited policy emits no such advisory. |
| Restore point predates acknowledged work | Restored state cannot contain writes that were absent from the capture. | Operator and application owners identify the loss window from capture receipts, broker state, application logs, and provider records. Do not infer a zero-loss objective from the demonstration. |

A worker process that stays alive while its handler stops making progress is
bounded by `--task-execution-limit`; see [Task execution limits](lease-limits.md).

## Gaps

- No continuous engine readiness or health endpoint exists. `EngineService/Info`
  describes only the responding instance and does not check dependencies.
- Origin-scoped `ready` is a successful state read, not deployment readiness.
- Aggregate `ready` does not check scheduler support, direct reads, stream or
  bucket retention, replicas, partition coverage, consumer configuration, or
  recovery-loop progress.
- Runtime clock, recovery, garbage-collection, and permission failures are
  primarily log signals. There is no aggregate health state for them.
- A missing stream or bucket is auto-created rather than reported as suspected
  data loss.
- Check KV history, placement, retention, capacity and storage type separately.
  Matching replica counts alone cannot establish zone separation.
- There is no built-in engine metrics endpoint, alerting policy, or worker
  fleet inventory.
- HTTP has no built-in authentication, authorization, or TLS. Origin ownership
  depends on the surrounding HTTP and NATS security boundary. The envelope
  origin is not bound to the request subject or authenticated principal.
- `status --all` is bounded to 128 origins and reports an aggregate consumer
  `maxDeliver` of 0 for the default unlimited `-1` consumer setting.
- The restore evidence is limited to one stopped, single-node, same-version
  NATS 2.14.6 deployment. It does not establish clustered recovery, online
  backup, cross-version compatibility, concurrent-write recovery points, or
  recovery time objectives.
