---
title: Board RPC over HTTPS and NATS
description: How the Console forwards Board RPCs over NATS and what direct browser subscriptions would require.
---

# Board RPC over HTTPS and NATS

The Console server can forward Board RPCs over NATS using
`@trogonstack/connect-nats`. The browser still calls the Console over
HTTPS. Direct browser NATS and shared dashboard subscriptions remain
proposals.

Consider a dashboard that loads a board and shows a gateway's status.
`GetBoard` answers one person's question about the channels they can see.
A gateway status change can reach every authorized viewer from one
publication. These operations can share a NATS connection while keeping
different delivery and authorization rules.

## What the Console can do today

[Board](../../architecture/board.md) already exposes ConnectRPC and NATS
RPC. Both reach the same Rust Board handlers. For example, the Connect path
`/trogonai.board.v1alpha1.BoardService/GetBoard` and the NATS subject
`trogonai.board.v1alpha1.GetBoard` take the same protobuf request.

The Console server checks the browser session and supplies the caller's
bearer token. Operators can [enable NATS for unary Board RPCs](../../how-to/board/deploy-the-console.md#optionally-route-board-rpcs-over-nats)
and opt into `Tail` separately. REST and the terminal WebSocket continue
to use the Board gateway. A failed NATS call never triggers an HTTP retry.

[ADR 0018](../../adr/0018-connectrpc-gateway-for-browser-product-surfaces.md)
requires browser access through the gateway.
[ADR 0019](../../adr/0019-console-webapp-stack.md) builds on that decision.
Direct browser NATS would need an explicit change to that policy and a
secure way to bind each request to the signed-in caller. The existing NATS
service alone does not provide that browser path.

## One RPC client, two transports

The browser's `BoardClient` uses the same generated service descriptor
regardless of the Console server's upstream transport. In this example,
`httpOptions` includes the same-origin fetch and session interceptors.

```ts
import { createClient } from '@connectrpc/connect'
import { createConnectTransport } from '@connectrpc/connect-web'
import { board } from '@trogonai/proto'

const client = createClient(board.BoardService, createConnectTransport(httpOptions))
```

A trusted TypeScript service can also call Board directly. It supplies an
authenticated NATS connection, a private inbox prefix and the caller's
authorization header on each RPC. The broker must restrict access to
requests carrying that header to trusted Board responders.

```ts
import { createClient } from '@connectrpc/connect'
import { board } from '@trogonai/proto'
import { createNatsTransport } from '@trogonstack/connect-nats'

const transport = createNatsTransport({
  connection,
  inboxPrefix,
  allowedHeaders: ['authorization'],
  selectSubject(method, subjects) {
    if (subjects.length === 1) return undefined
    return `${method.parent.file.proto.package}.${method.name}`
  },
})
const natsClient = createClient(board.BoardService, transport)
const snapshot = await natsClient.getBoard({ boardId }, { headers: { authorization } })
```

| Package | Responsibility |
| --- | --- |
| Existing `@trogonai/proto` | Generated protobuf messages and service descriptors |
| Existing `@connectrpc/connect` | Typed client, `Transport`, call options, interceptor contracts and `ConnectError` |
| Existing `@connectrpc/connect-web` | Connect protocol over HTTP in the browser |
| Existing `@trogonstack/connect-nats` | Connect `Transport`, native NATS responders and HTTP routes for ConnectRPC and gRPC |
| Proposed `@trogonai/nats` | Native subscriptions, publishing and access to NATS messages for application events |

### What the package maps automatically

A Connect client passes a protobuf method descriptor to `unary()` or
`stream()`. A gRPC adapter can look up the same descriptor by the full
RPC path, such as `/example.echo.v1.EchoService/Say`, in its registered
services. A path alone cannot tell the adapter how to decode a message.

Both paths use `method.input` and `method.output` for the codecs,
`method.methodKind` to identify streams and `method.name` for the original
RPC spelling. The adapter maps metadata, deadlines, status and errors
at the protocol boundary. NATS carries native requests and replies.
Existing Connect and gRPC clients keep calling Board's HTTP endpoints.
Existing NATS clients keep their subjects and reply inboxes. These paths
already reach the same handlers. If an HTTP endpoint forwards an RPC over
NATS, it translates the result back into the caller's protocol. A stock
gRPC client still needs a gRPC endpoint. Only a client opting into direct
NATS needs a NATS transport.

The package has no domain registry, event API, authentication flow or
per-method completion callbacks. It can read optional
[NATS micro options](https://github.com/TrogonStack/trogon-proto/blob/main/proto/trogon/nats/micro/v1alpha1/options.proto)
using its own generated extensions and `@bufbuild/protobuf`. Read the
service option on `method.parent` and the method option on `method`.
`service.content_type` restricts the encoding. Discovery metadata stays
independent of routing.

### Choose a subject without changing the RPC

Each call publishes once. A service lists allowed layouts in
`subject_layouts`. A method can replace them with literal
`endpoint_subjects`. For example, the same `Say` RPC can use any of these
routes.

| Routing choice | Resulting request subject |
| --- | --- |
| `SUBJECT_LAYOUT_PREFIX_SERVICE_METHOD` with configured prefix `api.v1` | `api.v1.EchoService.Say` |
| `SUBJECT_LAYOUT_PACKAGE_METHOD` | `example.echo.v1.Say` |
| `endpoint_subjects: ["echo.say"]` on the method under either layout | `echo.say` |

```protobuf
rpc Say(SayRequest) returns (SayResponse) {
  option (trogon.nats.micro.v1alpha1.method) = {
    endpoint_subjects: ["echo.say"]
  };
}
```

A nonempty method list replaces all derived routes. An omitted or empty
method list inherits the service layouts. An omitted or empty service list
or `SUBJECT_LAYOUT_UNSPECIFIED` uses the deployment's convention.
TrogonAI uses [ADR 0016](../../adr/0016-protobuf-rpc-over-nats-micro-binding.md)
for that fallback.

The `NATS_RPC_SUBJECTS` Buf rule checks each layout and literal subject.
The server subscribes once to each distinct subject for the method.
Clients use a sole route automatically. When several remain, the client
must choose one by value before publishing. Order carries no priority.

For example, during a migration a method can declare
`["echo.say", "legacy.echo.say"]`. Both subjects reach the same handler.
New clients can select `echo.say` while old clients continue to publish
to `legacy.echo.say`. Grant access to each active subject.

Validate the **resolved** subject on both ends. TrogonAI's subject validator
requires 2 to 16 tokens and at most 256 bytes. These are local limits. Use a short
explicit subject when the derived name would exceed them. Reject missing
routing inputs, unknown layouts, empty strings, wildcards and collisions
between distinct methods. Never truncate names, interpolate request data
or try a second subject after a timeout. Check grants against the final subject.

### How Board declares its subjects

The Rust responder reads the Board service and method options from the
protobuf descriptor. Both subjects for an RPC share one handler and one
concurrency limit. For example, `GetBoard` accepts requests on
`trogonai.board.v1alpha1.GetBoard` and
`trogonai.board.v1alpha1.BoardService.GetBoard`. The HTTP paths stay the same.

```protobuf
option (trogon.nats.micro.v1alpha1.service) = {
  version: "0.1.0"
  description: "Board coordination API"
  subject_layouts: [SUBJECT_LAYOUT_PACKAGE_METHOD, SUBJECT_LAYOUT_PREFIX_SERVICE_METHOD]
};
```

The Console selects the existing package and method subject by name so
it can call older responders. A direct client using the new descriptor
must also choose one subject when both are available. Choose the
service-qualified subject only when the responder and broker permissions
support it. A missing or undeclared choice fails before the client sends
the request. The same rules apply to `Tail`.

`NarrowHandle` issues credentials. Its method option lists only
`trogonai.board.v1alpha1.NarrowHandle`, replacing both derived routes.
The Console excludes this RPC from its allowlist. Its [NATS permissions](../../how-to/board/run-for-a-tenant.md#provision-access)
must also exclude the package wildcard, which matches `NarrowHandle`.

The reusable transport has no dependency on `@trogonai/proto`,
`@trogonai/nats` or the Console's sign-in flow. A native NATS consumer
could use the proposed `@trogonai/nats` without installing Connect.
This keeps service knowledge with the application, following
[ADR 0004](../../adr/0004-protocol-and-transport-layering.md).

## Reads, writes and errors

The same client methods handle reads and writes over either transport.
The caller supplies the business request and optional Connect call options.

```ts
const summary = await client.getBoard({ boardId }, { signal, timeoutMs: 5_000 })

const receipt = await client.writeMessage(
  {
    boardId,
    idempotencyKey,
    action: { case: 'post', value: { channel, content: { markdown } } },
  },
  { signal },
)
```

For a unary call, the bridge uses the descriptor to resolve the
approved subject, encode the input and send a request with a private reply
inbox. It decodes a successful reply with the method's output descriptor.
When `Nats-Service-Error-Code` is present, use that header for the
`ConnectError` code, even if the body disagrees. Decode the complete
`google.rpc.Status` body for its message and typed details, following
[ADR 0016](../../adr/0016-protobuf-rpc-over-nats-micro-binding.md).

Board preserves typed error details in the NATS status body. For example,
a caller can read `PendingAuthorizationChange` and look up the same change
ID over either transport.

Use Connect's `signal`, `timeoutMs`, `headers` and `contextValues` for RPCs.
The NATS adapter must run its configured interceptors, honor deadlines and
map only permitted headers. Context values stay local unless explicitly
propagated. The server must reject attempts to select another principal
or redirect private replies through call options.

## Why streaming needs no extra await

The browser iterates `Tail` the same way regardless of how the Console
server reaches Board.

```ts
const events = client.tail({ boardId, after }, { signal })
for await (const event of events) {
  render(event)
}
```

The public `tail()` method returns an `AsyncIterable` immediately.
Internally, `Transport.stream()` returns a promise for a
`StreamResponse`. Connect's iterator waits for that promise and then yields
decoded events. Opening the call can start before the loop. The caller
only needs `for await` to consume it.

### How a server stream finishes

Both protocols let a server deliver events and then report failure. The
last event alone cannot tell the client whether the call succeeded.

| Protocol | Where the outcome travels | Success | Permission denied |
| --- | --- | --- | --- |
| [Connect over HTTP](https://connectrpc.com/docs/protocol/) | A flagged final JSON message called `EndStreamResponse` | `{}` when there is no trailing metadata | `{"error":{"code":"permission_denied"}}` |
| [gRPC over HTTP/2](https://github.com/grpc/grpc/blob/master/doc/PROTOCOL-HTTP2.md) | Trailers, the headers sent at the end of the response | `grpc-status: 0` | `grpc-status: 7` |

**NATS mapping.** Successful unary replies omit `grpc-status`. For a
stream, the transport subscribes to the private inbox before sending the
request and keeps reading after the first reply. The responder sends
zero or more items followed by one final reply.

A NATS micro service error ends the call. The responder signals successful
completion with `grpc-status: 0`. Core NATS delivers the header without
interpreting it.

| Reply | Headers | Body | What the caller sees |
| --- | --- | --- | --- |
| Data | No status or service error | One encoded item | The iterator yields the item. |
| Final success | `grpc-status: 0` | Empty | The loop finishes. |
| Final permission denial | `Nats-Service-Error-Code: 7` | Complete `google.rpc.Status` | The iterator throws `ConnectError` with `Code.PermissionDenied`. |

Check `Nats-Service-Error-Code` first. It takes precedence even if a
conflicting success marker arrives. A failure needs no second status header
or extra end message. Reject a malformed or nonzero `grpc-status` in the
absence of a service error. A timeout or disconnect before the final
reply interrupts the call. Never infer success from silence or from the
[empty payload sentinel](https://github.com/nats-io/nats-architecture-and-design/blob/main/adr/ADR-47.md)
alone. A valid protobuf item can encode to zero bytes.

For example, if permission is revoked after two events, the NATS responder
sends one error reply with code 7. A gRPC endpoint translates that code
to the `grpc-status: 7` trailer. A Connect HTTP endpoint writes an
`EndStreamResponse` with `permission_denied`. The direct Connect client
transport raises the error in the iterator. All callers receive the same
outcome in the format they already understand.

### Board compatibility

Board ends a NATS `Tail` after up to 60 seconds. It keeps
`Board-Stream-End: true` on both successful and failed final replies for
older clients. The shared transport recognizes `grpc-status: 0` on success
and `Nats-Service-Error-Code` on failure. It ignores the private Board marker.

The Console keeps `Tail` on HTTPS unless the operator enables
`TROGONAI_BOARD_NATS_TAIL=true` after upgrading every responder. A client
using NATS directly needs a deadline longer than the stream's lifetime to
observe normal completion.

For a continuing view, resume with the last successfully processed event's
opaque cursor as `after`. If the cursor is unusable, reload an authorized
snapshot. Release the subscription on early exit even when other calls
share the connection.

## When a caller needs native metadata

Connect's standard `createClient()` returns the decoded message or iterates
decoded events. Its `onHeader` and `onTrailer` options expose RPC metadata.
For callback-free access to that metadata, a caller using the underlying
transport can await `unary()` or `stream()` directly. Stream trailers are
populated after the stream has been consumed.

A native NATS `Msg` has a subject, optional headers and raw payload bytes
for each delivery. The native package should expose that information to
consumers that need it. A stream-wide pair of headers and trailers cannot
represent all the individual replies.

**Deferred extension.** A `response: 'data' | 'full'` option would require
a wrapper around the standard client. If a use case needs both the decoded
result and the native reply from one RPC, retain the original reply before
the bridge unwraps it. Preserve direct async iteration for streams and
avoid sending a second request. The initial design uses Connect's existing
call options.

## Native subscriptions for shared updates

A call to `Tail` answers one caller. Board rechecks the caller's access
while reading the feed. Two users who can open the same board may see
different channels, issues or redactions. Replacing that feed with a
board-wide subscription could expose private data.

The proposed native API would expose a separate subscription for updates
that every subscriber is allowed to see. When RPC also uses NATS, pass
the same connection to the transport and the subscription client.

```ts
import { createBoardEvents } from '@trogonai/nats'

const eventsClient = createBoardEvents({ connection })
for await (const update of eventsClient.subscribe({ boardId }, { signal })) {
  refreshBoard(update)
}
```

The subscription represents a shared notification, such as a board
setting changing. Keep private channel activity on the scoped feed. The
session owns the connection, so closing the subscription leaves other
features connected.

The same pattern applies to the gateway dashboard. Imagine a gateway changes
status and every authorized operator of project 42 can see the same update.
A monitor publishes once to an illustrative subject such as
`console.v1.project.42.gateway.status`. Each browser has an ordinary
subscription. NATS delivers to every subscriber. A queue group would
distribute the work among subscribers instead.

The Console could use that event to update its cache or invalidate the
relevant query. Subscribe before loading the initial snapshot and reconcile
buffered changes by revision, or refetch on a change during the load.
Refresh after reconnect because Core NATS can miss events during a gap.
Share a notification only when its existence is also safe to disclose.
Personal results stay on authorized reads or scoped streams.

## How the browser gets permission

Serving the page and completing OIDC still use HTTPS. A proposed NATS
adapter would share a secure WebSocket connection across features in a tab
for the selected tenant. The distinction between a person, a web session
and a NATS connection matters throughout its lifetime.

**Before login.** A public search can answer an unknown visitor through
a reply inbox. The site can issue a short-lived guest session with the
initial page and give that session permission to publish only approved
requests and subscribe only to its own inbox prefix. Granting
`_INBOX.>` across users would expose other people's replies. The browser
subscribes to its own prefix and sends the reply address with the request.
The service can answer without knowing the visitor's name. A deliberately
public broadcast can use a shared read-only subject. This example describes
a public application. The operator Console still requires sign-in.

**At connection time.** A dedicated WSS listener would check allowed
origins and pass a credential bound to the web session to Auth Callout.
The service verifies the session, chooses the tenant account and grants
specific publish and subscribe permissions. Origin checks alone cannot
authenticate a client. The current callout needs a way to verify a Console
session or a short-lived credential issued for that purpose.
[Operator mode](../../adr/0081-nats-tls-by-default-and-operator-mode-admission.md)
rules out the server's `no_auth_user` shortcut.

**On each request.** Browser-facing subjects need a reviewed allowlist.
A trusted service must derive the caller from a verified binding, check
resource access and sign any internal requests that require proof of
possession. A browser-supplied user ID in a header or payload proves
nothing. Keep signing keys and upstream credentials on the server.
For example, permission to publish to `trogonai.board.v1alpha1.GetBoard`
allows the method call. The requested board ID travels in the payload,
so Board must still check that the caller can read that board.

**When access changes.** Suppose Carol loses group 42 while keeping group
99. If the broker must enforce both directions, the group must appear in
the subjects. For example, revoke her permission to publish commands to
`in.u.carol.g.42.send` and subscribe to `g.42.message`. With a group ID
only in the payload, the receiving service must check it on each send.

Record the policy change first. A trusted operator service can use the
server ID and client ID for each affected connection to kick it with
`nats server request kick <client-id> <server-id>`. This requires system
account permissions. On reconnect, Auth Callout evaluates the new policy.
A kick alone lets a valid session reconnect with the old rights.
Logout must revoke the session, close its connections and clear cached
private data in the Console.

If the next publication must exclude Carol, hold it until every affected
connection has lost access or closed and new admissions see the change.
Already queued bytes can still arrive. Kicking interrupts group 99 too.
The proposed [server-initiated reauthorization](https://github.com/nats-io/nats-architecture-and-design/pull/452)
would acknowledge permission changes per connection while preserving
unrelated subscriptions. The [client credential refresh proposal](https://github.com/nats-io/nats-architecture-and-design/pull/439)
depends on the client acting. Neither proposal is a prerequisite for
initial browser access. The separate [connection environment variables proposal](https://github.com/nats-io/nats-architecture-and-design/pull/442)
concerns client configuration.

For shared roles, scoped signing keys can put a permission template in the
account configuration. Updating a template affects everyone who uses it.
For individual group membership, verify which connections change or close
on an account reload before depending on uninterrupted access.

See [browser authentication](https://docs.nats.io/learn/websocket/browsers-and-origins),
[private inboxes](https://examples.nats.io/examples/auth/private-inbox/cli/)
and [changing Auth Callout permissions](https://www.synadia.com/blog/changing-nats-permissions-dynamically-auth-callout).
[Synadia Cloud](https://docs.synadia.com/cloud/resources/connection-endpoints)
provides WebSocket endpoints. The application still owns its access policy.

## What the Console should demonstrate

Use the same screens with an RPC transport selector. A comparison view can
run safe reads over HTTPS and NATS for the same tenant and principal with
separate cache entries. Show each path's duration, decoded result and
permitted metadata. Redact credentials and private headers. Route a write
through one selected transport only. A timeout can leave its outcome unknown.

Show the native subscription separately. A dashboard can load a snapshot
over HTTPS and still use NATS for live updates. Label both paths so an
operator can tell which carried the read and which delivered the update.

| Scenario | What to verify |
| --- | --- |
| `GetBoard` | Both transports return the same visible channels for the same board revision. A user in another tenant is denied. |
| RPC errors | Both transports preserve the code and typed details of a pending authorization change. |
| `WriteMessage` | One user action sends one command. A keyed retry preserves the original idempotency key. |
| Stream completion | Distinguish zero items from a zero-byte item. Verify a service error alone stops iteration, wins over a conflicting success marker and maps to the corresponding Connect and gRPC errors. Check disconnection before the final reply. |
| Existing clients | Run unchanged Connect, gRPC and NATS callers against the same service. Check that an existing Board subscriber still sees its end marker exactly once on success and on error. |
| `Tail` | Verify the HTTPS default and NATS opt-in, cursor recovery and early cancellation. |
| Gateway status | One publication reaches both authorized tabs. A denied tab receives nothing. |
| Group removal | The removed member can neither send nor receive for that group. Check what happens to other subscriptions during reconnect. |
| Transport reuse | Resolve the same Connect and gRPC method to one subject using only registered descriptors. Exercise both layouts and a short override without any TrogonAI packages. |
| Subject checks | Verify inheritance and literal overrides. Send to each declared route independently. Reject ambiguous client choices, undeclared subjects, empty tokens, wildcards, overlong subjects and collisions. |
| Dependencies | Build an HTTP client without NATS and a native NATS consumer without Connect. The RPC bridge uses both. |
