# Recover a Pi session after a streaming worker dies

Alice gives Pi a random shipping code and asks it to repeat the previous
answer. Kill the worker mid-reply, cancel another reply and decide whether to
repeat an interrupted print command. The model, processes and JetStream
broker are real. The printer is a fixed local Node.js program that simulates
spooling a label. It cannot execute commands supplied by the model.

## Run the demo

Use the [Pi setup](README.md#run-it) to install both sets of dependencies
and build the engine. From `projects/durable-nats/sdks/ts`, with Docker
running, point the demo at a trusted OpenAI-compatible streaming gateway
that supports tools and accepts requests without client credentials.
The synthetic conversation and tool output go to that gateway.

```sh
export PI_BASE_URL=https://gateway.example.com/v1
export PI_MODEL=your-model
pnpm run demo:session
```

At the prompt, choose `skip` to leave the missing receipt unresolved or
`retry` to authorize one more launch. A retry could duplicate the effect of
the original command. Only choose it when that risk is acceptable.

For unattended runs, pass the decision on the command line. To inspect
the conversation after the broker exits, record a new file for each run.
The recording contains committed messages in cleartext.

```sh
DURABLE_NATS_TIMELINE=../../target/session.jsonl pnpm run demo:session skip
pnpm run inspect:timeline replay ../../target/session.jsonl
pnpm run demo:session retry
```

## Check what survived

- **Worker loss.** The [supervisor](session.ts) kills a child process on
  Pi's first nonempty text delta. A fresh Pi instance restores the previous
  user and assistant messages from the actor. Attempt two requests a new
  answer to the same question. The question contains no code. The previous
  partial reply never enters the transcript.
- **Cancellation.** The supervisor cancels a running chat during streaming.
  The worker loses its lease, the conversation stays unchanged and the
  queued print request can start. Cancellation cannot undo a model request
  already sent.
- **Interrupted command.** The [handler](session-agent.ts) checkpoints the
  validated `prepare_label` exchange and intent before launching the
  [printer](session-crash.ts). Both the printer and its worker die before a
  receipt arrives. The replacement suspends on `interrupted-label`. A skip
  yields `UNKNOWN`. A retry checkpoints permission before dispatch. If that
  receipt is also lost, the handler reports `UNKNOWN` and stops retrying.
  `PRINTED` confirms the retry only.

Expect six model requests at the HTTP boundary, one tool execution and one
command launch with `skip` or two with `retry`. A repeated invocation ID
returns the stored answer. The demo fails if the model changes the code,
skips the tool or misreports the outcome.

The sample keeps a short, text-only conversation on one actor key and saves
tool details in invocation progress. It requires the same model on restart.
Run `pnpm run test:session` to test interrupted streams and lost receipts
with a local actor and synthetic model responses, without a gateway or Docker.
