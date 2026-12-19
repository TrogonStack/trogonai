# Agent platform research corpus

This corpus is the frozen research input behind the platform's
agent-architecture decisions: an industry study of agent products plus the
running record of the design discussion that followed it. Where a
conclusion here differs from an accepted record in the
[ADR index](../../adr/index.md), the ADR is authoritative.

## Method

The [research prompt](./RESEARCH_PROMPT.md) is preserved so the shared scope
and evidence rules behind each product dossier remain reproducible.

## Product dossiers

- [ADK + A2A](./products/adk-a2a.md)
- [AWS AgentCore Harness](./products/aws-agentcore-harness.md)
- [Bedrock AgentCore](./products/bedrock-agentcore.md)
- [Claude Code Agent SDK](./products/claude-code-agent-sdk.md)
- [Claude Managed Agents](./products/claude-managed-agents.md)
- [Cloudflare Agents](./products/cloudflare-agents.md)
- [CrewAI](./products/crewai.md)
- [DeepSeek Harness](./products/deepseek-harness.md)
- [Devin](./products/devin.md)
- [Google Agent Executor (AX)](./products/google-ax.md)
- [Guild](./products/guild.md)
- [Hermes Agent](./products/hermes-agent.md)
- [IronClaw (NEAR AI)](./products/ironclaw.md)
- [Jido](./products/jido.md)
- [kagent](./products/kagent.md)
- [LangChain Deep Agents](./products/deep-agents.md)
- [LangGraph Platform](./products/langgraph-platform.md)
- [LangSmith Managed Deep Agents](./products/managed-deep-agents.md)
- [LiteLLM](./products/litellm.md)
- [Netclaw](./products/netclaw.md)
- [OpenAI Agents API](./products/openai-agents-api.md)
- [OpenAI Agents SDK](./products/openai-agents-sdk.md)
- [OpenClaw](./products/openclaw.md)
- [OpenComputer](./products/opencomputer.md)
- [Standard Agents](./products/standard-agents.md), a later version-pinned study
  of its portable package and runtime specification, with a
  [primary-source ledger](./sources/standard-agents.md)
- [Vercel](./products/vercel.md)

## Contract impact

- [Contract impact: OpenAI Agents API](./contract-impact-agents-api.md),
  the dossier findings read back against `proto/trogonai/agents/agents/v1alpha1`
  and `proto/trogonai/session/sessions/v1alpha1`. Analysis only; every
  proposed change is gated on an ADR.
- [Contract impact: Standard Agents 0.2.0](./contract-impact-standard-agents.md),
  a later comparison with the inspected platform checkout, separating executable
  infrastructure, draft contracts, semantic mismatches and adoption evidence.

## Synthesis

- [Synthesis: what the industry means by "agent"](./synthesis.md), the
  cross-product convergence and divergence analysis drawn from the dossiers
  above.

## Decision record

- [Agent Service: design questions and answers](./decision-record.md), the
  running Q&A (Q1 through Q26) that turned the synthesis into directional
  design decisions, including the mistakes surfaced along the way and where
  the design is heading next.

## Agent supervision

[Supervising running agents](./agent-supervision.md) follows a Board reviewer
from a task to a live permission request and a terminal handoff. The
[capability matrix](./agent-supervision.md#capability-matrix) identifies
what Board, Harness, Console and Sandbox support today and recommends
which gaps to address first.

## Later research on the same providers

The [provider agent contracts corpus](../provider-agent-contracts/index.md)
re-studied three of the products above, plus xAI, against a narrower question:
how each provider designs sessions, agents, and vault secrets. It goes deeper
on credentials than the dossiers here and does not revise them.
