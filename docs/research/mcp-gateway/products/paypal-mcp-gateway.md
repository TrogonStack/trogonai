# PayPal MCP Gateway

[What We Learned Building PayPal's MCP Gateway](https://developer.paypal.com/community/blog/PayPal_MCP_Gateway/)
was published on 2026-10-08 and retrieved on 2026-12-27. PayPal reports close
to 200 active servers, 3,318 callable tools and more than 3.6 million calls in
the preceding month. These figures describe PayPal's workload. They supply
no latency target or capacity estimate for TrogonAI.

## How a tool becomes visible

PayPal separates the "capability journey" from the "request journey".
Teams register a packaged server or use an adapter for an existing API.
Checks cover source, dependencies, delivery and tool metadata. Reviewers
can inspect findings such as hidden characters or descriptions that
misrepresent behavior. Sensitive servers require manual review. The server
team owns the action, its data contract and operational health.

## How a caller reaches a tool

PayPal says "Discovery never replaces the final authorization check."
The gateway establishes the caller's identity. The model starts with
`tool_search`, which returns relevant authorized candidates and their
schemas, and `execute_tool`, which selects an exact server and tool.
The gateway checks access again and prepares authentication for that
destination. Server teams can enforce central IAM roles through an Auth SDK
at server or tool scope. Runtime checks can inspect arguments and responses.
PayPal distinguishes review decisions, automated findings, traces and audit
events.

The article leaves token handling, ranking, policy conflict resolution and
session recovery unspecified. It acknowledges the extra search step and
publishes no comparative measurements of selection accuracy or latency.

## Implications for TrogonAI

Our inference is that the most useful test crosses the gap between search
and execution. If an operator withdraws access after a model receives a
schema, the old selection must produce no downstream call. An exact tool
reference identifies the target. Current authority determines whether the
caller may use it.

The [gateway gap assessment](../gaps.md) applies that test to TrogonAI.
The meta-tool names are an interface option. A client that already discovers
tools lazily can use the same authorization rules through its existing API.
