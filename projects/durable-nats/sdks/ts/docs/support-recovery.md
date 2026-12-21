# Recover a support conversation after a worker dies

Alice asks for a refund on order A17. The payment service issues receipt R-1.
The worker disappears before it can tell Alice. The next worker has to decide
whether to ask for the refund again.

The [support agent](samples/support-agent.ts) uses deterministic replies and
a simulated payment service. You can follow every tool request without a
model key, network access to a provider or a real payment.

## Try a lost reply in memory

Start in `projects/durable-nats/sdks/ts` with the repository's Node.js and pnpm.

```sh
pnpm install --frozen-lockfile --ignore-scripts
pnpm run demo:support:local
```

The [local example](samples/support-local.ts) drops the reply after the payment
service records the refund. A new worker reads the checkpoint on the same
in-memory client. The example runs with the receipt visible and then hidden.

```text
Receipt found     Refunded order A17. Receipt R-1.
Receipt unknown   Stopped for reconciliation. A fresh refund is blocked.
```

A missing receipt leaves the request pending in Alice's state. The handler
fails the invocation and blocks another refund in that session. A real service
would need an operator or a provider reconciliation process to resolve it.

## Kill a worker on JetStream

Keep Docker running. From the same SDK directory, build the engine with
Rust and `protoc` available. If you already have a matching binary, set
`DURABLE_NATS_E2E_BINARY` to its absolute path and skip the build.

```sh
(cd ../.. && cargo build --locked --bin durable-nats)
pnpm run demo:support
```

The [live example](samples/support-recovery.ts) starts a fresh broker in Docker
and a local engine. Only the example's worker A gets killed. The parent process
keeps the simulated payment service alive and runs worker B. It shuts down the
engine and removes the broker at the end.

Watch the output as the workers run.

- **Read while busy.** A view shows the pending request from the checkpoint.
  Bob gets an answer about B42 while Alice's next message waits behind her refund.
- **Recover the tool result.** After A's lease expires, B starts Alice's handler
  again. It finds the saved operation ID `alice/refund-1`, looks up R-1 and
  appends the completed exchange to Alice's conversation.
- **Retry the original message.** Submitting the original invocation ID and
  input returns the stored answer. The worker finds no more work.

The final line comes from checking the payment service's own records.

```text
Verified   1 refund, 1 receipt lookup, no work left after resubmission.
```

## Adapt the example

Keep a stable operation ID across attempts and checkpoint it **before** making
the call. A checkpoint tells you what the worker intended. Only the provider
can confirm which effects happened. Use its idempotency and lookup APIs, and
include the tenant and operation scope in a shared provider's keys.

The demo keeps a short transcript and an in-memory provider for one run.
For a long conversation, bound the history you store. For a real tool, keep
receipts outside the worker and its supervisor. See
[external effect recovery](../../../docs/external-effect-recovery.md) and
[durable actor invocations](../../../docs/durable-actors.md).
