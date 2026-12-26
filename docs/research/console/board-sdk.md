---
title: Board RPC over HTTPS and NATS
description: How the Console could reuse one ConnectRPC client for Board calls and use native NATS subscriptions for shared dashboard updates.
---

# Board RPC over HTTPS and NATS

**Design proposal.** Keep the Console's ConnectRPC client for Board RPCs.
Let the operator choose between HTTPS and NATS over a secure WebSocket.
Build the NATS transport as a reusable package, `@trogonstack/connect-nats`.
Expose native NATS subscriptions separately for updates that the broker
can deliver to a group.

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

The browser uses the Console's same-origin ConnectRPC client. The Console
server supplies the upstream credential. Its WebSocket upgrade serves the
Board terminal. The channel inspector uses a Connect server stream, while
the local LLM Gateway dashboard polls the Console every ten seconds.

[ADR 0018](../../adr/0018-connectrpc-gateway-for-browser-product-surfaces.md)
requires browser access through the gateway.
[ADR 0019](../../adr/0019-console-webapp-stack.md) builds on that decision.
Direct browser NATS would need an explicit change to that policy and a
secure way to bind each request to the signed-in caller. The existing NATS
service alone does not provide that browser path.

## One RPC client, two transports

The Console already creates its `BoardClient` with Connect's
`createClient(board.BoardService, transport)`. Keep that type, the generated
service descriptor and the existing React and TanStack Query code. The
Console selects the transport when it creates the client for a session.

The TypeScript examples illustrate the proposed NATS APIs. Here
`httpOptions` includes the Console's existing same-origin fetch and session
interceptors. `connection` is an authenticated NATS connection for the
selected tenant. Connect passes a method descriptor to the transport
on every call, so the application supplies `BoardService` only once.

```ts
import { createClient, type Transport } from '@connectrpc/connect'
import { createConnectTransport } from '@connectrpc/connect-web'
import { board } from '@trogonai/proto'
import { createNatsTransport } from '@trogonstack/connect-nats'

const transport: Transport = useNats
  ? createNatsTransport({ connection })
  : createConnectTransport(httpOptions)

const client = createClient(board.BoardService, transport)
```

Connect's `Transport` is the TypeScript interface that the client calls.
On the NATS path the adapter translates method descriptors into the
existing [protobuf RPC binding](../../adr/0016-protobuf-rpc-over-nats-micro-binding.md).
The broker carries NATS messages with protobuf payloads. The Board server
continues to handle the same NATS subjects without decoding HTTP frames.

| Package | Responsibility |
| --- | --- |
| Existing `@trogonai/proto` | Generated protobuf messages and service descriptors |
| Existing `@connectrpc/connect` | Typed client, `Transport`, call options, interceptor contracts and `ConnectError` |
| Existing `@connectrpc/connect-web` | Connect protocol over HTTP in the browser |
| Proposed `@trogonstack/connect-nats` | Reusable Connect `Transport` that derives NATS RPCs from protobuf descriptors and Trogon NATS micro options |
| Proposed `@trogonai/nats` | Native subscriptions, publishing and access to NATS messages for application events |

### How the transport reads the contract

Connect passes a protobuf method descriptor to `unary()` or `stream()`.
The transport reads `method.input` and `method.output` for the codecs,
`method.methodKind` for streaming and `method.name` for the wire name.
For example, `client.getBoard({ boardId })` identifies the RPC `GetBoard`.

Two more facts matter for Board. Its server registers
`trogonai.board.v1alpha1.GetBoard`, omitting the service name, and ends
`Tail` with a separate reply. Protobuf's `stream Event` specifies the type
of each item but leaves the final NATS reply unspecified.

Use the shared [NATS micro options](https://github.com/TrogonStack/trogon-proto/blob/main/proto/trogon/nats/micro/v1alpha1/options.proto)
for those facts. The transport imports its own generated extensions as
`micro` and uses `@bufbuild/protobuf` to read them. First check
`hasOption(method.parent, micro.service)` and reject unannotated services.
Then read `getOption(method.parent, micro.service)` and
`getOption(method, micro.method)`. Every annotated service follows the
same steps without a handwritten route table or a callback for each stream.

| Descriptor option | How the transport uses it |
| --- | --- |
| `service.subject_layout` | With `SUBJECT_LAYOUT_PACKAGE_METHOD`, join `method.parent.file.proto.package` and `method.name`. Board's `Tail` becomes `trogonai.board.v1alpha1.Tail`. |
| `service.content_type` | Choose a permitted encoding for request and reply. Board accepts protobuf and JSON. |
| `method.stream_end_header` | For `Tail`, look for `Board-Stream-End: true` after checking for a service error. Unary RPCs need no end marker. |

The transport defaults to [ADR 0016](../../adr/0016-protobuf-rpc-over-nats-micro-binding.md)
when the layout is unspecified. This is also the rule for
`SUBJECT_LAYOUT_PREFIX_SERVICE_METHOD`. Join the deployment's configured
prefix, the unqualified service name and the RPC name with dots. Reject
an unknown layout, a missing required prefix or an unsupported stream
completion convention before publishing. Keep discovery metadata out of
routing.

**Rollout.** Board currently pins `trogon-proto` v0.17.0, which lacks
`subject_layout` and `stream_end_header`. Once a release includes them,
upgrade the Buf dependency, add these options to the existing declarations
in `board.proto` and regenerate the descriptors. Keep the HTTP annotations.

```protobuf
// On BoardService
option (trogon.nats.micro.v1alpha1.service) = {
  version: "0.1.0"
  description: "Board coordination API"
  subject_layout: SUBJECT_LAYOUT_PACKAGE_METHOD
};

// On the Tail RPC
option (trogon.nats.micro.v1alpha1.method) = {
  stream_end_header: "Board-Stream-End"
};
```

The Console wires these packages together. The reusable transport has no
dependency on `@trogonai/proto`, `@trogonai/nats` or the Console's sign-in
flow. A native NATS consumer can use `@trogonai/nats` without installing
Connect. This keeps service knowledge with the application, following
[ADR 0004](../../adr/0004-protocol-and-transport-layering.md).

## Reads, writes and errors

The same client methods handle reads, writes and caller-specific streams.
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
When `Nats-Service-Error-Code` is present, the adapter decodes
`google.rpc.Status` and maps its code, message and typed details to
`ConnectError`.

Board can attach a `PendingAuthorizationChange` with a change ID. Its NATS
error conversion currently drops the details. The server must preserve
them so the operator can look up that change over either transport.

Use Connect's `signal`, `timeoutMs`, `headers` and `contextValues` for RPCs.
The NATS adapter must run its configured interceptors, honor deadlines and
map only permitted headers. Context values stay local unless explicitly
propagated. The server must reject attempts to select another principal
or redirect private replies through call options.

## Why streaming needs no extra await

```ts
const events = client.tail({ boardId, after }, { signal })
for await (const event of events) {
  render(event)
}
```

The public `tail()` method returns an `AsyncIterable` immediately on either
transport. Internally, `Transport.stream()` returns a promise for a
`StreamResponse`. Connect's iterator waits for that promise and then yields
decoded events. Opening the call can start before the loop. The caller
only needs `for await` to consume it.

| Behavior | Connect over HTTPS | Board RPC over NATS |
| --- | --- | --- |
| Delivery | One server stream for the caller | Multiple replies to the caller's private inbox |
| Completion | The stream finishes and trailers become available | Board sends a final reply marked `Board-Stream-End` after at most 60 seconds of streaming |
| Cancellation | Abort the HTTP request | Stop local delivery and release the inbox subscription. The server can continue until its deadline. |

The proposed bridge covers unary and server-streaming methods. It should
reject unsupported streaming kinds with `Code.Unimplemented`.
For `Tail`, a final reply can contain both the end marker and an error.
Report the error first. A successful terminal reply ends iteration without
yielding an extra event, even when the stream was empty. An empty protobuf
payload alone can be a valid event. A disconnect without the terminal reply
interrupts the call. Report opening and midstream failures through the iterator.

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
| `Tail` | Both transports work with direct iteration. Exercise an empty stream, an error, a disconnect, cursor recovery and early cancellation. |
| Gateway status | One publication reaches both authorized tabs. A denied tab receives nothing. |
| Group removal | The removed member can neither send nor receive for that group. Check what happens to other subscriptions during reconnect. |
| Transport reuse | Run a second annotated service with the ADR 0016 layout and its configured prefix through `@trogonstack/connect-nats` without any TrogonAI packages. |
| Dependencies | Build an HTTP client without NATS and a native NATS consumer without Connect. The RPC bridge uses both. |
