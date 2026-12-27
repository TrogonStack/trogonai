# Who can publish an MCP tool?

This proposal covers the [publication gate](./gaps.md#publish-a-reviewed-definition)
for managed tools. A provider can advertise a new tool at any time. Only the
definition owner can decide which interface agents may see. Changing an
agent's permissions stays a separate decision.

## Which identity survives a refresh?

Consider two projects that each publish a tool called `lookup`. A project
administrator who approves one definition must never change the other. The
existing contracts carry the facts needed to keep them apart.

| Contract | What the publisher and reader must preserve |
| --- | --- |
| [ToolDefinitionParent](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/proto/trogonai/tools/types/v1alpha1/resource_parent.proto) | The immutable platform or project namespace participates in every key. Determine tenant context independently from authenticated authority. |
| [ExactToolVersionPin](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/proto/trogonai/agents/agents/v1alpha1/dependencies.proto#L106-L117) | Resolve a selector to a tool ID, immutable version and definition digest at admission. Reject moving aliases in an exact pin. |
| [McpToolDefinitionPin](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/proto/trogonai/connections/types/v1alpha1/mcp_tool_definition_pin.proto) | Carry that parent and pin alongside the exact, case-sensitive upstream name. Verify the selected resource separately through the execution binding. |

Store reviewed versions under the owner namespace, tool ID and exact
version. Verify the digest on read. Never search other parents when a
lookup misses. A move to another project requires a new publication there
and explicit withdrawal at the original owner if access should end.

The definition owner retains the reviewed interface. The connector owns
the mapping to an upstream resource. The agent declares its dependency,
as proposed in [draft ADR 0025](../../adr/0025-agent-definition-data-ownership.md).
The gateway consumes these records. An [ARD catalog](../../adr/0012-ard-compatible-discovery-catalog.md)
can advertise a server without making its tools executable.

## What does an approval cover?

Start with explicit owner review for each managed publication. Bind the
decision to the proposed content, destination mapping and expected current
revision. An existing approval for a tool name cannot approve a changed
description or a new destination.

| Action | Required evidence | Observable result |
| --- | --- | --- |
| Observe | Complete discovery for a known principal and resource | A candidate is available to reviewers. Model visibility stays unchanged. |
| Propose | Owner namespace, expected revision, exact name, target, proposed definition and diff | Reviewers can compare the candidate with the active version, including removed fields. |
| Approve | Authorized reviewer, exact candidate digest, reviewed mapping, findings and disposition | The approved version is immutable. It starts unexposed. |
| Expose | Current owner authority, approved version and matching resource evidence | Eligible sessions can discover it subject to admission and live policy. |
| Withdraw | Current owner authority and the affected publication | Stop new discovery and calls through existing pins. Retain the decision history. |
| Restore | A new review of a prior definition against the current destination | Publish a new revision linked to the historical one. Old grants stay unchanged. |

Review every model-visible field, including descriptions, input and output
schemas, annotations and parameter-header mappings. Show hidden characters
and changes to defaults explicitly. Reject ambiguous definitions and
unsupported required behavior. Keep the review record separate from the
definition digest so a reviewer change cannot alter the interface identity.

Apply the expected revision check when committing a decision. If two
reviewers start from version A and the first publishes B, the other cannot
replace B with C using an approval based on A. Require a fresh diff against
B. A withdrawal concurrent with approval must survive until an explicit
exposure decision against the new state.

See [catalog drift](./catalog-drift.md) for how existing sessions react to
withdrawal, replacement and incomplete discovery.

## What still needs a decision?

The wire types identify a reviewed definition. They leave the publisher's
write API, reviewer permissions and canonical serialization open. Before
enabling publication, agree on the exact digest input and publish shared
test vectors for object key order, omitted fields, Unicode and schema
annotations. Require independent readers to reproduce the digest. Even
a matching definition cannot prove that the provider implementation still
behaves as reviewed.
