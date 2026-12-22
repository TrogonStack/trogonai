# Approve a refund while Pi is offline

Alice asks for a refund. While Pi checks eligibility, you send two
instructions about the reply. Alice's next chat waits in line. Bob gets
an answer on a separate key. The worker exits and you can still approve or
deny the refund. Approve it to see a second worker die just after recording
the payment.

The model and HTTP requests are real. Orders and payments are synthetic.
The gateway receives the sample conversation, instructions and tool results.
No payment account is involved.

## Run the conversation

Start Docker. From `projects/durable-nats/sdks/ts` use the repository's
Node.js and pnpm, Rust and `protoc`. Choose a trusted HTTPS gateway that
accepts OpenAI-compatible streaming chat completions without client credentials.
The model must support tool calls. Replace the example URL and model ID.

```sh
pnpm install --frozen-lockfile --ignore-scripts
pnpm --dir examples/pi install --frozen-lockfile --ignore-scripts
(cd ../.. && cargo build --locked --bin durable-nats)
export PI_BASE_URL=https://gateway.example.com/v1
export PI_MODEL=your-model
pnpm run demo:refund
```

At the prompt type `approve` or `deny`. To run unattended, use
`pnpm run demo:refund approve` or `pnpm run demo:refund deny`. Each run
starts a fresh JetStream broker and engine and cleans them up on exit.

## Read the output

1. The [supervisor](refund.ts) queues Alice's second chat and sends two
   instructions during `prepare_refund`. [Pi's handler](refund-agent.ts)
   reads them in order and checkpoints the formatting choices with the
   validated tool exchange. Alice's queue shows two instructions pending,
   then zero at checkpoint 1.
1. Alice suspends on `review-A17`. Bob asks about the return window. The
   supervisor reads both committed transcripts after the worker exits.
   Repeating Alice's second chat with its original ID keeps position 2.
1. Denying ends the review without starting a payment. Approving commits
   the decision at checkpoint 2 before the replacement submits a child
   actor. Alice waits for `support/alice/refund` without holding a lease.
1. The [payment worker](../../docs/samples/support-agent.ts) saves its
   intent. The supervisor records the refund in a separate simulated ledger
   and kills that worker before it receives the random receipt. A new worker
   looks up the receipt on attempt 2. Its completion makes Alice eligible
   again on attempt 1. No caller sends a second resume.
1. Pi reads its saved exchange and the payment result and answers with the
   order, amount and receipt. The queued follow-up reads that answer from
   history. The supervisor checks the receipt and the independent counters.

An approved run ends with `3 model requests, one quote, one refund and one
lookup`. A denial takes two requests, one quote and no payment. Requests
are counted at the HTTP boundary. A model that skips the tool or reports the
wrong receipt fails the example.

## Recovery boundary

The supervisor and its in-memory ledger stay alive while workers exit.
A real payment provider must retain the operation ID and support lookup
or idempotency. If lookup leaves the outcome unknown, reconcile before
retrying. A crash before the first checkpoint can repeat a model request.
See [external effects](../../../../docs/external-effect-recovery.md) and
[actor inspection](../../../../docs/inspect-a-run.md#inspect-an-actor-queue).
