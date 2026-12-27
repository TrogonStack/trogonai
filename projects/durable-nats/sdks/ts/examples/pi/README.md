# Kill a Pi worker after a tool call

To keep a conversation across turns, [recover a streaming Pi session](session.md).
For a payment that changes external state, [approve a refund while Pi is offline](refund.md).

Ask Pi to track order A17. The model has to call a tool to get the
random tracking code. Kill the worker after it saves the exchange, then let a
new worker finish the answer. The run fails if the replacement calls the tool
again, makes an extra model request or gives the wrong code.

## Run it

Use a trusted HTTPS gateway with an OpenAI-compatible Chat Completions API
and a model that supports streaming and tool calls. Set `PI_BASE_URL` to the
gateway's API base including its version prefix and `PI_MODEL` to the served
model ID. The example sends a synthetic order question and tool result.
It uses a gateway that accepts requests without client credentials.

From `projects/durable-nats/sdks/ts`, use the repository's Node.js and pnpm
with Docker running, Rust and `protoc`. Pi dependencies live in a separate
example package. Skip the Rust build if `DURABLE_NATS_E2E_BINARY` points to
a matching engine binary.

```sh
pnpm install --frozen-lockfile --ignore-scripts
pnpm --dir examples/pi install --frozen-lockfile --ignore-scripts
(cd ../.. && cargo build --locked --bin durable-nats)
PI_BASE_URL=https://gateway.example.com/v1 PI_MODEL=your-model pnpm run demo:pi
```

Replace the example URL and model ID with your own. The demo starts a
disposable JetStream broker and a local engine.

## What to watch

1. The [supervisor](recovery.ts) records a new tracking code on a durable
   shipment object and submits Alice's question. The prompt contains no code.
2. The [Pi agent](agent.ts) calls `track_order` to read the shipment. Pi's
   `finishTurn` gives control back to the handler after tool execution. The
   handler checkpoints the user message, assistant tool call and matching tool
   result. It keeps only the fields this exchange needs.
3. After the engine acknowledges the checkpoint, the supervisor sends
   `SIGKILL` to the child process. The replacement waits for the lease to
   expire and claims the same invocation on attempt two.
4. The new Pi instance restores the messages and calls `agent.continue()`.
   The model answers from the saved tool result. Resubmitting the question
   returns the stored answer without another claim.

The supervisor counts HTTP requests at Pi's fetch boundary and executions
inside the tool. Expect two model requests and one tool execution. The demo
checks this particular crash point. A crash **before** a checkpoint can still
cause a request to repeat. For a tool that changes external state, use a stable
operation ID and [reconcile its receipt](../../docs/support-recovery.md).

This example handles one read-only tool exchange. Model outputs can vary. If
the model skips the tool, fails to load, or changes the code, the demo fails.
Check the model ID and gateway availability. Use `pnpm run typecheck:pi` to
check the example without running a model.
