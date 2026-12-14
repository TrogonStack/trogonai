# Session confinement

This package adds a trusted host boundary for private model calls, structured WASM tools, and raw shell commands.
The host loads one policy before it starts the agent and retains that policy outside the guest.
`SessionHost` owns the effect adapters, resource budgets, reviewer, and denial sink.

## Admission and privacy

`SessionPolicy` composes with `trogon-policy-eval` through `RequestRuleEngine`.
Its privacy ceiling can only narrow existing platform permits, ceilings, and holds.
It never grants a missing platform entitlement.

Every destination has an exact host, port, and administrative location class.
Local-only policies refuse subscription destinations, including incidental model routes.
Worker, reviewer, title, summary, compaction, embedding, and search calls each require an explicit route.

The execution network is the intersection of the privacy destinations and execution allowlist.
A broad execution allowlist cannot override a narrow privacy policy.
Undeclared routes fail closed, and provider errors cause no fallback or automatic retry.

The generic egress ceiling applies privacy limits to platform connection admission.
Tool dispatch additionally applies execution limits, so a denied guest network does not prevent the trusted host from calling its admitted local model.
Unsupported delegation is refused because child policy and context transfer need their own admission.

## Tools and review

Each structured tool names a digest-pinned WASM component and its own file and network capabilities.
File grants require an explicit access mode, and network grants must fit the privacy and execution intersection.
Unknown tools and unknown capability fields are refused.
File grants also refuse every lexical spelling of the host root, including `/.` and `//`.

Raw shell grants require `MicroVm` or `FullVm` isolation and mandatory egress enforcement.
`ShellGrant::constrain_lease` projects the grant onto the existing broker request and refuses host mounts, credentials, mutable images, and native escape options.
It caps CPU, memory, and lease lifetime, disables snapshots, and requests output-history disposal.

Deterministic admission runs before any model review.
The reviewer returns `NoVeto` or `Veto`, with no permission-granting result.
An unavailable reviewer refuses the action and records a denial.
Empty commands and commands containing NUL receive `CommandShape`; oversized commands receive `PayloadLimit`.

## Ownership and audit

`SessionHost` exposes no policy setter and no adapter getter.
A changed policy fingerprint requires a new session, and `close` permanently refuses subsequent requests.
Denial receipts contain the host-selected session ID, policy fingerprint, operation class, and typed reason.

Prompts, commands, paths, tool arguments, and destination names are absent from denial receipts.
The host supplies a protected local audit sink and awaits its acknowledgement.
An audit failure never admits the refused effect.

## Native integration and acceptance

The asynchronous adapter traits fit native hosts without selecting an async runtime.
Provider adapters must serialize the exact admitted route and pin destination resolution without redirects or hidden calls.
WASM adapters must verify component digests, open confined directory handles, and instantiate fresh guests with only their admitted capabilities.

VM adapters must use `constrain_lease` on the real broker request and enforce every remaining command limit, including the process ceiling.
An adapter must refuse execution when its worker cannot enforce the complete grant.
Broker credentials, policy documents, audit records, and private storage stay outside the agent's filesystem and address space.

This package supplies the host admission and dispatch library, with recording adapters in its tests.
Provider gateway inference, production effect adapters, protected storage, and deployment isolation still need their native acceptance evidence.
The existing managed-model Session plan profile remains unchanged and continues to refuse unsupported capabilities.

## Configuration and checks

Version 1 JSON is an administrative input for this library.
It is not a new AgentConfiguration or SessionExecutionPlan wire contract.
`LimitsInput` keeps numeric wire fields and converts them into separately validated resource types during policy compilation.
The distinct types prevent swapping durations, memory sizes, payload sizes, process limits, and call budgets in `Limits::new`.
Out-of-range limits return `PolicyError::Limits`; malformed JSON retains its deserialization error.
`tests/support/mod.rs` contains a complete synthetic document that the dispatcher tests parse through the public API.
`examples/private-session.json` is a parser-tested configuration with all model purposes and a network-denied shell.
Its address and component digest are placeholders that require administrative replacement before use.

Run these commands from `rsworkspace`:

```sh
cargo test --locked -p trogon-session-policy
cargo clippy --locked -p trogon-session-policy --all-targets -- -D warnings
cargo fmt -p trogon-session-policy --check
```

From the repository root, `mise run check:session-policy` runs these same focused checks.

The crate also declares the native Bazel target through `workspace_crate()`.
Tests exercise real policy evaluation and dispatch with recording effect adapters.
They establish admission behavior, not native operating-system isolation or a deployed provider service.

## Tools outside the sandbox

`host_tools::HostToolBroker` adds a session-scoped boundary for registered tools that act outside an agent's sandbox.
Use it for desktop, browser, filesystem, or service adapters that already hold the required platform permissions.
The broker creates no native executor, network transport, credential store, or platform entitlement.
The adapter retains its native handles and credentials outside the agent.
The existing VM requirement for raw shell commands remains unchanged.

Each `ToolGrant` pins an adapter revision, an input schema, exact registered resource handles, and permitted effects.
The broker checks the schema and the adapter's resolved resources before any model review.
Schema retrieval is refused in code, including when another consumer enables HTTP or file retrieval in `jsonschema`.
Preparation must resolve real targets and enforce platform permissions without performing the proposed effect.
A proxy or deferred tool must resolve its leaf action before preparation, with the leaf schema and target state retained for execution.
Register no unrestricted shell, script, or delegation adapter that bypasses the existing confinement rules.

`ReviewPlan` selects fixed checks alone, a decision model, an LLM, both models, or a decision model with an LLM fallback.
The decision model uses the explicit `decision_reviewer` route, and the LLM uses `reviewer`.
Undeclared routes and invalid or unavailable reviews refuse the call without fallback.
Thresholds belong to host policy and require evaluation on the intended workload.
They do not establish that a model's judgment is correct.
Review adapters must use their supplied route and provide no execution tools to either model.

Every call produces a private `ReviewRecord` with separate findings from fixed checks, the decision model, and the LLM.
The record retains the action, target evidence, policy and adapter fingerprints, model identity, structured outputs, and short explanations.
Checks that did not run remain explicit.
The host saves and displays the findings before it requests user approval, including when the action is blocked.
Detailed records are private application data and must stay out of telemetry and public diagnostic exports.
The separate `AuditRecord` retains only call identity, phase, and typed refusal reasons.

Use the existing host question and tool-approval flows.
For T3, display findings through the existing tool update and request approval through `session/request_permission`.
An ordinary clarification question does not authorize a tool call.
`HumanApprover` receives the exact action and its complete review record.
Its response must match the host-generated binding for that call, including arguments, target state, policy, and expiry.
Replayed, stale, mismatched, and expired approvals are refused.
Automatic approvals and session-wide grants cannot satisfy `HumanApprover`.
If the host transport cannot establish an explicit user response, the adapter must refuse the action.

Model rejections refuse execution by default.
A trusted grant can select `ModelRejectionHandling::AskHuman` to let the user override a model rejection for one exact action.
The user must return the distinct `OverrideModelRejection` response after seeing the rejected findings.
An ordinary `Approved` response cannot override a model rejection.
This setting never permits an override of fixed resource grants, schema failures, missing reviews, revoked sessions, or changed targets.
`UncertaintyHandling::AskHuman` separately permits approval of valid uncertain judgments.
Both selected model checks finish before the approval request, and the record preserves their original findings beside the user's decision.
An adapter can require additional human approval for a resolved leaf action, but cannot remove a grant's approval requirement.

Execution consumes the prepared call and requires another native state check at the effect boundary.
The adapter must hold the target identity and enforce the live `ExecutionGuard` when it commits the effect.
Refuse adapters that cannot meet this contract.
Output passes through a bounded local scanner before reaching the agent.
A withheld output or an uncertain execution result is distinct from a refused action and must not trigger automatic replay.
The host must supply native acceptance evidence before it enables an adapter.

Authenticated user feedback can attach to the retained session, call, and binding through `record_feedback`.
The host stores the feedback with the review history and can use it to build evaluated datasets.
A user override is a decision, not proof that the action was safe.
Feedback does not update live grants, reduce thresholds, change models, or start training.
The broker's review budget is an additional ceiling, so review adapters must also use the parent session's existing model accounting.
The recording-adapter tests establish this library contract and do not establish desktop safety, browser safety, or native transport authentication.

### Review settings from a local client

A compatible T3 launcher can pass a JSON object in `T3CODE_SANDBOX_REVIEW`.
The optional fields are `policy`, `decisionModel`, and `reviewModel`.
The trusted host must deserialize the object as `ReviewSelection` and check
`matches` against its registered profile, session policy, and grant review plan.
Reject malformed input and mismatches before starting the session.
Keep the host defaults for omitted fields.
Treat these values as IDs only. Never execute a policy ID or open a URL from this object.
The library reads no environment variables and grants no access from these settings.
