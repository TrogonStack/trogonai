# RPC protocols

The `connect-serve` command exposes the workflow service through Connect, gRPC, and gRPC-Web on the same HTTP listener. The handlers translate each request into the same engine operations used by the broker transport.

Use Connect JSON for unary requests with a plain HTTP client. A gRPC client can use the service definitions under [proto/durable_nats/v1](../proto/durable_nats/v1/) over HTTP/2. Worker dispatch, timer delivery, and recovery still require the broker.

[Durable objects](durable-objects.md) use `durable_nats.v1.ObjectService/GetObject`
and `/CommitObject` over HTTP, or `object.get` and `object.commit` over NATS.
[Exclusive calls](durable-objects.md#exclusive-actor-turns) use `/TurnObject` and
`/CommitObjectTurn`, or `object.turn` and `object.turn.commit` over NATS.
A stale version returns success with `committed: false`. Check that flag
before treating a write as committed. [Durable actor calls](durable-actors.md#wire-contract)
use `/InvokeObject` or `object.invoke` over NATS, including worker claims,
checkpoints and result retrieval.

Signal inbox operations use `durable_nats.v1.SignalService` over the same
HTTP listener, and the NATS envelope kinds `signal.send`, `signal.receive`,
`signal.bind`, `signal.receipt`, and `signal.close`. See
[signal inbox](signal-inbox.md).

Run cancellation uses `durable_nats.v1.CancelService` over the same listener,
and the NATS envelope kinds `cancel.request`, `cancel.get`, `cancel.ack`, and
`cancel.reconcile`. The heartbeat response can carry a `cancellations` list,
and `run.inspect` includes the cancellation record. See
[cancellation](cancellation.md). `cancel.request` is the only cancellation
response with `created`. The record exposes `ackDigest` and `reconcileDigest`
after their respective operations on both transports.

Run compensation uses `durable_nats.v1.CompensationService` over the same
listener, and the NATS envelope kinds `compensation.begin`,
`compensation.action_report`, `compensation.intervention_open`,
`compensation.resolve`, and `compensation.get`. The record is version 1 and
`run.inspect` includes it. Only `compensation.begin` emits `created`. See
[compensation](compensation.md). Compensation is also reachable through the
generic NATS request subject, so it adds no broker subject.

The [mutation outcome contract](mutation-outcomes.md) defines how a caller reconciles a lost reply: request identity, repeat and conflict behavior, the evidence retained for each mutation, and what to do after a disconnect.

The [HTTP translation fixture](../conformance/http_translation.json) records the request and response mappings. The [gRPC smoke test](../tests/grpc_smoke.rs) exercises the listener using a generated client.
