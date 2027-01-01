# Documentation

Browse the [documentation home](./index.md) for the full project navigation.
Documents distinguish proposed architecture, normative contract reference and
runtime acceptance evidence.

Explore [the TrogonAI stack](./stack.md) for the tools that model behavior,
execute decisions, store events, deploy services, and observe them.
Follow a Scheduler rule [from Atlas to production](./journey.md) to see
what the team can check before coding, against the implementation and after deployment.

## Agent teams

[Follow a checkout fix](./product/agent-teams.md) through a private handoff,
a review channel and a tester reassignment. The interactive example uses
sample data to explain the proposed coordination model.

Read [Supervising running agents](./research/agent-platform/agent-supervision.md)
to see what a Board reviewer can learn from a task, who can answer a
permission request and what happens when a browser disconnects.

## Harness

The [Harness product page](./product/harness.md) shows how an application embeds
an agent and decides which tools it can call. [Use the Rust SDK](./how-to/harness/use-the-rust-sdk.md)
for a native application, [embed the Wasm component](./how-to/harness/embed-session.md)
in Wasmtime, or [run your first turn](./get-started/harness/first-turn.md) from
the terminal. The [documentation map](./reference/harness/documentation-map.md)
links to the other interfaces and their contracts.

[How the harness composes FreeHand and Pi behavior](./architecture/harness/styles.md)
explains which choices each binary makes and how to compare it with the upstream agent.

## Credential Broker

[Follow a Linear issue lookup](./product/credential-broker.md) to see how a
trusted relay uses a connected account. [Read a credential acquisition](./get-started/credential-broker/read-an-acquisition.md)
walks through an example on disk. The [broker contract](./reference/credential-broker.md)
defines the authority checks and what a caller can recover after a lost reply.

## Protocols

- Understand [how A2A, ACP and MCP fit together](./architecture/agent-protocols.md).
- Review the [managed MCP gateway roadmap](./research/mcp-gateway/roadmap.md) and [research](./research/mcp-gateway/index.md).
- Look up [protocol support, transports and known gaps](./reference/agent-protocols.md).
- Look up the [Files sealing lease wire contract](./reference/files-sealing-leases.md).
- Check the detailed [ACP conformance matrix](./architecture/acp-conformance.md).
- Follow the [Rust crate conventions](./architecture/rust-crate-conventions.md) when changing a crate.
- Browse the [protocols product showcase](./product/protocols.md).

## Generic webhooks

The [gateway webhook reference](./reference/gateway-webhooks.md) describes
dynamic endpoint registration, request authentication, and the durable delivery
contract that other systems consume.

## Sandbox

- Explore the [Sandbox product](./product/sandbox.md) to see what an agent can do with a lease and which workers are available in source.
- Read the [Sandbox client architecture](./architecture/sandbox-foundation.md) to see how a request reaches a worker and how clients release resources.
- Compare [sandbox providers](./reference/sandbox-providers.md) by runtime and implementation status.

## Board

- See how a release team uses [Board](./product/board.md) to triage issues and review worker results.
- [Hand an issue to a worker](./get-started/board/first-worker-handoff.md) and read its answer in the issue discussion.
- [Run the autonomous demo](./get-started/board/autonomous-demo.md): one command runs a Board task through a sealed agent and checks the answer.
- See how Board uses [JetStream and tenant identity](./architecture/board.md).
- Explore [Board RPC over HTTPS and NATS](./research/console/board-sdk.md), a proposal to reuse the ConnectRPC client and expose native NATS subscriptions separately.
- Follow the [tenant setup and authenticated smoke test](./how-to/board/run-for-a-tenant.md).
- Configure the [protocol compatibility mount](./how-to/board/protocol-compatibility.md).
- [Deploy the Console with Board](./how-to/board/deploy-the-console.md) so people reach Board from one Console hostname.

## Scheduler

Browse the [scheduler product showcase](./product/scheduler.md) for what a
schedule does and what is built so far. The [scheduler library contract](./reference/scheduler.md)
covers ownership, NATS commands, queries, delivery headers and late runs.
[Run the T3 Code scheduler](./how-to/run-t3code-scheduler.md) to serve a NATS client.
[Run the T3 Code task service](./how-to/run-t3code-tasks.md) to keep T3 Code's
scheduled tasks and their runs beside it.
[Connect the Console to the scheduler](./how-to/connect-console-to-scheduler.md)
covers the settings, permissions and limits of the live schedule screens.

## Development verification

[Verify scheduler decisions with Hydro](./how-to/verify-scheduler-with-hydro.md)
explores client command orderings and exercises the production scheduler domain
deciders for each order. Its scope is separate from broker and processor recovery.

## Workload identity

Start with [Workload identity and portable trust](./architecture/workload-identity.md)
for workload terminology, SPIRE responsibilities and independent authorization.
The [runtime reference](./reference/workload-identity.md) and
[deployment procedure](./how-to/deploy-workload-identity.md) distinguish
implemented foundations from deployment acceptance. The governing
[ADR#0098](./adr/0098-attested-workload-identity.md) remains draft.

The [configuration contract reference](./reference/workload-identity-configuration.md)
maps existing and proposed protobuf owners, saved workflow identity requirements,
run admission, exact artifacts and approval boundaries.

Use [Operate workload registration](./how-to/operate-workload-registration.md)
to connect a protected approval controller and recover a producer, and
[Integrate workload identity](./how-to/integrate-workload-identity.md) to retain
current identity through a trusted host's handshakes and established sessions.

The [portable identity research](./research/workload-identity/README.md)
connects the [federation proposal](./research/workload-identity/federation.md)
with the [identity/KMS adapter roadmap](./research/workload-identity/adapter-roadmap.md).
It records optional environment/provider profiles, existing implementation,
ADR decisions still needed and acceptance gates. These proposals do not change
ADR status or establish deployed adapter support.

## Third-party connections

- [Receive LiveKit room and recording events](./product/connectors/livekit.md) through the gateway.
- [Receive Enroute Git push events](./product/connectors/enroute.md) through the gateway.
- Understand the [architecture](./architecture/third-party-connections.md).
- Look up [security defaults](./reference/connector-security-profile.md),
  [resource parents](./reference/connector-resource-parents.md),
  [account identity](./reference/connector-account-identity.md),
  [MCP authorization](./reference/connector-mcp-authorization.md),
  [MCP execution](./reference/connector-mcp-execution.md),
  [control API](./reference/connector-control-api.md),
  [HTTP transport](./reference/connector-http-transport.md),
  [binding integration](./reference/connector-binding-integration.md),
  [relay recovery](./reference/connector-relay-recovery.md) and
  [conformance](./reference/connector-conformance.md).
- [Add a provider](./how-to/add-a-connector-provider.md),
  [connect/reconnect](./how-to/connect-a-provider.md),
  [integrate HTTP use](./how-to/integrate-connector-http.md) or
  [operate recovery and erasure](./how-to/operate-connectors.md).

The linked connector ADRs remain drafts. Contract and fixture validation does
not establish a deployed service or provider approval.
