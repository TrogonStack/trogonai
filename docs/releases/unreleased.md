# Unreleased

Changes merged to `main` that no versioned release note covers yet. Each entry
moves into the note of the release that first ships it.

## Sandbox egress refuses opaque tunnels by default

**Breaking, security.** A `user_defined` network policy that does not set
`opaque_tunnels` now refuses opaque tunnels. Before, it allowed them.

An opaque tunnel is a connection the egress proxy would carry without reading
it: one it neither terminates as TLS nor parses as HTTP. That covers raw bytes
written after an explicit-proxy `CONNECT`, an SSH session or a database wire
protocol, every SOCKS5 tunnel, and a TLS connection to a `pass_through` rule
that the proxy does not terminate. Allowing them by default let a sandboxed
process write arbitrary bytes, a secret sentinel included, to any allowed host
and port without the proxy inspecting them. With `refuse`, the proxy closes
such a connection with `403` (or a SOCKS general failure) and records an
`opaque_tunnel_refused` violation, so every byte that leaves is one it
inspected.

What changes:

- `OpaqueTunnelPolicy::default()` is `Refuse`, and a policy that omits
  `opaque_tunnels` reads as `"refuse"`.
- The field is now always serialized. A writer on this version never omits
  it, so an older reader that took an absent field to mean `allow` cannot widen
  a policy written by a newer one.
- `allow_all` and `deny_all` are unchanged.

Migration:

- Only traffic the proxy reads still flows by default: plain HTTP sent to the
  explicit proxy listener, and TLS the proxy terminates (a `transform` or
  `forward` rule, a secret binding for the host, or terminate-all with the
  sandbox CA trusted by the client). HTTPS relayed untouched to a
  `pass_through` host or an allow range, any connection on the transparent
  listener that is not terminated (plain HTTP included), SOCKS5, SSH and other
  non-HTTP protocols need `"opaque_tunnels": "allow"` in the `user_defined`
  policy.
- The E2B, Daytona and Vercel workers cannot enforce a refusal, so they reject
  a policy that refuses opaque tunnels with `InvalidNetworkPolicy`. A
  `user_defined` policy sent to them must now say `"opaque_tunnels": "allow"`.
- A stored policy written before this change without the field reads as
  `refuse` when it is loaded again.
- The broker's operation fingerprint covers the serialized request, so an
  operation id first submitted before the upgrade and retried after it with a
  `user_defined` policy is reported as a different request.
- `allowListPolicy` in `@trogonai/sandbox-ws-client` builds pass-through host
  rules, so allow-listed hosts now carry only TLS and HTTP. A raw
  `user_defined` policy can set `opaque_tunnels: 'allow'`.
- The `trogon-sandbox-policy-exec` settings key `refuseOpaqueTunnels` keeps its
  own default (`false`), which it writes into the policy explicitly.

## Board public API moves to v1alpha1

**Breaking, API.** Rebuild Board clients and the server together. The public
contract lives at `proto/trogonai/board/v1alpha1/board.proto`. The server
does not accept requests on the previous API routes.

- Import `board_client::trogonai::board::v1alpha1::*` in Rust.
- Send native REST requests to `/v1alpha1/`, for example `GET /v1alpha1/boards`.
- Use `trogonai.board.v1alpha1.BoardService` for ConnectRPC and gRPC.
  Generated OpenAPI schemas use the `trogonai.board.v1alpha1` package.
- Update NATS RPC callers and gateway permissions for
  `trogonai.board.v1alpha1.*`. Event, schema, snapshot, and watcher subjects
  keep the `trogonai.board.v1` namespace.
- Use `iss_` IDs for issues and `tsk_` IDs for tasks. Use the `threadId`
  returned on each resource to open its discussion. Deployments with
  hyphenated or shared resource IDs need a data migration before upgrading.
  No migration is included.

### Moving from the old `board.v1` storage namespace

The following reset applies only to disposable pre-release installations
using the old storage namespace. It deletes Board data.

- Start from fresh Board JetStream state. Stop Board, then delete the
  `BOARD_EVENTS`, `BOARD_SCHEMAS`, `BOARD_WATCHER_DLQ`,
  `BOARD_PULL_WATCHERS`, and `BOARD_SCOPED_SCHEMAS` streams and every
  Board-owned KV bucket or object store in the tenant account, including
  `board-snapshots` and the lookup, attachment, and task projection stores.
  Restart Board to reprovision them.
- Do not recreate only `BOARD_EVENTS`: an existing stream with the old
  subjects makes `Store::open` fail, and retaining checkpoint buckets across
  a replacement stream can skip new events. No old `board.v1` subjects or
  grants are retained, and no migration is provided for data written under
  them.

## Board schedules ring through the scheduler

**Operations.** Board now runs the scheduler and reacts to stored events. Before,
it listed every timer and looked for new events each second, and left short-lived
consumers with random names on the broker while it was idle.

- Board needs NATS Server 2.14 or later. It stops at startup on an older server.
- Board creates the `BOARD_SCHEDULE_DUE` stream, the `BOARD_SCHEDULER_LEASE`
  bucket, the scheduler's own streams and buckets, and the durable consumers
  `board_schedule_arm`, `board_schedule_due` and `board_watchers`.
- Do not run another scheduler in a tenant's Board account.
- Pending schedules carry over. A schedule that fell due while Board was down is
  delivered late, whatever the delay.
- Watcher deliveries start when an event is stored. A watcher whose owner
  regained access continues within 30 seconds.
- Reads that open a consumer delete it when they finish. NATS Server 2.15 allows
  1000 consumers on a stream, and a Board working through a backlog reached that
  and stopped delivering for a minute.
- The scheduler no longer retries a schedule that was removed before it processed
  it. Enough of those kept every later alarm from ringing.
- After a crash, another Board process takes over within about 35 seconds. An
  alarm set in the moment of the crash can ring about two minutes late.
