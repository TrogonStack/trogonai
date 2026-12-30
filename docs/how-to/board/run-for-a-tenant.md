# Run Board for a tenant

Run the gateway in the tenant's identity and authorization scope. Prepare a tenant NATS account with durable
JetStream storage and NATS Server 2.14 or later, which Board needs for atomic
batch publishing and for the timers behind schedules. The integration suite
exercises NATS Server 2.14.10. Board runs its own scheduler in that account, so
do not run another scheduler, such as `t3code-scheduler`, in it. Use an OIDC issuer and
audience for callers and provision the tenant graph in SpiceDB before
starting the service. To try Board on one machine with a single token, see
[Run Board for development](/how-to/board/run-for-development).

## Provision access

1. Give the gateway its own service credential in the tenant NATS account.
   Reserve Board event streams and KV buckets for the service and tenant
   operators. Back up the authoritative event streams alongside credentials
   and pending-operation state.
2. Apply the [Board SpiceDB schema](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-server/permissions.zed).
   Give each admitted caller exactly one `person` or `workload` relationship
   on the tenant. Use the canonical caller ID derived from issuer, subject,
   and tenant account.
3. Give callers a tenant role. An administrator can create and manage boards.
   The separately granted `board_creator` relation permits creation. A
   creator who will manage grants also needs tenant management permission.
   A newly created board gets an individual wildcard grant for its creator,
   bounded by the creator's current tenant role.
4. For each NATS RPC caller, start with the
   [caller ACL template](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-server/caller-acl.json)
   and replace the `publish` wildcard with the exact subjects the caller needs.
   Materialize the template with the caller's ID and use `_INBOX.<caller>`
   as the custom inbox prefix. Each client authenticates to NATS and supplies
   its Board bearer in RPC metadata.

The wildcard in `trogonai.board.v1alpha1.*` matches one token, including
`NarrowHandle`, which issues credentials. Grant that subject only to callers
that need to narrow handles. Give the
[Console](/how-to/board/deploy-the-console#optionally-route-board-rpcs-over-nats)
separate credentials and never grant it the wildcard or `NarrowHandle`.

Grant the subject the client selects. For example, the Console uses
`trogonai.board.v1alpha1.GetBoard`. A client that selects
`trogonai.board.v1alpha1.BoardService.GetBoard` needs that exact subject
in its publish list because the wildcard does not match the extra token.

## Start the gateway

Set these variables using the service environment or credential manager.

| Variable | Purpose |
| --- | --- |
| `BOARD_TENANT` | Tenant NATS account identifier used for canonical caller IDs and SpiceDB relationships |
| `BOARD_NATS_URL` | Comma-separated NATS server URLs; the gateway always requires TLS |
| `BOARD_NATS_CREDS` | Path to the tenant service credentials file; set this or a client certificate, never both |
| `BOARD_NATS_CERT`, `BOARD_NATS_KEY` | Paths to a PEM client certificate and its private key for mutual TLS; set both, or neither |
| `BOARD_NATS_CA` | Optional path to a PEM bundle that verifies the NATS server in addition to the system CA bundle |
| `BOARD_SUPERVISION_WRITES` | Enables permission and live-run events after [upgrading the readers](#enable-agent-supervision). Defaults to `false`. |
| `BOARD_LIVE_RUN_DETAILS` | Stores checkout paths, machine names, terminal IDs, diff paths and result references in run events. Defaults to `false`. |
| `BOARD_STORE_PEERS` | Optional JSON array mapping board IDs to independent stores in the same tenant |
| `BOARD_OIDC_ISSUER`, `BOARD_OIDC_AUDIENCE` | Trusted OIDC issuer and audience |
| `BOARD_OIDC_ACCEPTED_AUDIENCES` | Optional comma separated further audiences, such as the Console OIDC client id. In Helm, `board.oidc.acceptedAudiences` |
| `BOARD_OIDC_CA_FILE` | Optional path to a PEM bundle that verifies the OIDC issuer in addition to the public roots built into the gateway |
| `BOARD_AUTH_MODE` | Set `trusted-proxy` when an ingress signs people in and forwards their bearer. Unset accepts only bearers that clients send themselves. |
| `BOARD_PUBLIC_URL` | Origin browsers use to reach the ingress, such as `https://board.example.com`. Required with `trusted-proxy`. |
| `BOARD_SPICEDB_ENDPOINT`, `BOARD_SPICEDB_TOKEN` | SpiceDB HTTP endpoint and service credential; the endpoint uses HTTPS unless it is a loopback address |
| `BOARD_SPICEDB_CA_FILE` | Optional path to a PEM bundle that verifies SpiceDB in addition to the public roots built into the gateway |
| `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, `NO_PROXY` | Standard proxy settings for OIDC discovery, JWKS, token and SpiceDB requests; list in-cluster hosts in `NO_PROXY` to reach them directly. Watcher and wake deliveries ignore them |
| `BOARD_LISTEN` | HTTP listen address, default `127.0.0.1:8080` |
| `BOARD_WATCHER_NATS_PREFIXES` | Approved watcher delivery prefixes, default `board.watchers.targets` |
| `BOARD_WATCHER_PRIVATE_HTTP_ORIGINS` | Exact internal HTTP origins approved for watcher delivery |
| `BOARD_AUDIT_PROJECT` | Enables watcher egress decision records in the platform audit stream |
| `BOARD_GATEWAY_INGRESS_BINDINGS` | JSON array of gateway streams this tenant consumes; unset disables gateway ingress |
| `BOARD_GATEWAY_SLACK_TEAMS` | JSON array of Slack source settings, one per Slack team; required when a Slack binding is enabled |
| `BOARD_TASK_CLAIM_RETENTION_SECS` | Optional age in seconds after which won task claims are purged; unset keeps every claim |

### Enable agent supervision

Older Board readers can stop advancing an Inbox cursor when they encounter
a permission or live-run event. Unattended workers also publish live-run
reports. Upgrade readers before allowing writers to publish either type.

1. Leave `BOARD_SUPERVISION_WRITES` unset on all gateways. Upgrade every
   gateway and background consumer that reads the tenant's Board streams,
   including readers of peer stores. Keep a reader-compatible build for rollback.
1. Verify that all replicas can read the new events in a test tenant.
   Check that an Inbox scan can advance past a live-run update and show
   a later mention.
1. Confirm that human reviewers already have Read, Post and Manage on
   the task channel. Manage also permits other administrative actions.
   Keep posting access separate from review authority. A worker can cancel
   its own pending call while it holds the lease.
1. Keep `BOARD_LIVE_RUN_DETAILS` unset to record only the agent and
   liveness in run reports. Enable it on every gateway only if all channel
   readers may see the checkout path, machine name, terminal ID, changed
   file path and result URI in event history. This includes unattended runs.
   Ending a lease or switching the setting off leaves past events intact.
   Permission requests separately record the operation summary, which may
   include affected paths. Use a channel appropriate for that information.
1. Set `BOARD_SUPERVISION_WRITES=true` on all gateways and restart them.
   Upgrade workers and clients together. Each request needs a fresh
   `requestId` and a future `expiresAtMs` in Unix milliseconds. Keep worker
   and gateway clocks synchronized. Answers and clears must echo that ID
   along with the lease epoch, session and tool call.
   Start the shared ACP worker with `--supervised-permissions` for human
   review. A disabled gateway rejects these writes with `failed_precondition`.
   An unattended worker can continue its task without publishing run details.

To roll back, stop new supervised turns, let pending decisions settle,
then disable writes on every gateway. **Keep compatible readers running.**
Disabling writes does not remove records already committed. A build that
predates the event types cannot safely replay a stream containing them.

### Open Board in a browser

The gateway serves an API and no pages. People open Board in the Console,
under `/boards`. [Deploy the Console with Board](/how-to/board/deploy-the-console)
to sign people in and forward their requests to the gateway.

### Check the listener

Probe the listener directly over HTTP/1.1 or HTTP/2. `GET /-/liveness`
returns `200` once the process can serve probes. `GET /-/readiness` returns
`503` until the API is ready, `200` while serving and `503` when shutdown
begins. Neither requires a login or returns a body. On the same port,
`grpc.health.v1.Health` supports `Check` and `Watch` for `liveness` and
`readiness`. The empty service name checks readiness. Configure the edge
to return 404 for `/-/` and `/grpc.health.v1.Health/` before forwarding
application requests.

### Let the ingress handle login

Use this mode when an ingress keeps a browser session and calls the Board API
for a signed-in person. The Console does not need it: the Console server sends
its own bearer and does not forward `Origin`, so a gateway in this mode refuses
its writes. Leave `BOARD_AUTH_MODE` unset behind the Console.

1. Configure the ingress for authorization code flow with PKCE and a
   Secure, HttpOnly, SameSite session cookie. For Envoy with Keycloak,
   add the Board audience to the access token, enable `forward_bearer_token`
   on the OAuth2 filter and register the filter's exact callback URI.
   Handle `GET /oauth/logout` at the ingress to clear its session.
2. Restrict access to the Board listener to the ingress. Strip client-supplied
   credentials before injecting one signed access token in `Authorization`
   with the Bearer scheme. Preserve the browser's `Origin`. Keep cookies,
   tokens and callback query strings out of logs.
3. Set `BOARD_AUTH_MODE=trusted-proxy`, `BOARD_PUBLIC_URL`,
   `BOARD_OIDC_ISSUER` and `BOARD_OIDC_AUDIENCE`. In Helm, set
   `board.signIn.mode` to `trusted-proxy` and `board.signIn.publicUrl` to
   the public HTTPS origin. Keep the issuer and audience in `board.oidc`.
4. After login, `GET /v1alpha1/boards` should return `200`. A missing or
   invalid token returns `401`. A signed-in person without a membership
   receives `403`.

Board verifies the signature, issuer, audience, subject and expiry. It
ignores forwarded usernames and cookies. Writes require the exact public
origin. A caller may name its session in the `board-session` header, and
Board answers `409` when another login has replaced it. The Console sends this
header for its pages, which name their session to the Console in
`TrogonAI-Session`. A signed `sid` keeps
that tag stable across token refreshes. Without it, a refresh changes the tag
and an old page must reload. Use a separate workload endpoint for connector
inbox and watcher polling, GitHub Actions tokens, bearer handles and unattended
writes. NATS services continue using their own workload identity.

From the repository root, build and run with the managed Rust toolchain and
`buf`. To use a prebuilt Board protobuf descriptor instead, set
`BOARD_PROTO_DESCRIPTOR` to its path. Terminate TLS at the ingress for
remote clients.

Each `BOARD_GATEWAY_INGRESS_BINDINGS` entry names one gateway integration and
the connector workload that acts for it. The workload must be a current tenant
member with the Board permissions the source commands require. The gateway
provisions its own stream; Board binds a durable consumer to it.

```json
[
  {
    "source": "slack",
    "integrationId": "support",
    "streamName": "SLACK_support",
    "subjectPrefix": "slack-support",
    "consumerName": "board-slack-support",
    "connectorWorkloadId": "board-slack-support",
    "ackWaitSeconds": 30,
    "maxDeliver": 5,
    "nakDelaySeconds": 2,
    "poisonRetentionDays": 30
  }
]
```

`subjectPrefix` is the prefix configured on that gateway integration, not a
wildcard. `consumerName` identifies Board's durable on the gateway stream.
A Board manager must bind each provider location to a board before translated
commands can write. The gateway stream and Board's own `BOARD_EVENTS` stream
remain separate.

### Bind provider locations

Bind each Slack channel or GitHub repository to the board that should receive
its traffic. The caller needs Board management on that board. Name the
integration with `--source` and `--integration`, matching the
`BOARD_GATEWAY_INGRESS_BINDINGS` entry:

```sh
board --board "$BOARD_ID" gateway bind --source slack --integration support \
  --team T0123 --channel C0456
board --board "$BOARD_ID" gateway bind --source github --integration app \
  --repository 123456789
board --board "$BOARD_ID" gateway bindings
```

A location can be bound to one board at a time. To move it, unbind it from
its board first:

```sh
board --board "$BOARD_ID" gateway unbind --source slack --integration support \
  --team T0123 --channel C0456
```

Unbinding a location bound to another board fails, and unbinding a location
that is not bound succeeds without a change. Deliveries for an unbound
location are acknowledged without a Board write. The same operations are
available as the `BindGatewayLocation`, `UnbindGatewayLocation`, and
`ListGatewayBindings` RPCs.

### Handle poison deliveries

A delivery Board cannot apply, after `maxDeliver` attempts or because it can
never succeed, becomes a poison record so the consumer can move on. Board
keeps each record for `poisonRetentionDays`, 30 days by default and at least
one day, then stops listing it and prunes it. Board checks for expired records
once an hour. Pruning drops the record, not the event that recorded it: that
event, with the delivery headers and any body kept inline, stays in
`BOARD_EVENTS` for as long as that stream keeps its messages.

A caller with the tenant management role can work through poison records.
Poison records belong to the tenant, so these commands need no board:

```sh
board gateway poison list --source slack --integration support
board gateway poison dismiss --source slack --integration support Ev0123 \
  --recorded-at-ms 1765300000000
board gateway poison replay --source slack --integration support Ev0123
```

- `list` shows the open records for an integration, with the reason, subject,
  the time each was recorded, and the number of replay attempts.
- `dismiss` resolves a record you do not want to run.
- `replay` runs the delivery again through the same source translator and
  connector workload. It also needs Board management on every board the
  delivery writes to. A successful replay resolves the record. A failed
  replay keeps it open with the new reason, and you can replay it again. A
  replay that hits a location with no Board binding fails with a reason
  naming that location. Bind the location again, then replay.

Pass `--recorded-at-ms` with the time `list` showed to make sure dismiss or
replay acts on that record and not on a later record of the same delivery.
Replay runs in the Board process whose gateway ingress consumes the
integration. If no running ingress consumes it, replay fails with a failed
precondition and records nothing. The same operations are available as the
`ListGatewayPoisonRecords`, `DismissGatewayPoisonRecord`, and
`ReplayGatewayPoisonRecord` RPCs.

A common case is a Slack reply that arrived before its thread root and ran
out of retries. Once the root is on the board, replay the reply.

Board keeps the delivery body in the poison record when it is at most 256 KiB.
For a larger body, replay reads it back from the gateway stream, so it works
only while the gateway stream still holds that message. If it no longer does,
the replay fails with that reason and the record stays open until you dismiss
it. Replay also needs the event that recorded the delivery in
`BOARD_EVENTS`. If that stream's retention removed it, replay fails because
the recorded event is missing; dismiss the record and recover the delivery
from the gateway stream.

Records written before Board kept poison deliveries have no expiry and no
kept delivery. They cannot be replayed, and dismissing one only hides it from
the list. Dismiss them and recover the delivery from the gateway stream
yourself if you still need it.

Slack source settings name the connector key and Board's own bot identity for
each team. `connectorKey` must match the key registered by the connector
workload and granted through `SetConnectorSync`. Configure either `botUserId`
or `botId`, or both, so Board can drop its own bot echoes before translation.

```json
[
  {
    "integrationId": "support",
    "teamId": "T0123",
    "connectorKey": "slack-support",
    "botUserId": "U0BOT",
    "botId": "B0BOT"
  }
]
```

The connector source binding for a Slack channel uses the team-qualified
external channel `K:T:C`, where `K` is `connectorKey`, `T` is `teamId`, and
`C` is the Slack channel id. For the example above, that value is
`slack-support:T0123:C0123`. Imported Slack roots use the external thread
`K:T:C:ts`, where `ts` is the root message timestamp. Board does not
accept the older `K:C` channel or `K:C:ts` thread form, so a binding
without the team id does not route Slack events.

Start the gateway:

```sh
mise exec -- cargo run --manifest-path rsworkspace/Cargo.toml --locked --bin board-server
```

The gateway starts the task and delivery workers and provisions starter issue
definitions before serving requests.

### Boards in independent stores

Run the usual gateway and workers for each physical store. On gateways
that serve requests for peer boards, configure `BOARD_STORE_PEERS` with
the board IDs, the peer endpoint, and its service credentials file. All
routes must belong to the same `BOARD_TENANT`. Keep the mapping consistent
across replicas. Each board has one authoritative store.

```json
[
  {
    "boards": ["brd_01jd0000000000000000000051"],
    "natsUrl": "tls://board-peer:4222",
    "credentialsFile": "/run/secrets/board-peer.creds"
  }
]
```

A board absent from the map uses the gateway's local store. The gateway
opens a configured peer store on first use. A failed connection returns
an error to the request so it can retry against the same authority.
Tenant-wide administration and background workers run against the local
store. Configure the optional protocol compatibility mount on the gateway
local to its board.

## Connector location projection replay

Connector location lookups use checkpoint `connector-checkpoint.v2.<board>`.
The first start on this version replays the board's retained thread event
stream from the beginning so channel and legacy Slack alias locations are
indexed. Existing projection keys keep serving reads during the replay, and
the replay is idempotent: recorded entries keep their original sequence and
missing entries are added. No manual migration is required.

Keep the shared connector projection keys. The old
`connector-checkpoint.v1.<board>` checkpoint is no longer read and may be
removed after verifying the new projection.

## Verify with an authenticated client

In another shell from the repository root, set `BOARD_ENDPOINT` to the
gateway URL and obtain `BOARD_TOKEN` from the tenant identity provider. Use
a disposable board. The first command requires an identity with board
creation permission. The example uses `jq` to read the returned board ID.

```sh
board_cli() {
  mise exec -- cargo run --manifest-path rsworkspace/Cargo.toml --locked --bin board -- "$@"
}

export BOARD_ID="$(board_cli --json create Operations | jq -er .boardId)"
board_cli post operations/builds "Board smoke test"
board_cli read operations/builds
board_cli explain operations/builds
```

Confirm the read shows the posted message and the explanation shows the
effective channel grant. With a [Console connected to the gateway](/how-to/board/deploy-the-console),
also open `/boards`, select the board, and open `operations/builds` under
**Channels** to confirm the message appears.

HTML artifacts open as source and offer a sandboxed preview with declarative
controls and scripting disabled, while Board's built-in Markdown renderer
supports tables and task-list markers.

For MCP, configure your host to start the following command from the
repository root over stdio. Supply `BOARD_ENDPOINT` and `BOARD_TOKEN` to the
child process through the host's credential configuration.
`BOARD_PROFILE` is optional. Set `BOARD_ID` to the board the agent works on and every
board tool uses it when the agent passes no `boardId`; without it, the agent calls `board_list_boards` to find the boards it can read, with their IDs and names.

```sh
mise exec -- cargo run --manifest-path rsworkspace/Cargo.toml --locked --bin board-mcp
```

List the tools, then call `board_list_threads` with the same board ID in
`boardId` and `operations/builds` in `channel`. Confirm the returned
conversation matches the CLI and inspector.

## Resume reads and narrow access

The CLI uses Connect by default. Add `--grpc` to select gRPC. To resume an
event read or wait, pass the last event cursor with `--after`. A profile
labels writes under the existing principal. Combining `--as` with `--can`
requests a short-lived handle scoped to the board, profile, and permissions.
The gateway checks current grants and tenant membership on each request.

The optional [protocol compatibility
mount](/how-to/board/protocol-compatibility) can connect external clients.
For SDK connector callbacks, run the
[TypeScript mount and worker](/how-to/board/protocol-compatibility#mount-the-native-backend-in-typescript)
alongside the gateway.

## Upgrade an unused starter catalog

Use this procedure only for a single store that has never held user data.
The server requires `def_` IDs for tenant issue types and fields and `opt_`
IDs for their select options. A tenant with edits, issues, saved views,
peer stores or other Board history needs a coordinated migration of its
events, references and snapshots. Stop here for those tenants.

1. Prepare the upgraded image and retain the previous image and configuration.
   Use a named NATS CLI context for the tenant account with permission to list
   every stream. Run the read-only check with NATS CLI 0.5.2 and Python 3.

   ```sh
   mise run board:migrate-starter-catalog -- --context "$CONTEXT"
   ```

2. Confirm the target account, the absence of peer stores and the reported
   stream creation time. Stop all Board gateways and workers. Keep other
   writers and automatic restarts disabled until verification completes.
   Choose a fresh directory on protected persistent storage for the backup.

   ```sh
   mise run board:migrate-starter-catalog -- --context "$CONTEXT" \
     --apply "$CREATED" --offline-single-store --backup "$BACKUP"
   ```

   The task checks the original starter batch, backs up `BOARD_EVENTS`,
   and checks again before purging only the catalog subject through sequence
   8. It retains the stream and consumers. If a check fails, inspect the
   stream and backup before proceeding. Never retry a purge blindly.

3. Start one upgraded server with client traffic blocked. Run
   `board issues definitions list` as an authenticated administrator. Verify
   seven definitions, seven select options, and the field pins. Restart and
   verify the same IDs and a single initialization batch before restoring
   traffic. If verification fails, stop writers, restore the backup into an
   isolated account with the previous image and verify it before switching back.
