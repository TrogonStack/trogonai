# What TrogonAI needs for a shared MCP gateway

Start with one authenticated caller invoking one approved read-only tool.
Prove that revoking access between discovery and invocation prevents the
call. Until that works through the shared endpoint, adding semantic search
would make tools easier to find without establishing who can use them.

This is a proposed implementation sequence based on the
[PayPal case study](./products/paypal-mcp-gateway.md) and a source review of
[TrogonAI at 7804049e9e](https://github.com/TrogonStack/trogonai/tree/7804049e9e058f09652ee045dbfb527dc9ec8d9d).
It covers the Streamable HTTP to NATS bridge and components that could serve
a managed route. Deployment controls and live provider behavior were outside
this review. The [research synthesis](./synthesis.md) records wider design
questions. Draft ADRs below describe proposals.

## Where the existing pieces stop

| Boundary | Evidence in this revision | Work remaining at the shared endpoint |
| --- | --- | --- |
| Inbound caller | The [HTTP listener](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/mcp/mcp-nats-server/src/main.rs#L38-L46) opens a shared NATS connection. The [runtime](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/mcp/mcp-nats-server/src/runtime.rs#L40-L100) validates hosts and generates peer IDs. | Authenticate the caller, bind the session to that principal and enforce its publishing rights. A peer ID identifies a transport participant. |
| Discovery and routing | The [bridge](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/mcp/mcp-nats-server/src/runtime.rs#L425-L454) forwards calls and lists to the configured server. [Harness tests](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/harness/trogonai-harness-mcp/src/access_policy/tests.rs) already reject unseen tools and tools that moved servers. | Give clients a filtered view across approved servers. Bind selection to the same owner, server and definition through execution. |
| Publication | [McpToolDefinitionPin](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/proto/trogonai/connections/types/v1alpha1/mcp_tool_definition_pin.proto) names the owner and reviewed definition. [McpExecutionBinding](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/proto/trogonai/connections/types/v1alpha1/mcp_execution_binding.proto) requires current exposure and permission. | Identify the authoritative publisher and connect its review, withdrawal and revision history to the bridge. A backend listing supplies evidence only. |
| Managed execution | The [connector relay](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/connector/trogon-connector-relay/src/execution/journaled_mcp.rs) composes durable audit acceptance, broker acquisition, live checks and acknowledged send intent. [Relay tests](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/connector/trogon-connector-relay/src/execution/journaled_mcp/tests.rs#L573-L785) cover refusal and uncertain outcomes. | Demonstrate the full route from an authenticated MCP client to that executor. A generic NATS forward gives no such assurance. |
| Session continuity | The bridge uses a local session manager. [Protocol boundaries](../../reference/agent-protocols.md#mcp) describe ordinary NATS subscriptions. | Define what a client does after replica loss and how it learns the outcome of an interrupted call. |

## First release gate

Use a disposable backend that records calls and a second principal with no
access. Keep the existing transport usable for explicitly trusted deployments.
Expose the managed route only after the following checks pass together.

### Bind the caller before discovery

Resolve [draft ADR 0087](../../adr/0087-mcp-acp-caller-identity-from-subject-and-edge-credential.md)
for the HTTP listener and NATS responders. The [caller admission proposal](./caller-admission.md)
spells out renewal, expiry and broker isolation. Carry the verified principal through
broker permissions and the responder's authorization decision. Keep browser
Origin validation separate from caller verification.

**Acceptance.** A missing or expired credential produces no backend request.
A different principal cannot resume the session. A direct bus request outside
the caller's permitted subjects fails even when it names a valid server.

### Publish a reviewed definition

The [tool publication proposal](./tool-publication.md) starts with an
explicit owner-approved record containing the target, exact
definition digest, exposure state and review evidence. Inspect descriptions,
annotations and schemas before publication. Record who approved a change
and which revision it replaces. Keep the searchable view derived from these
records. Decide which changes need manual review before automating onboarding.

**Acceptance.** A newly advertised tool stays hidden until approved. A changed
schema or description cannot silently replace a session pin. If the upstream
can no longer serve the reviewed definition, block the call. Withdrawal takes
effect for existing sessions. Restoring a prior definition creates a new
reviewable revision. See [draft ADR 0025](../../adr/0025-agent-definition-data-ownership.md).

### Authorize the selected action again

The [invocation policy proposal](./invocation-policy.md) explains how server
access and connection permits combine. For an agent session, intersect
current owner exposure, the admitted tool
pins and live caller policy before returning names or schemas. Apply the
same constraints to direct calls. Treat server restrictions as a ceiling
that tool rules can narrow. Require the responder to enforce its own business
permissions. For managed external calls, resolve the approved resource and
credential role from the binding and use the [connector authorization
profile](../../reference/connector-mcp-authorization.md) and
[draft trusted MCP boundary](../../adr/0096-connection-use-by-agents.md#_7-trusted-mcp-use-retains-its-protocol-aware-session-boundary).

**Acceptance.** Run this sequence through the client endpoint and assert
the backend call count after each action.

| Action | Expected observation | Cumulative calls |
| --- | --- | ---: |
| An authorized caller lists and invokes the approved lookup | Only the approved definition appears. The expected backend receives the call. | 1 |
| A second caller lists tools and requests the lookup by name | No matching metadata and no execution | 1 |
| The first caller discovers the lookup again, then loses permission before calling | The stale selection is denied and fresh discovery omits it | 1 |
| The caller retries through a different server or generic proxy route | No substitute destination or credential use | 1 |

Repeat with access intact and two servers advertising the same name. An
ambiguous selection must fail or resolve through an explicit server binding.
A destination must never receive the inbound gateway credential.

### Make the outcome explainable

Correlate caller, session, reviewed definition, authorization decision,
invocation and terminal outcome across the edge and relay. Keep publication
findings separate from runtime decisions. The [runtime guardrails proposal](./runtime-guardrails.md)
covers argument validation and when to withhold provider output.

**Acceptance.** Audit records distinguish a refusal before send, an unknown
provider outcome and a completed action with withheld output. A lost send
acknowledgement cannot trigger an automatic second effect. Check traces and
audit records for credential and raw payload leakage.

## Expansion after the first route

- **Additional servers and clients.** Add a second backend and verify pagination,
  duplicate names, cancellation and catalog changes through standard MCP.
  Document how stdio and direct bus clients enter the same policy boundary or
  remain isolated from managed destinations.
- **Discovery at scale.** Compare filtered `tools/list` with a bounded search
  and exact invocation interface. Use identical tasks, allowed sets and
  distractors. Measure correct tool selection, context tokens, total round
  trips and end-to-end latency including search. Reject any result that leaks
  excluded metadata. Choose semantic ranking only if it improves the complete
  task over simple matching.
- **Replica recovery.** Start with [session expiry and reconnect](./session-recovery.md).
  Kill the serving replica during a call and verify that a new session
  reauthenticates and recovers the recorded outcome without replaying the
  effect. Require this evidence before enabling shared session routing.
