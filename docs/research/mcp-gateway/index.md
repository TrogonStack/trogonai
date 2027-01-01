# MCP gateway research corpus

This corpus is the research input behind the platform's MCP edge: how
production platforms put one gateway between agents and many tool servers,
what a registry behind that gateway owns, and which of those responsibilities
this repository has already decided or still owes. Where a conclusion here
differs from an accepted record in the [ADR index](../../adr/index.md), the
ADR is authoritative.

Start with the [delivery roadmap](./roadmap.md) for decisions, dependencies
and release gates. The [gap assessment](./gaps.md) links each proposed
change to the implementation that motivated it.

The [publication proposal](./tool-publication.md) covers who can expose a
reviewed tool. [Catalog drift](./catalog-drift.md) covers what happens when
a provider changes it after admission.

The [invocation policy](./invocation-policy.md) proposes how permissions
combine. [Authorized discovery](./authorized-discovery.md) applies those
checks to listings, search and pagination.

[Runtime guardrails](./runtime-guardrails.md) cover which provider results
may reach an agent. [Invocation audit](./invocation-audit.md) explains how
to investigate a missing result without repeating an action.

[Session recovery](./session-recovery.md) separates a lost transport from
an interrupted provider action. The [failover cases](./failover-cases.md)
describe evidence required across replicas.

## Method

Each dossier quotes its primary source, dates the retrieval, and marks every
inference as ours. Sources with no public repository are studied through
their published engineering write-ups and documentation. Gateway material
already captured in other corpora is linked rather than restated.

## Product dossiers

- [PayPal MCP Gateway](./products/paypal-mcp-gateway.md)
- [Uber MCP Gateway](./products/uber-mcp-gateway.md)
- [LiteLLM MCP Gateway](./products/litellm-mcp-gateway.md)
- [MCPFS](./products/mcpfs.md), shell discovery and invocation of MCP tools,
  with filesystem access to resources and skills.

Gateway evidence held in neighbouring corpora:

- [Bedrock AgentCore](../agent-platform/products/bedrock-agentcore.md),
  AgentCore Gateway as a virtual MCP server over targets.
- [OpenAI Agents API](../agent-platform/products/openai-agents-api.md),
  hosted `mcp` tool, `allowed_tools`, and deferred tool loading.
- [xAI platform](../provider-agent-contracts/products/xai-platform.md),
  caller-held MCP tokens and `tool_search`.
- [Guild](../agent-platform/products/guild.md), progressive disclosure of
  skills.

## Synthesis

[Synthesis](./synthesis.md): convergence and divergence across the dossiers,
the decisions this repository still owes with the ADRs that constrain each
one, and the commitments it already holds that the industry evidence does
not.
