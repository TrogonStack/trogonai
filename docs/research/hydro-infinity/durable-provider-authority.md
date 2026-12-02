# Durable identity for a host-managed model provider

Design decision, 2026-11-07. The binding path is implemented: a provider that
declares a host binding is captured with it, its credential authority is
derived from that binding, and recovery checks that authority. The wire
interface that carries the binding to a component guest is implemented too. A
checkpoint captured without a binding still refuses recovery. The proof list
below remains the acceptance bar, not a record of passing results.

## The observed gap

The local component lifecycle can retain an external operation through
suspension, tear down its guest, accept a completion, reopen the durable inbox
and acquire a successor claim. Its next model continuation currently refuses
the saved turn because captured provider and credential authority cannot be
established.

This is a correct refusal. A host-managed provider can serve an ordinary turn
without exposing a credential to the guest. Without a host binding, the capture path
deliberately omits persistent credential authority for that arrangement. Matching a provider
name and model after restart cannot establish that a newly installed backend
has the same authority.

The observed failure is not evidence that canonical reopening lost credential
metadata. A host-managed checkpoint captured without a binding lacks a
persistent credential identity. An external-work claim grants authority over durable work;
it does not identify the model provider or its credential domain.

## Decision

Add an explicit, optional provider identity admitted by the host. Bind it to the
actual backend registration and credential authority domain. Keep the live
provider lease, scope, generation and expiry separate from the stable identity.

The stable identity is comparison evidence. It cannot create a provider,
reconstruct a credential, grant a capability or reactivate a revoked lease.
After restart, a fresh host must independently register an allowed backend and
issue current authority for it. Recovery can compare that registration with
the captured identity only after the current host admits it.

An ordinary host-managed provider without this identity remains usable for
volatile execution. It must not advertise restartable model continuation.
Suspension that promises such continuation must refuse missing support before
releasing its execution owner. Durable input can remain retained while
activation is refused.

## Identity and live authority

The identity should be a value object with a fixed-size digest. It must not
come from a session name, model response, callback body, checkpoint field,
provider display name or endpoint alone. The host owns its assignment and must
bind it to the backend and credential domain it actually registers.

A host may deliberately keep an identity across credential rotation within
the same admitted authority domain. Moving to another account, provider
binding or credential domain requires a different identity. Persisting a raw
credential or a fingerprint derived from secret bytes is unnecessary.

The live lease remains responsible for current scope and revocation. A matching
stable identity cannot rescue an expired lease, bypass a changed generation or
authorize a model outside the current host's policy.

## Preserve the existing wire boundary

The additive provider recovery interface is the
[`host-provider-binding`](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/wit/deps/trogonstack-trogonai-provider-0.1.0/host-provider-binding.wit)
interface, imported by the `durable-bound-embed` world. It keeps the existing
provider request and event types and ordinary streaming interface compatible.

The interface exposes the current admitted identity (`current-binding`) and a
stream operation bound to an expected identity (`stream-bound`). The host must compare that expectation
with the same provider registration it then uses for the call. Checking one
registration and subsequently looking up another would leave a race between
identity checking and execution.

The identity argument is a filter on existing authority, not an authorization
token. A caller still needs the provider capability, valid scope and lease, and
current model admission. Unknown or mismatched identities refuse before model
invocation. Fixed-size wire fields avoid a new unbounded identity payload.

A host that does not implement the new interface cannot support the new
recovery profile. A newer host should continue serving older guests through
the unchanged ordinary interface. These compatibility properties need actual
component-linking tests.

## Reuse the checkpoint's authority representation

The existing turn authority already carries a credential source and an opaque
credential-authority digest. The implementation retains that shape: it uses the
existing host-managed source only with an explicitly admitted binding, and
derives its authority digest under a new versioned domain that includes the
binding.

Do not replace the legacy credential derivation or its missing-authority
refusal. A legacy reader's ordinary host-managed slot digest must differ from
the newly bound digest, causing recovery to refuse. Keep the legacy matcher
unchanged and exercise it directly against the new representation before
making a compatibility claim.

Old checkpoints with missing authority remain unsupported. A new host must
not fill their missing identity from whichever backend happens to be present.
If the existing encoding cannot safely express the distinction, version the
format explicitly rather than weakening older readers.

## Capture and activation

Capture the identity of the actual provider used by the turn. Provider wrappers
may forward that identity only when they preserve the same admitted backend.
An unrelated wrapper or an absent identity must not invent recovery support.

Before suspension releases a worker whose continuation needs a model, verify
that its captured authority has the required representation. Pending approvals,
durable input, remote ownership and current worker authority still have their
own barriers.

On activation, retain the existing provider and model checks. Resolve current
host authority independently, compare it with the saved evidence, and make the
model call through the corresponding bound interface. Refusal must retain
accepted input and effect uncertainty rather than silently redispatch work or
substitute another provider.

## Required public proof

- A real host-managed turn captures an admitted identity; a separate fresh host
  registration with the same identity resumes it after complete teardown.
- Missing or changed identities refuse before a model invocation, while
  retained input and prior effect receipts remain unchanged.
- Existing changed provider, credential source, account and missing captured
  authority regressions continue to refuse.
- A binding lookup followed by revocation or backend replacement cannot invoke
  an unrelated provider. The actual backend used by the bound call is checked.
- A supplied identity without current capability, scope or lease grants nothing.
- Legacy matchers refuse the new bound representation, and old checkpoints
  without identity are not automatically upgraded.
- Ordinary volatile calls, stream cancellation, resource cleanup and the
  existing drop and cancellation bounds remain intact.
- The original suspension and acceptor-process-loss journeys pass unchanged
  after their host fixture explicitly selects the new supported registration.

These are feature requirements, not passing results. No durable Rust SDK API,
cloud deployment or capacity claim follows from this design.

## Source pointers

`BoundHostProvider` lives in
[`trogonai-harness-contracts/src/provider.rs`](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-contracts/src/provider.rs).
The binding is captured, and an unbound saved turn is refused, in
[`trogonai-harness-acp/src/prompt/handle_prompt.rs`](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/src/prompt/handle_prompt.rs).
Credential authority is derived from the binding in
[`trogonai-harness-agent/src/attempt_loop.rs`](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-agent/src/attempt_loop.rs),
and recovery matching is in
[`trogonai-harness-agent/src/checkpoint.rs`](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-agent/src/checkpoint.rs).
The component provider bridge is
[`trogonai-harness-guest-runtime/src/host_provider.rs`](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-guest-runtime/src/host_provider.rs).
The host provider service and its live leases, in
[`trogonai-harness-wasmtime-host/src/host_provider_service.rs`](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-wasmtime-host/src/host_provider_service.rs),
are the authority boundary, rather than treating journal data as a credential
resolver.
