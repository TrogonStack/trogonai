# Recover a LangGraph order after worker loss

Alice asks a model to reserve order A17. The reservation succeeds, but the
worker dies before it gets the receipt. A new worker resumes the LangGraph
run and looks up the reservation. Alice asks for the receipt again. Cancel
the follow-up before the model's answer reaches the worker.

## Run the example

From `projects/durable-nats/sdks/python`, use Python 3.11 or newer, uv, Docker,
Rust and `protoc`. Choose a trusted HTTPS gateway with Chat Completions and
tool calls that accepts requests without credentials. It receives a synthetic
conversation and a random receipt. The model requests are real. The reservation
uses an in-memory ledger in the supervisor.

```sh
(cd ../.. && cargo build --locked --bin durable-nats)
export PI_BASE_URL=https://gateway.example.com/v1
export PI_MODEL=your-model
uv run --frozen --extra dev --with langgraph==1.3.6 python -m examples.langgraph.demo
```

Use the same gateway settings as the [Pi example](../../../ts/examples/pi/README.md).
Replace the example values. To use an existing engine binary, set
`DURABLE_NATS_E2E_BINARY` to its absolute path and skip the build.
The [Python harness](../../tests/live_harness.py) starts and stops a disposable
JetStream broker and engine. Leave the existing-broker settings unset.

The supervisor checks the transcript and counts model requests, reservations
and lookups outside the workers. Expect `3 model requests, 1 reservation, 1 lookup`.
If the model skips the tool or changes the random receipt, the example fails.

### Inspect the conversation

Append `--inspect` to the demo command. In another terminal, switch to
`projects/durable-nats/sdks/ts`, run `pnpm install --frozen-lockfile --ignore-scripts`
and paste the command printed by the demo. It selects the temporary broker,
engine and origin, actor `langgraph` and key `alice`. The `--transcript` flag
displays the saved conversation.

When the Python prompt appears, refresh the inspector with `r`. Look for
`book` on attempt 2 with one expired lease and `recall` still running.
Compare the tool receipt with the saved answer. Quit the inspector with `q`,
then press Enter in the Python terminal to cancel the turn. The supervisor
releases the late reply and verifies that it cannot change Alice's history.

## What survives the crash

- [TurnSaver](agent.py) saves the latest complete LangGraph checkpoint in
  invocation progress. Each invocation has its own graph thread. Synchronous
  checkpointing lets the next node start only after the actor commit.
  A replacement loads the checkpoint and invokes the graph with `None` to
  continue at the saved position.
- The reservation node checkpoints an operation ID before contacting the
  ledger. The [supervisor](demo.py) records the reservation and kills the
  worker before returning its receipt. When the intent already exists the
  node only looks up that ID. An unknown outcome parks the turn at
  `verify-receipt`. Resuming requests another lookup.
- Actor state holds completed turns. Progress for an unfinished or cancelled
  graph stays with its invocation. The next turn receives the last completed
  conversation.

The saver supports this sequential graph with JSON values. It does not retain
intermediate parallel writes, subgraphs or checkpoint history for time travel.
A model request can repeat if its response never reached a checkpoint.
A production reservation service must retain operation IDs and provide
[receipt lookup](../../../../docs/external-effect-recovery.md) across failures.

Run the graph tests without a broker or model to exercise an unknown receipt,
a lost completion and a late answer.

```sh
uv run --frozen --extra dev --with langgraph==1.3.6 python -m pytest examples/langgraph
```
