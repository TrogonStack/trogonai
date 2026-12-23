# Run Board for a tenant

Run the gateway in the tenant's identity and authorization scope. Prepare a tenant NATS account with durable
JetStream storage and a server that supports atomic batch publishing. The
integration suite exercises NATS Server 2.14.10. Use an OIDC issuer and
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
4. If clients use NATS RPC, materialize the
   [caller ACL template](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-server/caller-acl.json)
   for each caller and use `_INBOX.<caller>` as the custom inbox prefix. The
   client supplies its Board bearer in RPC metadata as well as authenticating
   to NATS.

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
| `BOARD_AUTH_MODE` | Set `trusted-proxy` for ingress login or `oidc` for Board login. Unset keeps automatic detection of Board login from its client settings. |
| `BOARD_PUBLIC_URL` | Origin browsers use to reach the gateway, such as `https://board.example.com`. Sign-in also requires the `board` dashboard opt-in. |
| `BOARD_OIDC_CLIENT_ID` | OIDC client ID the gateway signs browsers in with |
| `BOARD_OIDC_CLIENT_SECRET_FILE` | Path to a file holding that client's secret |
| `BOARD_OIDC_TOKEN_AUTH_METHOD` | Optional `client_secret_basic` or `client_secret_post`, to match how the client is registered. The gateway checks it against the issuer during background sign-in discovery: when the issuer does not advertise it, the gateway logs an error and browser sign-in stays unavailable (`503`) until the setting is fixed and the gateway restarts, while bearer requests keep being served. Unset uses `client_secret_basic` when the issuer advertises it, otherwise `client_secret_post` |
| `BOARD_SESSION_LIFETIME_SECS` | Optional absolute browser session lifetime, default `28800` (8 hours), from `300` to `604800` |
| `BOARD_BROWSER_TOKEN_ENTRY` | Local development only: `local-development` shows a pasted-token field in the pages when browser sign-in is off; unset by default, any other non-empty value stops startup |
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

### Sign in from a browser

To serve only Board, save the following as `dashboard.toml`. It enables the
issue UI, inspector and their assets. The separate Console stays off with
this same file or its default configuration.

```toml
kind = "DashboardFeatures"

[spec]
enabled = ["board"]
```

Pass `--dashboard-config dashboard.toml` to `board-server`. Omitting the
flag or setting `enabled = []` keeps the browser routes off.
An unreadable file, unknown name, duplicate entry or malformed configuration
stops startup.
Restart after changing the list. Authenticated service APIs and operational
checks remain available with the dashboard off.

Probe the listener directly over HTTP/1.1 or HTTP/2. `GET /-/liveness`
returns `200` once the process can serve probes. `GET /-/readiness` returns
`503` until the API is ready, `200` while serving and `503` when shutdown
begins. Neither requires a login or returns a body. On the same port,
`grpc.health.v1.Health` supports `Check` and `Watch` for `liveness` and
`readiness`. The empty service name checks readiness. Configure the edge
to return 404 for `/-/` and `/grpc.health.v1.Health/` before forwarding
application requests.

After signing in, request `GET /api/capabilities` on the Board origin to
verify the enabled modules. This response lists only Board. Disabling Board
removes its session and login endpoints and stops accepting Board session
cookies. An ingress configured to verify proxy credentials still protects
the service API.

Choose which service runs the OIDC flow. Both modes use the issuer, subject
and tenant to identify the person. SpiceDB checks their permissions on each
request.

#### Let the ingress handle login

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
   Leave the client ID, secret, token authentication method, session lifetime
   and local token entry unset.
4. Check `GET /.well-known/trogonai-authentication`. Expect
   `spec.session.kind` to be `external` and the method to be `trusted-proxy`.
   After login, `GET /auth/session` should return `200` with `external: true`.
   A missing or invalid token returns `401`. A signed-in person without a
   membership receives `403` from `GET /v1alpha1/boards`.

Board verifies the signature, issuer, audience, subject and expiry. It
ignores forwarded usernames and local session cookies in this mode. Writes
require the exact public origin. A signed `sid` keeps the page bound to one
login across token refreshes. Without it, refresh changes the session tag
and an old page must reload. Use a separate workload endpoint for connector
inbox and watcher polling, GitHub Actions tokens, bearer handles and unattended
writes. NATS services continue using their own workload identity.

#### Let Board handle login

The issue UI and inspector sign people in through the gateway. The gateway
runs the OIDC authorization code flow with PKCE as a confidential client, then
keeps an opaque session for the browser in an HttpOnly cookie. Tokens never
reach page scripts. Browser sign-in is off until `BOARD_PUBLIC_URL`,
`BOARD_OIDC_CLIENT_ID`, and `BOARD_OIDC_CLIENT_SECRET_FILE` are all set; the
gateway refuses to start with only some of them.

1. Register a confidential client at the issuer named by `BOARD_OIDC_ISSUER`.
   Set its redirect URI to `BOARD_PUBLIC_URL` with any trailing slash removed,
   followed by `/auth/callback`, such as
   `https://board.example.com/auth/callback`. The gateway logs the exact URI
   once sign-in is ready. Allow the `authorization_code` grant.
2. Make sure the issuer's discovery document lists `S256` in
   `code_challenge_methods_supported` and `client_secret_basic` or
   `client_secret_post` in `token_endpoint_auth_methods_supported`. The
   gateway refuses an issuer without them: it logs an error and leaves browser
   sign-in unavailable until the configuration is fixed and the gateway
   restarts. An issuer that omits
   `token_endpoint_auth_methods_supported` is treated as supporting
   `client_secret_basic`, the default RFC 8414 defines. When the client is
   registered for one method only, set `BOARD_OIDC_TOKEN_AUTH_METHOD` to it;
   otherwise the gateway prefers `client_secret_basic` whenever the issuer
   advertises it.
3. Write the client secret to a file only the gateway can read and point
   `BOARD_OIDC_CLIENT_SECRET_FILE` at it.

The gateway requests `openid`, plus `profile` and `email` when the issuer
advertises them. The ID token must carry `sub`, and its audience must include
the client ID. `preferred_username`, `email`, or `name` only label the
session in the page. A signed-in person gets the same canonical caller ID,
derived from issuer, subject, and tenant, as a bearer for the same subject,
so the same SpiceDB relationships apply.

Missing or invalid sign-in settings and an unreadable client secret file stop
the gateway at startup. The gateway starts answering probes while it connects
to NATS and reads the discovery document of `BOARD_OIDC_ISSUER` for bearer
verification. It exits if either step fails. Once the
gateway serves bearer requests, it reaches the issuer for sign-in discovery
and its key set, and opens the session buckets, in the background, retrying
with backoff up to a minute between attempts. Until setup completes,
`GET /auth/login`, `GET /auth/callback`, `GET /auth/session` and same-origin
`POST /auth/logout` return `503` with `Retry-After`. Requests that rely on a
session cookie are also unavailable.

When browser sign-in is configured, `GET /.well-known/trogonai-authentication`
and its alias `GET /auth/config` serve public configuration even during setup.
A `200` from either endpoint only confirms that the configuration is available.
While setup is pending, `scopeSource` is `required` and `scopes` lists `openid`.
Once setup completes, `scopeSource` is `effective` and `scopes` lists the
scopes Board requests at login. To check browser sign-in without logging in, send
`GET /auth/session` without cookies. A ready gateway returns `401` for this
anonymous request. A gateway with browser sign-in disabled returns `404`.

Sessions and in-progress sign-ins live in the `board-browser-sessions` and
`board-sign-in-transactions` KV buckets in the tenant account; the service
credential needs permission to create them. A session ends at its absolute
lifetime or when the person signs out. Requests that carry an
`Authorization` header keep using the bearer and ignore the cookie. Requests
that change state with the session cookie must send an `Origin` equal to
`BOARD_PUBLIC_URL`. Serve the gateway over HTTPS at that origin, because the
session cookie is `Secure`.

Without browser sign-in, the issue UI and inspector offer no browser access
and say that browser access requires sign-in. Bearer clients such as
`board_cli` are unaffected.

For local development only, set `BOARD_BROWSER_TOKEN_ENTRY=local-development`
on a gateway without browser sign-in. The pages then show an access token
field labeled "Local development only" and send what you paste as a bearer
token. The page keeps it in memory only, so a reload asks for it again. Any
other non-empty value stops the gateway at startup. When browser sign-in is
configured, sign-in wins: the field never appears, the gateway logs that the
setting is ignored, and the browser never sends an `Authorization` header.
[ADR#0018](../../adr/0018-connectrpc-gateway-for-browser-product-surfaces.md)
bounds this exception; do not set it on a deployed gateway.

Inbox routes for connector workloads accept only bearer tokens, never the
session cookie, because claiming inbox work changes state on a `GET`.

With the Board dashboard enabled, direct login uses these routes.

| Route | Purpose |
| --- | --- |
| `GET /auth/login` | Starts sign-in; `return_to` names a same-origin path to land on, default `/board` |
| `GET /auth/callback` | Redirect URI the issuer returns to |
| `GET /auth/session` | Signed-in identity, or `401` without a session. Without browser sign-in, `404` with `{"tokenEntry": true}` or `false` |
| `GET /api/capabilities` | Enabled Board modules for an authenticated browser session. Also available with a verified proxy token in trusted proxy mode. |
| `POST /auth/logout` | Ends the session |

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

To serve the [browser UI](#sign-in-from-a-browser), run the gateway with
your dashboard file. For API-only operation, omit `-- --dashboard-config dashboard.toml`.

```sh
mise exec -- cargo run --manifest-path rsworkspace/Cargo.toml --locked --bin board-server -- --dashboard-config dashboard.toml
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
effective channel grant. That CLI check is the verification for a deployment
that accepts bearer tokens only. With [browser sign-in](#sign-in-from-a-browser)
enabled, also open `/board/inspect` on the same gateway, sign in, connect with
the board ID, and open `operations/builds` to confirm the message appears.
Open `/board` to create and triage issues.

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
