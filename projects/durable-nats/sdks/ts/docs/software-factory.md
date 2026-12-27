# Build a project while workers disappear

Watch a coordinator assign a shipping calculator and its tests to independent
builders. A reviewer checks both files against the pricing brief. A tester
runs the assembled project. Kill the coordinator and workers, then compare
the replacement's input, the recovered artifacts and the engine's receipts.

## Run the factory

Start in `projects/durable-nats/sdks/ts` with the repository's Node.js and
pnpm, Rust, `protoc` and Docker running Linux containers. Docker needs the
Node.js Debian slim image matching the host Node.js version and the NATS
image used by the [live test harness](../test/helpers/liveHarness.ts).

```sh
pnpm install --frozen-lockfile --ignore-scripts
(cd ../.. && cargo build --locked --bin durable-nats)
project="$(mktemp -d)/shipping"
pnpm run demo:factory --output "$project"
```

The default run uses deterministic decisions, a disposable JetStream broker
and a real engine. The first failure comes after the coordinator saves its
plan. The second comes after the recipients have accepted their assignments,
before the coordinator settles its turn. The builder and tester each lose
a worker after publishing a file but before reporting it.

Watch `build` and `spec` run independently. The review needs both receipts.
When the board says **FINISHED**, press **q** to return to the shell.

```sh
cat "$project/review.json"
cat "$project/results.txt"
node --test "$project/quote.test.mjs"
pnpm run demo:factory replay "$project/history.jsonl"
```

Omit `--output` to use a new temporary directory. The demo prints the path
when it exits. An explicit output directory must be new. Treat the output
as private. It includes generated source, review text, Docker daemon IDs,
artifact digests and run identifiers. The demo removes its containers and
volumes, leaving the output directory for you.

## Control a live run

Use `pnpm run demo:factory --manual` to choose the failures yourself.
Use `--plain` for a noninteractive run with scripted failures. Redirecting
output also selects the plain log.

| Key | Action |
| --- | --- |
| ↑ / ↓ | Select a task. |
| Space | Pause or resume workers at the next recorded boundary. Leases still renew. |
| k | Arm a crash for the selected task at its next safe boundary. Resume if paused. |
| ← / → | Browse earlier or later events and reconstruct the board at that point. |
| Home / End | Jump to the first event or return to the latest. |
| f | Filter the history to the selected task. |
| Page Up / Page Down | Read a long event detail. |
| q | Quit. Quitting early stops the demo and leaves a partial recording. |

Try selecting `review` before the builders finish and pressing **k**. The
supervisor kills that worker after it claims the review. Its replacement
must read both artifacts again. The last retry is protected. History and
replay are read-only. The live run has a ten-minute limit, including pauses.

## Replace the sandbox on a different host

Docker contexts select the initial and replacement daemons. Use trusted
contexts with the matching Node.js image available. Substitute your own
context names.

```sh
pnpm run demo:factory --storage volume
pnpm run demo:factory --from builder-a --to builder-b --storage volume
```

| Placement | What the replacement must find |
| --- | --- |
| Default `tmpfs` | An empty directory. The worker restores files from the checkpoint and its input receipts. |
| Same daemon, `volume` | The original bytes. The worker checks them against durable state. |
| Different daemon, either storage mode | A fresh workspace on the destination. A Docker volume stays on its original daemon. |

The supervisor compares daemon IDs and refuses two aliases for the same
engine. Each job gets its own workspace. The second host runs replacement
sandboxes and the final clean test. The supervisor, actor processes, model
client, broker and engine stay on the launch machine. The example exercises
workspace replacement while both Docker daemons remain reachable for cleanup.

## Use a model gateway

Set `PI_BASE_URL` to a trusted HTTPS API base and `PI_MODEL` to its model
ID. The gateway must accept OpenAI-compatible chat completions with JSON
responses and require no client credentials.

```sh
pnpm run demo:factory --model
```

The [agents](samples/factory/agents.ts) ask for prices, boundary cases and
a review decision. Only validated integers become source literals in fixed
templates. The reviewer receives the checked module and test suite. A
rejected review stops the run. The sandbox has no network, host bind mount
or gateway credentials. Each job writes and reads files inside its own
container. The tester runs Node's test runner there.

## Check what survived

- [Coordinator](samples/factory/worker.ts) checkpoints the graph and the
  assignments to send. Repeating a send uses the same run-scoped message
  ID. Check `inboxes.json` for one accepted assignment per task and one
  report per result. The start turn should show two expired leases.
- [Workers](samples/factory/worker.ts) checkpoint generated bytes before
  publication. A separate [durable object](samples/factory/project.ts)
  stores each file and its command receipt. A repeated publication must
  return the same digest and leave the write count at one. Reporting and
  the final worker checkpoint share a commit.
- [Supervisor](samples/factory/supervisor.ts) compares claims and crashes
  to engine records. It assembles the files from durable storage and reruns
  the tests in a clean sandbox. The normalized report must match the
  tester's report.
- [History](samples/factory/history.ts) records every factory boundary in
  supervisor order before releasing the worker. A repeated inbox confirmation
  is visible even if the assignment already finished. The recording covers
  this run's application events. It excludes engine heartbeats and
  unrelated actors. Replay reads the recording without contacting Docker,
  the gateway or the broker.

The injected failures occur at known boundaries. Losing an uncheckpointed
model reply could still require another request. The supervisor owns the
disposable infrastructure and cannot itself resume a run after it exits.
