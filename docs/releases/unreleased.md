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

## Agent Vault contacts have structured addresses, forms can be submitted, and replacement cards are verified

**Breaking, unreleased feature.** The contact address is now address lines,
locality, region, postal code and an ISO 3166-1 alpha-2 country, replacing the
single free-form `address` field of `AddContact`, `ItemView` and the trusted
fill request. The trusted-fill worker fills the matching autocomplete fields.

A contact use request can set `submit` (default false). The worker presses
Enter in the form that holds the filled fields only when it is set, and the
attempt and history record it. A login use always signs in, so `submit` is
refused for any use that is not a contact fill.

A replacement card is now verified with the payment processor before it takes
over. A declined card records a typed failure reason, the previous card stays
in use, and the console shows the outcome. The Stripe adapter verifies with a
SetupIntent confirmation, including for a card's first capture.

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

## An Agent Vault secret can be added to a running sandbox

The egress proxy can add a masked binding to a lease that is already running. With the `vault-binding` feature, it
answers the Agent Vault's `agent_vault.processor.sandbox_binding.Bind` request for its own session: it reads the secret
through the secret store, registers a sentinel for it once per idempotency key, and replies with its lease id. The
sandbox never sees the value. The binding applies to connections and requests opened after it.

The egress proxy daemon serves this when `EGRESS_PROXY_VAULT_BINDING_NATS_URL` and the rest of the
`EGRESS_PROXY_VAULT_BINDING_*` variables are set, in a build with the `vault-binding` feature (off by default). A
partial configuration, or a build without the feature, fails at start instead of skipping it. A command started in a
lease after a bind gets `<variable>=<sentinel>` in its environment, from a new
`sandbox.egress.runtime_env.{lease_id}` request that carries sentinels only; a process already running does not see it.
That subject is restricted like the other `sandbox.egress.*` subjects.

Every Docker worker command path (synchronous, detached, supervised and terminal) and the subprocess worker terminal ask
for it through one shared helper, `RuntimeEnvironmentSource`. Paths with no proxy daemon that serves the subject do not
ask; the egress proxy README lists them.

The subprocess worker starts each lease's proxy daemon with the vault responder when it is run with
`--vault-binding-nats-url` (`SANDBOX_VAULT_BINDING_NATS_URL`), `--vault-binding-openbao-addr` and
`--vault-binding-openbao-token-env`, which names the worker variable holding the OpenBao token. The token reaches the
daemon through its environment only. A lease opts in with `spec.vault_binding.session_id` and
`spec.vault_binding.inject_hosts`. The contract rejects the former vault environment keys, empty destinations
and destinations outside the lease's network policy. Commands cannot change the session or the allowed hosts.
Upgrade brokers and workers before enabling clients that send this field. Older decoders can ignore it.

A path that cannot have the proxy substitute the secret now refuses such a lease with a typed error instead of running
it without the binding. The broker infers that a vault binding needs secret substitution and TLS interception, so
no worker that lacks them is offered the lease (`NoWorkerSatisfiesCapabilities`). Policy exec and the actor agent
still reject the retired keys with `RuntimeError::VaultBindingUnsupported` and HTTP 422 respectively. Proxmox, Firecracker and
the Kubernetes, Modal, Daytona, E2B, Vercel, Fly, Azure Container Apps, KubeVirt, Hyperlight, V8 Wasm, wasmCloud and
Docker Sandboxes workers (`ProviderError::VaultBindingUnsupported`) refuse it themselves, and so do the Agent37, Celesto, Darwin, Instabox, Memory, Space and Substrate workers and the targeted dispatch of Azure Container Apps, KubeVirt and wasmCloud, each before any backend call. The error names the provider
and the reason, never a key value.

The Docker worker takes the same `--vault-binding-*` flags and starts each lease's egress sidecar with the vault
responder for a lease with `spec.vault_binding`, so the sentinels its commands ask for are answered. It refuses such
a lease when it has no configuration or the lease has no sidecar. The stock egress proxy and subprocess worker images
now build the proxy daemon with the `vault-binding` feature; it stays inactive unless `EGRESS_PROXY_VAULT_BINDING_NATS_URL`
is set.

A lease that asks for a vault binding now gets the egress proxy CA provisioned and trusted even when none of its rules
transforms traffic. Before, a vault-only lease relayed HTTPS untouched and the inject host received the sentinel. The
Docker worker, the subprocess worker and the Windows worker do this; the proxy terminates TLS only at the inject hosts,
other hosts still receive the sentinel, and plaintext HTTP is never substituted. An inject host must be a domain name
covered by a policy rule, because the proxy decides from the TLS server name. A live Docker test now proves it over
HTTPS against two upstreams.

The egress proxy daemon reads `EGRESS_PROXY_UPSTREAM_CA_FILES`, a comma-separated list of PEM files it also trusts when
verifying an upstream it re-encrypts to, and fails at start when one is unreadable. The Docker provider sets it with
`LocalDockerProvider::with_upstream_ca_file`, which mounts the file read-only into each sidecar; unset, nothing changes.

A bind request now carries the secret version and the proxy reads exactly that version instead of scanning for the
newest one.

The Windows worker takes the same `--vault-binding-*` flags and starts its fenced lease proxy with the vault responder
for a lease with a fenced `UserDefined` network policy, and refuses a vault lease it cannot serve that way. It has no
terminal path to inject a sentinel into and does not advertise secret substitution, so the broker does not route a vault
lease to it.

## Connector control can read project roles from the membership projection

`trogon-connector-control` has a `RoleReader`, `KvProjectRoleReader`, over the `PROJECT_MEMBERSHIPS` bucket that the
project membership service maintains (ADR 0120). It serves a snapshot that a background task refreshes (every second by
default) and answers "unavailable" once the snapshot is older than the maximum age (five seconds by default), so an
unreachable bucket never extends a role.

For an action on a project, an `administrator` gets `ProjectAdmin` and `ProjectAccess` on that project, and a `member`
gets `ProjectAccess`. No role, or a value that is not exactly one of the two, gives nothing. Platform and catalog
actions are never granted from project roles. The existing tenant, principal and project checks run first and are
unchanged.

Nothing in this repository builds a production Connector control authority yet, so the reader is not wired into a
binary. The bucket name, key encoding and value parsing moved into `trogon-project-membership-domain`, and the Agent
Vault service and the membership projector use them without any change in behavior.
