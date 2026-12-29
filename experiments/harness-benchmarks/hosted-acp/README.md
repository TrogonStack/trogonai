# Hosted ACP startup and read concurrency

How much time does a fresh agent need to reach the model and return text?
How much of the wait for two independent reads can the host overlap?

## Run a trial

Use Linux or macOS with Python 3.11 or later. From the repository root,
build the agent and run the driver against that same revision.

```sh
(cd rsworkspace && cargo build --locked -p trogonai-harness-cli --bin trogonai-agent)
python3 experiments/harness-benchmarks/hosted-acp/measure.py \
  rsworkspace/target/debug/trogonai-agent --revision "$(git rev-parse HEAD)" \
  --rounds 50 --delay-ms 50 > hosted.jsonl
```

To measure the [hosted WASM guest](../../../docs/reference/harness/hosted-wasm.md)
alongside the native launcher, run `mise run harness:component-hosted-acp` first
and add `--component rsworkspace/target/components/trogonai-hosted-acp.wasm`.
Use a new output file for each run. Give the build revision of the artifacts
if you supply binaries from another checkout.

## Interpret the records

Each round tests serial reads and a limit of two concurrent reads in each
mode. The order reverses every round. Each trial starts a new process with
an empty home, an isolated environment and a loopback Chat Completions server.
The server requests the same two read-only tools in one batch, then returns
`Done.` The host allows each call once and delays each result by the same
interval. The driver checks the prompt prefix, dispatch count, result order,
answer and clean shutdown. It reports a failure and stops if a trial fails
or takes more than 60 seconds.

- Compare read limits within one mode. Compare launchers at the same limit.
  `peak_reads` is the largest number of outstanding tool calls the host
  observed at once. Use a positive `--delay-ms` to assess overlap. With
  zero delay, scheduling can let the host answer before it sees the next call.
- Times in `initialized_ms`, `first_request_ms`, `first_text_ms` and `exit_ms`
  start just before process creation. The server timestamps the first
  complete request. The host timestamps the first nonempty text chunk.
- `cpu_ms` and `peak_rss_bytes` describe the agent process. The driver and
  loopback server run outside it.
- Keep round zero separate. Report the median, spread and sample count of
  later rounds with the platform, artifact hashes, build profile and host
  load. A fresh process can still use the operating system's file cache.

The scripted provider isolates local overhead and the fixed read delay.
These trials cannot establish live model latency, cache savings or billing.
