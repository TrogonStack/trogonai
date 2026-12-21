# ACP Conformance

This document is the single source of truth for where this repository stands relative to the Agent Client Protocol (ACP) specification. Update it in the same PR as any `agent-client-protocol` version bump or any change to the bridged method surface.

## Spec position

| Fact | Value |
| --- | --- |
| Wire protocol | v1 |
| Pinned Rust SDK | `agent-client-protocol` 5.9.0 (`rsworkspace/Cargo.toml`) |
| Bundled schema (effective spec level) | 1.25.0 |
| Latest upstream SDK at last review | 5.9.0 (2026-12-11) |
| Latest upstream schema at last review | 1.26.0 (2026-12-16) |
| Highest adoptable schema | 1.25.0, pinned exactly by SDK 5.9.0 (1.26.0 is tracked in [#3656](https://github.com/TrogonStack/trogonai/issues/3656)) |
| Last reviewed | 2026-12-19 |

Upstream repositories: [spec/schema](https://github.com/agentclientprotocol/agent-client-protocol), [Rust SDK](https://github.com/agentclientprotocol/rust-sdk).

The SDK's exact schema pin caps our effective spec level. The direct schema dependency must match that pin so Cargo feature unification applies to the same types. SDK 5.9.0 forwards every v1 opt-in flag used here; proxy-chain schema types are enabled by the SDK itself. Pinning it past the SDK's requirement would put two schema crates in the graph, at which point the flags no longer apply to the types the SDK actually re-exports, so schema releases above the SDK's pin are tracked as gaps here rather than adopted early.

## Companion crates

The Rust SDK repository publishes more than the core crate, so tracking only `agent-client-protocol` hides capability that upstream already ships. The freshness task reads the recorded versions straight out of this table, so it stays the one place they live.

Most companions release in lockstep with the core crate: `-http`, `-conductor`, `-polyfill`, `-derive`, and `-trace-viewer` have carried the core's exact version number on the same day since 1.0.0, so a core bump is a reliable signal that they moved too. The schema lives in the spec repository and versions independently (the SDK pins it exactly, see above). `-rmcp` is aligned with the core crate's major version but has an independent history (it skips patch releases the core takes), and `-tokio` has not released since 2026-04-21. The cookbook is also published; the upstream test harness and `yopo` workspace package were not on crates.io at this review.

| Crate | Latest | Adopted | Position |
| --- | --- | --- | --- |
| `agent-client-protocol` | 5.9.0 | yes (5.9.0) | The core SDK used by the bridge. |
| `agent-client-protocol-schema` | 1.26.0 | yes (1.25.0) | Capped by the SDK's exact pin, see above. |
| `agent-client-protocol-derive` | 5.9.0 | transitive | Pulled in by the core crate; no direct dependency. |
| `agent-client-protocol-http` | 5.9.0 | yes (5.9.0, `server` feature) | Official axum-based Streamable HTTP + WebSocket transport. It now serves all remote traffic: `main` builds `AcpHttpServer` over a per-connection `NatsAgentComponent` (`acp-nats-server/src/component.rs`), which retired the hand-rolled `transport.rs` and `connection.rs` (3,052 lines with their tests). `compat.rs` layers back the three behaviors upstream omits: `Origin` enforcement on every verb (upstream checks it server-side only on the WebSocket upgrade), `Acp-Protocol-Version` validation against the negotiated version (the transport spec says clients SHOULD send it and upstream never reads it), and `X-Accel-Buffering: no` on SSE. Drain is handled inside the component, which selects on a shutdown watch. Client feature deliberately not enabled: it wants reqwest 0.13 against the workspace's `=0.12.28`. Re-evaluated at 5.9.0: 5.7.0 stopped echoing malformed input in parse errors, and the set of methods treated as session-scoped grew; nothing else changed since 5.0.0. See "Remote transport behavior changes" below. |
| `agent-client-protocol-polyfill` | 5.9.0 | no | Re-evaluated at 5.9.0: 5.8.0 only adopts the ACP error codes for MCP-over-ACP. 5.5.0 preserves request-scoped elicitation IDs and 5.6.0 lets MCP servers admit or reject a request by session, neither of which gives the bridge a conductor chain. Earlier position (5.0.0): a conductor-chain proxy exposing request-scoped native MCP servers through loopback HTTP to agents supporting MCP 2026-07-28. This bridge does not host a conductor chain or route native MCP requests, so adopting the polyfill does not close its routing gap. |
| `agent-client-protocol-rmcp` | 5.9.0 | no | Re-evaluated at 5.9.0: 5.8.0 only adopts schema 1.24.0. 5.6.0 adds per-session request admission for hosted MCP servers, which still presumes a native SDK MCP host. Earlier position (5.0.0): the default feature set contains no rmcp integration; `rmcp_3` opts into rmcp 3.4.0 server adapters. The workspace already uses rmcp 3.x, but the ACP bridge does not host native SDK MCP servers, so this adapter has no runtime role here. |
| `agent-client-protocol-conductor` | 5.9.0 | no | Re-evaluated at 5.9.0: releases since 5.0.0 track schema adoption, request-scoped elicitation IDs, and (5.7.0) proxy routers that follow a v1 successor down to v1. Earlier position (5.0.0): binary and library for stdio proxy chains using `proxy/initialize` and `proxy/successor`. Chain construction and successor handoff remain a different problem from the subject-routed NATS bridge. |
| `agent-client-protocol-tokio` | 0.11.1 | no | Not updated since 2026-04-21 and superseded by the core crate's own runtime-agnostic surface. Treated as dormant; a release would be worth investigating. |
| `agent-client-protocol-trace-viewer` | 5.9.0 | no | Re-evaluated at 5.9.0 (5.5.0 renders trace labels as plain text): protocol trace inspection remains developer tooling, with no runtime role in the bridge. |
| `agent-client-protocol-cookbook` | 5.9.0 | no | Published examples and recipes, re-evaluated at 5.9.0. Reference material rather than a bridge runtime dependency. |

### Remote transport behavior changes

Adopting the official transport moved several decisions from this repository to upstream. None is a spec regression, and two are strictly more correct, but each is observable to a client.

| Change | Before | Now | Why it is acceptable |
| --- | --- | --- | --- |
| `connectionId` in the `initialize` result body | injected | absent | Not a field in the ACP v1 schema. Upstream returns it only as the `Acp-Connection-Id` header, which is the conformant surface. |
| Connection id format | UUIDv7 (time-sortable) via `AcpConnectionId` | UUIDv4 | `ConnectionRegistry::next_connection_id` is private and hardcoded, so the value object no longer governs the wire and was deleted. This is a genuine loss, not an improvement. |
| SSE stream scoping | every message broadcast to all listeners on a connection | routed by whether the payload carries `sessionId` | Upstream splits connection-scoped and session-scoped streams. A `session/update` always carries a session id, so it reaches that session's listeners rather than everyone on the connection. Less leakage between sessions. |
| Session-scoped request missing `Acp-Session-Id` | 400 | 202, routed from `params.sessionId` | Upstream recovers the session from the payload instead of demanding the header. |
| Request naming an unknown session | 404 | 202, forwarded | Session lifetime belongs to the agent, not the transport. The old transport kept its own set of known sessions to answer 404 itself. |
| Connection id after a *failed* `initialize` | returned | not returned | Upstream tears the half-built connection down. The old behavior handed out an id for a connection that never initialized. |
| Browser WebSocket upgrade | allowed for same-origin/loopback | rejected | `ServerOptions::default` uses `CorsOptions::Disabled`, which rejects any request carrying an `Origin` header on the upgrade path. Non-browser clients send no `Origin` and are unaffected. Recoverable in one line (`CorsOptions::AllowAnyOrigin`) if a browser client appears, since `compat::enforce_origin` is the real gate either way. |
| `/health` | absent | served | `ServerOptions::default` provides it and nothing in the repo conflicts. |
| JSON-RPC arrays (SDK 5.0 migration) | accepted as batches | rejected without dispatching entries | Upstream removed batch handling from every SDK transport. HTTP returns 400 with `-32600` and `id: null`; WebSocket and stdio return the same JSON-RPC error. This follows the [remote transport RFD](https://github.com/agentclientprotocol/agent-client-protocol/pull/2729) and [SDK change](https://github.com/agentclientprotocol/rust-sdk/pull/454). |
| `initialize.protocolVersion` (SDK 5.0 migration) | backend response could retain legacy version 0 | the explicit v1 connection returns version 1 | SDK version negotiation selects the connection protocol and normalizes the response. Subsequent `Acp-Protocol-Version` headers must match the returned version; the compatibility layer still rejects mismatches. |
| Session SSE stream (SDK 5.0 migration) | unbounded stream allocation for unknown sessions | bounded pre-load streams plus agent-confirmed sessions | Upstream permits limited unconfirmed streams so clients can subscribe before `session/load` replay. Agent responses confirm sessions; unknown IDs return 404 once those unconfirmed slots are full. Caller headers alone do not establish known sessions. |
| Concurrent SSE readers (SDK 5.0 migration) | messages broadcast to multiple readers of one logical stream | one active reader per connection or session stream | A duplicate reader receives 409. Different logical streams remain independent, and the accepted reader receives queued responses and updates. |
| Malformed WebSocket JSON (SDK 5.7) | the parse error's `data` repeated the received text | the error has no `data` | Input can hold credentials, so upstream stopped echoing it. Nothing here reads that field. |
| Session-scoped method list (SDK 5.9) | later session methods were routed as connection-scoped | `session/archive`, `session/unarchive`, `session/set_title` and `session/status` need `Acp-Session-Id` or `params.sessionId` | Each of these requests already requires `sessionId` in its params, so a valid request is still accepted. |

## Policy

Opt in to unstable spec features ahead of stabilization. The default for every unstable feature is to enable the flag, wire the routing, and test it. Opting out is the exception and requires a rationale in the matrix below.

## Why this matters here

The [bridge](../glossary/bridge) decodes every message into typed SDK structs and re-serializes them (`acp-nats/src/wire.rs`). Fields the pinned SDK does not model are silently stripped in transit, and unknown `session/update` variants fail decode. Spec lag means silent data loss, not graceful passthrough, so this matrix must stay accurate.

## Conformance matrix

Status values: `implemented` (routed, typed, tested), `capabilities implemented` (capability payloads round-trip, but the methods behind them are not routed), `half-wired` (one half of the path is routed and tested, but the end-to-end flow cannot complete in a release build, so the surface does not work in production), `unwired` (SDK flag enabled but no routing), `dropped` (peers may send it, the bridge strips or rejects it), `unrepresentable` (pinned SDK cannot express it), `not supported` (deliberate opt-out with rationale), `watch-only` (tracked for adoption, deliberately not implemented while upstream still churns).

A green test suite does not earn a status of `implemented`. `half-wired` exists because a surface can be fully unit-tested on both sides of a seam that nothing connects in a release build.

### Agent-side methods (client to agent)

| Spec surface | Spec stage (schema 1.25.0) | Our status | Notes |
| --- | --- | --- | --- |
| `initialize` | stable | implemented | |
| `authenticate` | stable | implemented | terminal authentication shapes are stable |
| `logout` | stable (0.13.3) | implemented | |
| `session/new` | stable | implemented | includes `additionalDirectories` |
| `session/load` | stable | implemented | includes `additionalDirectories` |
| `session/list` | stable | implemented | |
| `providers/list` | unstable (0.11.7) | implemented | `unstable_llm_providers` now reaches the SDK request table; boundary dispatch forwards to the existing bridge and NATS handler. |
| `providers/set` | unstable (0.11.7) | implemented | Routed through the SDK boundary and existing NATS handler with `unstable_llm_providers`. |
| `providers/disable` | unstable (0.11.7) | implemented | Routed through the SDK boundary and existing NATS handler with `unstable_llm_providers`. |
| `session/prompt` | stable | implemented | |
| `session/cancel` (notification) | stable | implemented | |
| `session/set_mode` | stable | implemented | |
| `session/set_config_option` | stable | implemented | 1.4.0 shape, boolean and `model_config` round-trip tested |
| `session/set_model` | **removed upstream** (0.13.5) | removed | deleted with the SDK migration; model switching goes through `model_config` config options |
| `session/fork` | unstable | implemented | |
| `session/resume` | stable (0.12.2) | implemented | |
| `session/close` | stable (0.12.2) | implemented | |
| `session/delete` | stable (0.13.6) | implemented | routed end to end with tests, span `acp.session.delete` |
| JSON-RPC request cancellation | stable (1.2.0) | implemented | boundary honors `$/cancel_request`: bridge-side work is dropped and the request answers with `request_cancelled` (tested); prompt-turn cancellation on the runner side remains `session/cancel` per spec |
| JSON-RPC batches (inbound) | removed from SDK 5.0.0 | not supported | Arrays are rejected with one invalid-request error and no entry dispatch. See the transport behavior changes above. |
| `auth/status` | stable (1.23.0) | implemented | Global NATS subject `auth.status` and boundary handler. |
| `session/status` | unstable (1.15.0) | implemented | Session-scoped status request. |
| `session/set_title` | stable (1.24.0) | implemented | Session-scoped title update. |
| `session/archive`, `session/unarchive` | unstable (1.15.0) | implemented | Session-scoped archive operations; list filtering and returned archive metadata also survive typed transport. |
| `session/options` | unstable (1.17.0) | implemented | `unstable_session_options`. Routed on the global NATS subject `session.options` because `sessionId` is optional (omitted means "a new session"); core request/reply, no JetStream stream, since the method must not create or change a session. Boundary dispatch, bridge handler, and runner dispatch are tested; the request and response round-trip. |
| `quota/status` | unstable (1.23.0) | implemented | `unstable_quota`. Global NATS subject `quota.status`; core request/reply, no JetStream stream. Boundary dispatch, bridge handler, and runner dispatch are tested; the request and response round-trip. |
| `session/rewind` | unstable (1.25.0) | watch-only | `unstable_session_rewind` is off. Schema 1.26.0 already makes rewind v2-only, so v1 routing would be deleted at the next bump ([#3656](https://github.com/TrogonStack/trogonai/issues/3656)). |
| `proxy/initialize`, `proxy/successor` | unstable (1.15.0) | not supported | These install proxy-chain topology and successor handoff. The bridge is an Agent endpoint with per-connection NATS dispatch, not an SDK proxy endpoint; forwarding the requests alone cannot establish a chain. |
| `ext/*` (extension methods) | stable | implemented | passthrough |

### Client-side methods (agent to client)

| Spec surface | Spec stage | Our status | Notes |
| --- | --- | --- | --- |
| `fs/read_text_file` | stable | implemented | |
| `fs/write_text_file` | stable | implemented | |
| `session/request_permission` | stable | implemented | |
| `session/update` | stable | implemented | unknown variants fail decode and are dropped with a `session_update`/`decode_failure` error metric |
| `terminal/create` | stable | implemented | |
| `terminal/output` | stable | implemented | |
| `terminal/release` | stable | implemented | |
| `terminal/wait_for_exit` | stable | implemented | |
| `terminal/kill` | stable | implemented | |
| `elicitation/create` | stable (1.7.0) | implemented | routed both through the bridge-owned `ClientHandler::elicitation_create` and the SDK byte-stream boundary (`AgentRequest::CreateElicitationRequest`); `ElicitationScope::Request` (pre-session, no session id) is not routable since all NATS client subjects and `NatsClientProxy` construction are session-scoped |
| `elicitation/complete` (notification) | stable (1.7.0) | implemented | routed as a `ClientHandler::elicitation_complete` notification |
| `mcp/message` (request and notification) | unstable (1.10.0 request-scoped revision) | not supported | Native MCP messages bind to a containing request, not a session. The bridge has no request-lifetime MCP host or client destination; preserving the payload alone cannot route it. |
| `mcp/connect`, `mcp/disconnect` | removed (1.10.0) | removed | Replaced upstream by request-scoped `mcp/message`; the bridge never routed the earlier connection-scoped lifecycle. |
| `auth/status_update` | stable (1.23.0) | not supported | This notification can precede any session. Client subjects and `NatsClientProxy` construction require a session ID, so the bridge lacks a connection-scoped client destination. Do not advertise working push status through this bridge. |
| `quota/status_update` (notification) | unstable (1.23.0) | not supported | It belongs to the connection and can precede any session, so the bridge lacks a client destination for the same reason as `auth/status_update`. The quota capability allows both methods, so a client behind this bridge must poll `quota/status` for changes. |
| `ext/*` | stable | implemented | passthrough |
| `ext/session/prompt_response` (bridge extension, not spec) | n/a | removed | Reverses this row's earlier "deliberately retained" position, on evidence that was not in front of it. The extension was the completion half of the original prompt design (#31): register a session waiter, publish the prompt, and take the answer back as a client-role notification correlated on `meta.prompt_id`. #43 replaced that whole design with request/reply, and the current path uses a JetStream response consumer filtered on `{req_id}`, which is durable across a restart in a way a process-local `oneshot` map is not. What survived #43 was the receive half alone, with `register_waiter` marked `#[cfg(test)]`, so `resolve_waiter` always returned `false` and every notification was logged and dropped. Completing it was not possible either: nothing in the workspace publishes this method, and no subject type exists to publish it with, so the send half had no counterpart to build against. The retained rationale (a response outliving its caller) is real but belongs to the [ADR#0055](../adr/0055-nats-subject-design-jsonrpc-bindings.md) `Jsonrpc-Id` demux, which needs many concurrent waiters per session; this registry allowed exactly one and rejected a second. Now deleted: the registry, its suppression window, the handler, the `ClientMethod` variant, and the orphaned semconv entries. The subject still parses, as a generic `ext.` method, so a publisher that sends it reaches the client's ext handler instead of a decode-and-drop. |

### Payload-level capabilities

| Spec surface | Spec stage | Our status | Notes |
| --- | --- | --- | --- |
| `additionalDirectories` (session/new, session/load) | stable (0.13.5) | implemented | round-trip tested through the bridge |
| Message IDs on chunks | stable (0.13.6) | implemented | 1.4.0 shape, round-trip tested |
| Session usage updates | stable (0.13.6) | implemented | 1.4.0 shape, round-trip tested |
| End-of-turn token usage | unstable (`unstable_end_turn_token_usage`) | implemented | The harness writes `usage` on the v1 `session/prompt` answer and on the v2 turn-ending `state_update` when the provider reported both input and output counts; `inputTokens` is the uncached prompt beside the cache counts and the total is the sum of all of them, as the reference Claude ACP agent and Antigravity send it; thought tokens are a part of the output. `_meta.trogonai.usage` still carries every reported count, including a partial report the draft member cannot hold. Read back by the upstream v1 and v2 types in tests. |
| Session config options | stable | implemented | 1.4.0 shape, `ConfigOptionUpdate` round-trip tested |
| Boolean config options | stable (1.3.0) | implemented | stabilized shape, round-trip tested |
| `model_config` option category | stable (1.1.0) | implemented | round-trip tested |
| NES (next edit suggestions) | removed (1.12.0) | removed | Upstream removed the types and flag. Existing elicitation capability coverage remains; there is no NES payload left to preserve. |
| Plan operations | stable (1.20.0) | implemented | `PlanUpdate` and `PlanRemoved` round-trip through the bridge. Schema 1.18.0 removed the `file` plan type in favor of an optional `path` on `markdown` plans; the bridge never constructed `PlanFile`, and `path` round-trips. |
| Providers | unstable (0.11.7) | implemented | Capability payloads and `providers/list`, `providers/set`, `providers/disable` are representable and routed with `unstable_llm_providers`. |
| MCP-over-ACP message types | unstable (1.22.0 request attribution) | capabilities implemented | `McpServer::Acp`, capability payloads, and request-scoped `requestId`/`serverId` message envelopes survive typed transport. Requests also preserve the optional `sessionId` and `toolCallId` that identify the work that caused the call. The SDK routes by `serverId`. `mcp/message` requests and notifications remain deliberately unrouted: the bridge has no request-lifetime MCP binding or native MCP server host. Schema 1.10 removed `mcp/connect` and `mcp/disconnect` together with connection IDs. Enabling the flag alone does not implement that lifecycle. Schema 1.24.0 moved its failures to ACP error codes, adding `-32004` (overloaded); the bridge forwards error codes unchanged. |
| Elicitation enum option descriptions | stable (1.7.0) | implemented | `EnumOption` descriptions on `StringPropertySchema.one_of` round-trip tested |
| Tool call `name` | stable (1.8.0) | implemented | Nonempty names on `tool_call` and `tool_call_update` survive public wire decode and re-encode. |
| Session notices and compaction | stable (1.11.0) | implemented | Client `session.notices`/`session.compaction` capabilities and `notice`, `compaction_update`, `compaction_summary_chunk` updates round-trip. |
| Subagents and session message views | stable (1.20.0) | implemented | The bridge preserves subagent identity, working directories, message references, and the `subagent_update`, `session_message`, `session_message_chunk` variants. Schema 1.17.0 added `session` tool-call content (a `SessionReference` to a child session), which round-trips. |
| Client system prompt | stable (1.16.0) | implemented | Preserves `systemPrompt` on new/load/fork/resume and its capability. Stabilized in schema 1.16.0, so the `unstable_session_system_prompt` flag no longer exists and was dropped from the workspace feature list. |
| Archive and status metadata | unstable (1.15.0); auth status capability stable (1.23.0), title capability stable (1.24.0) | implemented | Archive list filters/metadata and auth/session lifecycle capabilities round-trip. |
| Auth account descriptions | stable (1.23.0) | implemented | `AuthAccount.description` round-trips on `auth/status`. |
| Initial session config options | unstable (1.17.0, fork 1.18.0) | implemented | `unstable_session_options` preserves `configOptions` on `session/new`, `session/load`, `session/resume`, and `session/fork`, plus the agent's `sessionCapabilities.options`. |
| Prompt suggestions | unstable (1.18.0) | implemented | `unstable_prompt_suggestions` preserves the `prompt_suggestions_update` variant and the client `session.promptSuggestions` capability with its image, audio, and embedded-context sub-capabilities. |
| `speed` config option category | stable (1.23.0) | implemented | The category round-trips on setup responses and `session/options`. |
| Session cursors | unstable (1.19.0) | implemented | `unstable_session_cursors` preserves `cursor_update` (every anchor type, capabilities, and an ID-only update) and `cursorId` on `session/fork`. The client `session.cursors` capability round-trips, but upstream models it as an empty struct, so `_meta` inside it is dropped by the schema itself, not by the bridge (pinned by a test). |
| Session rewind update and capability | unstable (1.25.0) | watch-only | The `session_rewound` update fails decode and the `rewind` member of the cursor capability is stripped. Not adopted because schema 1.26.0 makes both v2-only ([#3656](https://github.com/TrogonStack/trogonai/issues/3656)). |
| Quota capability and pools | unstable (1.23.0, pool `url` 1.25.0) | implemented | `unstable_quota` preserves `agentCapabilities.quota` on `initialize`, and pools and meters on `quota/status`. A `-32003` (quota exceeded) error on `session/prompt` keeps its pool, meter and reset time. |
| Agent skills | unstable (1.18.0) | watch-only | `unstable_agent_skills` is enabled per policy, but skill command entries and skill content blocks exist only in the v2 schema module. Nothing reaches the v1 wire. |
| Protocol v2 | preview | watch-only | the SDK still gates it behind `unstable_protocol_v2`; the freshness workflow surfaces releases, and the boundary stays v1-only. Schema 1.17.0 through 1.19.0 added v2-only surfaces (`replay_complete`, `idempotencyKey` on `session/prompt`, skills, diff and elicitation tightening) that are tracked here and not adopted. |

## SDK 5.9 review

Schema 1.23 stabilized auth status and the `speed` category; 1.24 stabilized session titles. Their v1 routes and round-trip tests apply without the three former feature flags. Schema 1.23 also added the unstable quota surface, 1.24 moved MCP-over-ACP failures to ACP error codes, and 1.25 added unstable session rewind. `unstable_quota` is enabled; the session rewind flag is not, and its matrix row gives the reason. Every other entry in the range is v2-only or documentation. [Schema changelog](https://github.com/agentclientprotocol/agent-client-protocol/blob/v1.25.0/CHANGELOG.md)

SDK 5.7 stopped repeating undecodable input in error data, and its process transport now reports a child that exits during initialization with the child's exit status and stderr, waiting up to a second for the exit. `acp-host` launches agents through that transport and treats any of these errors as a failed run. SDK 5.8 answers `mcp/message` for an unavailable server with `-32002`; the bridge hosts no native MCP server. [SDK changelog](https://github.com/agentclientprotocol/rust-sdk/blob/v5.9.0/src/agent-client-protocol/CHANGELOG.md)

## SDK 5.6.1 review

Schema 1.20 stabilized plan operations and subagent sessions. Their existing v1 routes and round-trip tests apply without the two former feature flags. The schema also adopted insertion-ordered maps for unstable types. A bridge round-trip test pins header order on `providers/set`. Schema 1.21 re-exported `IndexMap`; its patch releases changed v2 Rust types and documentation. Schema 1.22 added optional MCP request attribution and tightened v1 decoding of explicitly typed MCP transports and boolean config setters. There are no new v1 methods, session update variants, or opt-in flags in this range. [Schema changelog](https://github.com/agentclientprotocol/agent-client-protocol/blob/v1.22.0/CHANGELOG.md)

SDK 5.5 adopted the stabilized types and preserved request-scoped elicitation IDs in proxy chains. SDK 5.6 added session-based admission for hosted MCP servers. Version 5.6.1 routes MCP requests by server ID even when session attribution is present. The bridge's typed request tests cover both attributed and unattributed messages. The bridge still has no native MCP server host, so the companion adoption decisions above continue to apply. [SDK changelog](https://github.com/agentclientprotocol/rust-sdk/blob/v5.6.1/src/agent-client-protocol/CHANGELOG.md)

## SDK 5.4 review

The [schema changelog](https://github.com/agentclientprotocol/agent-client-protocol/blob/v1.19.0/CHANGELOG.md) was reviewed from 1.15.1 through 1.19.0 alongside the [SDK changelog](https://github.com/agentclientprotocol/rust-sdk/blob/v5.4.0/src/agent-client-protocol/CHANGELOG.md) (5.1.0 through 5.4.0, each adopting one schema release). For v1: 1.16 stabilized client system prompts; 1.17 added `session/options`, initial config option values, `AuthAccount.description`, and session tool-call content; 1.18 added prompt suggestions, the `speed` category, initial config options on fork, and replaced the `file` plan type with `path` on markdown plans; 1.19 added session cursors and `cursorId` on fork, plus method-aware payload dispatch inside the schema crate (the SDK now delegates its aggregate dispatch to it). The only new v1 method is `session/options`. The new flags (`unstable_agent_skills`, `unstable_prompt_suggestions`, `unstable_session_cursors`, `unstable_session_options`, `unstable_speed_config_category`) are enabled per the opt-in policy. Every other entry in those releases is v2-only. SDK 5.4.0 also keeps a connection open when an incoming line is not valid UTF-8.

## SDK 5.0 review

The [schema changelog](https://github.com/agentclientprotocol/agent-client-protocol/blob/v1.15.1/CHANGELOG.md) was reviewed from 1.5.0 through 1.15.1 alongside the [SDK changelog](https://github.com/agentclientprotocol/rust-sdk/blob/v5.0.0/src/agent-client-protocol/CHANGELOG.md). Schema 1.6 added tool names; 1.7 stabilized elicitation and terminal authentication and introduced compaction; 1.8/1.9 added notices and stabilized tool names; 1.10 introduced subagents and request-scoped MCP; 1.11 stabilized notices/compaction; 1.12 removed NES and added client system prompts; 1.13/1.14 revised subagent message identity and working directories; 1.15 added status, title, archive, and proxy methods. Patch releases also tightened decoding and clarified protocol behavior.

SDK-boundary adapters explicitly select `Agent.v1()` / `Client.v1()`, use `agent_client_protocol::v1::schema`, and retain the bridge-owned callback traits. Public regression coverage lives in `acp-nats/tests/schema_1_15_conformance.rs`, `acp-nats/tests/method_routing.rs`, and `acp-nats/tests/schema_1_15_dispatch.rs`; boundary and HTTP tests exercise dispatch, cancellation, shutdown, and array rejection. These tests establish bridge behavior, not support for the deliberately excluded proxy and MCP lifecycles.

## Upgrade ritual

A version bump of `agent-client-protocol` (or the schema it bundles) is never just a version change. Every bump PR must:

1. Diff the schema changelog between the old and new pinned versions ([changelog](https://github.com/agentclientprotocol/agent-client-protocol/blob/main/CHANGELOG.md)).
2. For each added or stabilized method: add subject mapping in `acp-nats/src/nats/parsing.rs`, a handler (bridge trait method plus its match arm in the boundary dispatch and [NATS](../glossary/nats) dispatch), and tests, or add a matrix row with an opt-out rationale. The byte-stream boundary no longer needs per-method registrations: `connect_agent_boundary` routes through the SDK's `ClientRequest`/`ClientNotification` enums, so a method missing from its match answers `method_not_found` instead of being silently unreachable (see [ADR#0020](../adr/0020-acp-sdk-1x-boundary-and-bridge-traits.md), amendment of 2026-07-09).
3. For each added field or `session/update` variant: add a round-trip test through the bridge. Typed re-encode means unmapped fields are silently dropped, so a green compile proves nothing about coverage.
4. For each new unstable flag: enable it per the opt-in policy and wire it. A flag that only exists in a schema release above the SDK's exact pin cannot be enabled; move the direct schema dependency in lockstep with the SDK's requirement and record the gap as a matrix row instead.
5. Update the `## Companion crates` table with the new versions, and re-evaluate every row marked `no`. Companions release in lockstep with the core crate, so a bump is exactly when a gap that blocked adoption may have closed. The freshness task parses that table, so leaving it stale disables the check.
6. Update this document (matrix and spec position table) in the same PR.

The scheduled freshness workflow (`.github/workflows/acp-freshness.yml`) embeds this checklist in the issue it files when drift is detected.
