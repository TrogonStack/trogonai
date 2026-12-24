---
number: "0114"
slug: native-model-protocol-passthrough
status: draft
date: 2026-12-15
---

# ADR#0114: Native Model Protocol Passthrough Is the Default

## Context

A Messages client already manages conversation history, tool calls and tool
results. Converting its request into one Harness text turn discarded those
fields and required the gateway to implement each new provider event. The
Harness has a separate requirement to record a prompt and confirm a sealed
assistant answer for replay.

## Decision

When a client and its provider use the same protocol, forward the original
request body and successful response bytes by default. Require an explicit
host configuration to translate a request. A client cannot trigger translation
with a header, an unknown field or an invalid request. A failed operation
never falls back to a different mode or account.

The gateway authenticates the caller, checks the account and model, enforces
the route's limits and signs the actual outbound bytes. The Connector grant
pins the destination and credential binding. Only approved provider headers
and query options cross the boundary. The relay applies credentials in
custody and enforces its response protections. HTTP framing, local identity
and internal errors remain under gateway control.

The [managed Messages endpoint](../../rsworkspace/crates/provider/trogon-model-access/README.md#serve-local-messages-clients)
implements this choice for JSON generation, streaming and token counting.
The Session host uses the approved Ready Session and its live leases under
[ADR#0032](./0032-model-route-and-credential-binding.md). The
[standalone gateway](../../rsworkspace/crates/provider/trogon-provider-gateway/README.md#run-the-standalone-llm-gateway)
uses the workload grant pattern from [ADR#0109](./0109-workload-held-connection-grants.md).
It binds an attested LLM Gateway replica and a model inference purpose to a
person-owned connection. The owner delegates each Messages endpoint explicitly.
The relay and broker check the workload policy and the broker checks the
owner's continued project access. Neither the Files role nor a Session proof
can exercise this grant.
Native calls use the Connector invocation journal. They do not execute the
Harness or append user and assistant messages to Session history.

The host can explicitly choose the existing text-turn adapter for clients
that require sealed Session outcomes. The Console RPC keeps those semantics.
Future transformations, including Wasm extensions, need an explicit policy
and a review of the data they may see. The host must authorize and sign
the final request after any transformation.

## Consequences

- New content blocks and events can pass through within the approved envelope
  without changes to Harness types.
- The client owns provider protocol semantics and must consume the stream
  through a clean end. An interrupted response can represent a paid call.
  The gateway does not automatically retry it.
- Native requests do not acquire the Harness output budget or its replay API.
  A deployment that requires those constraints must choose the Session adapter
  or enforce equivalent policy before enabling native traffic.
- Native support for another protocol requires its own approved routes and
  tests. This decision does not enable arbitrary destinations or headers.
