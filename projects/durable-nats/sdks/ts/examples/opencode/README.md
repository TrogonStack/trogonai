# Replace an OpenCode worker mid-conversation

Ask OpenCode for a tracking code. Kill its actor worker after it saves the
session. Can a new worker recall the code with the lookup tool disabled?
Then cancel a shipping request after a label has already been issued.

## Run the example

Use macOS or Linux with Docker, Rust, `protoc`, the repository's Node.js and
pnpm, and a trusted HTTPS gateway that accepts OpenAI-compatible streaming
Chat Completions without a client key. Choose a model that supports tools.
The gateway receives a synthetic order conversation and tool responses.

From `projects/durable-nats/sdks/ts`, run the following commands. Replace
the gateway URL and model ID. The example shares these variables with the
[Pi examples](../pi/README.md).

```sh
pnpm install --frozen-lockfile --ignore-scripts
pnpm run build
pnpm --dir examples/opencode install --frozen-lockfile
(cd ../.. && cargo build --locked --bin durable-nats)
export PI_BASE_URL=https://gateway.example.com/v1
export PI_MODEL=your-model
export DURABLE_NATS_TIMELINE="$(mktemp -d)/orders.ndjson"
pnpm --dir examples/opencode run demo
pnpm run inspect:timeline replay "$DURABLE_NATS_TIMELINE"
```

The separate example workspace allows the pinned `opencode-ai` installation
script to select its platform executable. The demo starts an isolated
JetStream broker and engine. Omit `DURABLE_NATS_TIMELINE` and the inspector
command to skip writing a local transcript.

To test without a model gateway or Docker, run
`pnpm --dir examples/opencode test` after installing and building the SDK.
The test uses the same OpenCode executable with scripted streaming replies
and the in-memory actor backend.

## Follow the recovery

- Worker A runs [OpenCode](opencode.ts) in a temporary home. Its only tool
  is an MCP lookup for A17. The [order service](service.ts) returns a random
  code. The worker exports the session, removes its temporary files and
  checkpoints the conversation and answer together. The supervisor kills it.
- Worker B claims the same invocation on attempt two, imports that session
  into a new home and asks for the code again. The original OpenCode message
  IDs and matching tool result must survive. The follow-up has no tools.
- The [actor](agent.ts) saves a shipping operation ID before dispatch.
  OpenCode calls the label tool. The service records the label and holds
  its reply. The supervisor cancels the invocation. Loss of the actor lease
  stops OpenCode. Submitting the same invocation again returns cancellation.
- A separate reconciliation call reads the service receipt with the saved
  operation ID. An unknown result leaves the actor blocked from dispatching
  another label. The supervisor checks for four model requests, one tracking
  lookup and one label call.

## Recovery boundary

The supervisor holds a synthetic ledger in memory throughout the demo.
A real provider must retain receipts across process loss. Cancellation
cannot reverse an external effect. A crash before the first checkpoint
can repeat the lookup or model call.

Only import trusted exports from this pinned CLI version. The actor stores
the native conversation, including tool data, in cleartext. Each CLI process
gets an isolated home, restricted permissions and a minimal environment.
The loopback relay replaces host-specific system context before forwarding
requests. Use synthetic data only.
