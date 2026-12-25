# llama-swap and exact model routes

Part of [LLM gateway research](../index.md). This dossier examines
[llama-swap v275](https://github.com/mostlygeek/llama-swap/releases/tag/v275)
at revision `e0274d5`. We reviewed the sources on 2026-12-13.

## Can a session keep its model while workers change?

Yes, a scheduler can stop a worker and start it again for a later request.
The harder question is whether the new worker serves the exact model that
the session selected. A successful request with the expected model name
cannot prove that on its own.

[Draft ADR 0032](../../../adr/0032-model-route-and-credential-binding.md)
assigns the model access service responsibility for authorizing each request.
It binds each route to a model version, a provider identifier, a driver,
a connection and a credential binding. It requires evidence that the provider
serves the pinned version. [Session confinement](../../../architecture/session-confinement.md)
records the pending work on managed admission and provider inference.

## What the router controls

The [capacity configuration](https://github.com/mostlygeek/llama-swap/blob/v275/docs/config.example.yaml#L720-L745)
describes “independent resource limits (no automatic measurement)”.
Operators declare pools and the capacity each worker needs. A worker can
occupy more than one pool. The router can evict workers to free capacity.
A [zero global TTL](https://github.com/mostlygeek/llama-swap/blob/v275/docs/config.example.yaml#L135-L138)
disables automatic expiry. It gives a session no exclusive claim on a worker.

The following settings affect routing and request privacy.

| Setting | Effect on the route |
| --- | --- |
| [Profiles and selectors](https://github.com/mostlygeek/llama-swap/blob/v275/docs/config.example.yaml#L274-L332) | A profile can redirect a name. A selector can choose a target per request. |
| [Model name override](https://github.com/mostlygeek/llama-swap/blob/v275/docs/config.example.yaml#L475-L480) | `useModelName` can change the model ID in the request that reaches the worker. |
| [Request capture](https://github.com/mostlygeek/llama-swap/blob/v275/docs/config.example.yaml#L51-L78) | The router can retain request and response data in memory or on disk. The probe sets `captureBuffer` to zero. |

## Reproduce the observations

On a disposable POSIX host, put the v275 binary and Go 1.24 or later on
`PATH`. Run the [probe](https://github.com/TrogonStack/trogonai/blob/main/docs/research/llm-gateway/probes/llama_swap_test.go) from the repository root.

```sh
go test -v docs/research/llm-gateway/probes/llama_swap_test.go
```

The probe starts a separate router and mock workers on loopback.
It uses temporary files and synthetic requests. It needs no weights,
provider credentials or running Trogon services.

1. Two streams hold worker `alpha` open. A request for `beta` competes for
   the same slot. The probe finds no early delivery at either check point,
   while both streams are open and after the first completes. It does not
   record a complete event order, so this observation does not establish that
   `beta` waited until the second stream finished. A later request reaches
   `alpha` again.
2. A second configuration entry maps `changed` to `different` through
   `useModelName`. The mock worker records `different` in the request body.
   A passing test confirms that the rewrite happened.

These observations cover the tested schedule and request bodies. The probe
cannot establish which weights a real worker loads, how a direct client
interacts with the queue, or what happens during a configuration reload.

## Implications for Trogon

Our inference is that an operator can place the scheduler near the hardware
and keep authorization in Trogon. The two roles can also share a host.
Moving a process across hosts changes the transport requirements.

For a managed route, evaluate a deployment against these questions.

- Can the driver verify the effective mapping from the admitted provider ID
  to immutable worker artifacts before it sends any session content?
  A fixed translation needs evidence for both names. A warm selector can
  choose a different model on the next request.
- Can a configuration change or worker restart invalidate that evidence?
  If the driver cannot establish the binding, ADR 0032 calls for
  `ProviderModelMismatch`. The driver cannot silently choose another model.
- Can callers bypass the session endpoint or reach the scheduler's management
  API? A shared transport alone cannot establish which attempt owns a grant.
  Customer-supplied endpoints also need the authenticated HTTPS and address
  checks in section 8 of ADR 0032.
- Do all competing clients use the same scheduler? A tool call or approval
  can leave a gap between requests. A later request can reload the same
  verified model without granting access to a substitute.
- Which logs, captures and worker caches retain content across attempts?
  Disabling router capture covers only one of those paths.

The open integration question is how a driver can verify the live deployment
and detect changes before forwarding a request. The probe supplies a
counterexample to relying on the client-visible name alone.
