# Approve a refund with every worker offline

Alice wants a $25 refund. You decide whether to authorize it. The review
worker exits before you decide, and the balance inquiry behind the review
must see your decision. The example updates an authorized amount in the
actor's state. It never contacts a payment service.

## Try it

From `projects/durable-nats/sdks/ts`, use the repository's Node.js and pnpm
with Docker running. Build the engine with Rust and `protoc` or point
`DURABLE_NATS_E2E_BINARY` at an existing matching binary.

```sh
pnpm install --frozen-lockfile --ignore-scripts
(cd ../.. && cargo build --locked --bin durable-nats)
pnpm run demo:approval
```

When the first worker exits, enter `approve` or `deny`. You can leave the
prompt open past five minutes. The engine and a disposable JetStream broker
stay up during the wait. Only the approval client is active in the app.

To run both paths without a prompt, supply the decision on the command line.

```sh
pnpm run demo:approval approve
pnpm run demo:approval deny
```

## Follow one decision

In the [refund handler](samples/approval.ts), the first attempt calls
`ctx.suspend("review-A17-1")`. This frees the worker lease and keeps the
review first in line. The parent waits for the child process to exit, queues
a balance inquiry, and verifies that an old review ID cannot wake the actor.

```ts
await actor.resume("refund", { waitId: "review-A17-1", value: "approve" });
```

The engine accepts the decision while no worker is running. Repeating it
conflicts. A replacement enters the same handler with the decision in
`ctx.resumeValue`. Even with `maxAttempts: 1`, it can complete attempt one.
Only then can the balance inquiry return $25 for approval or $0 for denial.

Use a distinct wait ID for each decision on an invocation. Send the original
ID back with the decision so a late response cannot authorize a newer review.
Authenticate the reviewer in your application. A wait ID identifies a decision
and grants no permissions. If a review becomes obsolete, cancel the invocation
to release the queue. See [actor waits](../../../docs/durable-actors.md#wait-for-an-external-decision).
