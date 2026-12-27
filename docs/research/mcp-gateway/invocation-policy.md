# Who may invoke a managed MCP tool?

This proposal covers agent sessions using a project-owned connection.
It answers the [gateway authorization question](./gaps.md#authorize-the-selected-action-again)
for a specific caller, server, connection and pinned tool. Personal delegation
and workload grants have additional rules. Do not infer their authority
from an agent's ancestry.

## Where permissions combine

A support agent can reach a ticket server. Its session pins `lookup` and
`close`. The server owner allows both, but the connection permit allows only
`lookup`. List only `lookup` and reject a direct call to `close`, even if
the provider credential can perform both actions.

The proposed server and tool checks sit alongside the existing
[connection policy contract](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/proto/trogonai/policy/connection_permissions/v1alpha1/permission_policy.proto).
Every row below must pass for the same resolved target.

| Check | What must hold |
| --- | --- |
| Caller and standing | The verified principal owns the session. Tenant, project, connection, app and release are eligible. No applicable hold blocks the agent. |
| Server access | An explicit rule admits this principal to the selected server. Missing server authority denies every tool on it. |
| Tool access | The [reviewed publication](./tool-publication.md) is exposed. Any additional tool rule must pass. A tool rule cannot reopen a denied server. |
| Admission | The binding includes the exact owner, upstream name, tool ID, version and digest. The resource, profile, authorization generation and grant remain valid. |
| Connection use | One applicable permit covers the whole use, including mode, target, connector and every applicable ceiling. |
| Dispatch | Current provider evidence matches the pin. The responder enforces its own business permissions on the requested action and object. |

The definition owner should classify effects during review. For example,
a tool that closes tickets changes state even if its provider marks it
read-only. Require an explicit tool rule for writes and unclassified effects.
For a reviewed read-only lookup, this proposal permits inheritance of server
access when no narrower tool rule exists. An allowlist still excludes every
tool it omits. This default needs a policy decision before implementation.

## Which permit counts?

At admission, resolve the connection once. Evaluate the agent's own permits
and those of its ancestor nodes as alternatives. A delegated child uses its
own agent's chain. Record the nearest policy history with a complete match.
An empty mode set covers HTTP proxy use only. Require explicit `MCP_SESSION`.

Consider a credential with `read` and `write` scopes. The agent's permit
allows `lookup` but caps scopes at `read`. Its ancestor's permit allows both
scopes but only `close`. Neither authorizes `lookup`. Combining the scopes
from one with the tool list from the other would manufacture authority.
A narrower scope ceiling cannot strip privileges from a credential.

If the ancestor adds `lookup`, its permit can independently admit the use.
A narrower agent permit does not cancel an ancestor permit. To stop access,
withdraw every applicable path or use an applicable hold. A new permit can
never expand the tool pins already in a session.

At use time the [broker](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/credential/trogon-secrets-service/src/broker/admission.rs#L980-L1010)
checks the recorded subject's policy at the admitted revision or later.
If that history no longer admits the use, require fresh admission before
relying on a different history. A present MCP ceiling must contain tools
under the [broker ceiling check](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/credential/trogon-secrets-service/src/broker/admission.rs#L1103-L1151).
That check establishes a nonempty list. The trusted executor must still
match the exact case-sensitive name within the same qualifying permit.
With no ceiling, the other checks above still apply.

## When authority changes

Follow the projection freshness rule in [draft ADR 0096](../../adr/0096-connection-use-by-agents.md).
Measure age from the projector heartbeat. Refuse new work when the source
is unavailable or older than the configured bound, which cannot exceed
330 seconds. Never extend the window by reading a cached entry again.
A successful provider refresh cannot refresh policy evidence.

Recheck authority before dispatch. A withdrawal visible to that check
blocks the send. A policy write can take time to reach the reader, so
measure propagation separately from the decision after observation.
If a hold arrives after dispatch, preserve the journal outcome and block
the next call. Do not claim that revocation undid the first effect.

Record the decision stage, principal, target, pin, observed policy revision
and invocation reference in protected audit evidence. Keep rejected tool
names and policy details out of responses to unauthorized callers.
