# Compare hosted ACP v2 and Pi

How long does each fresh process take to deliver its first text? Which requests
preserve a complete earlier request? How does each harness handle an interrupted
response?

## Run with a scripted provider

Use Python 3.11 or newer and Node 22.19 or newer. Point `--pi-root` at a
directory with `@earendil-works/pi-agent-core` and `@earendil-works/pi-ai`
installed under `node_modules`. The driver was tested with 1.5.2 of both.
Run from the repository root with a built agent.

```sh
python3 experiments/harness-benchmarks/hosted-comparison/compare.py \
  rsworkspace/target/release/trogonai-agent --pi-root "$PI_ROOT" --rounds 10
```

Add `--component rsworkspace/target/components/trogonai-hosted-acp.wasm`
to measure loading a file. Add `--embedded` to measure the bundled guest.
A release also uses precompiled code for a byte-identical file. To measure
compilation, add `--baseline-agent PATH` with a build that does not embed
the guest. The driver launches both binaries with the same `--component`
file and records their hashes. Keep the build profile and target fixed.
`initialize_ms` measures the time until the ACP handshake completes,
before the client creates a session or sends a prompt.

Each launch gets an empty home and a single turn. Pi starts Node and loads
the packages. The native agent initializes ACP v2. The WASM launcher also
loads and instantiates the guest. A long-lived worker can have a different
ranking.

Each round alternates the order across harnesses. Use `--concurrency N` for
1 to 32 simultaneous clients per condition. Each client has its own proxy
and request history. The default is one. Each batch finishes before the next
condition starts. Compare equivalent loads and retain the JSON lines for
each invocation, including failures, with the source commit. The local provider checks
the model, 128-token output limit, instructions, text, history and absence of
tools before replying. The first four cases cover an initial prompt, extension,
edit and trim. The other three exercise refusal, lost output and cancellation
after one chunk. Failures stay in the JSON lines and fail the run.

The elapsed times start immediately before spawning the process. The summary
uses only correct text responses for the median and nearest-rank p95. Keep
the sample count, round zero, machine, build profile, versions and artifact
hashes with the results. Report the successful trials separately from latency.

`prefix` compares the complete parsed initial request with the later request
after truncating only the message list. It checks eligibility for whole-request
reuse. It cannot establish an actual cache hit. The scripted route never
assigns a price or simulates cached tokens.

## Measure real usage

Use an authorized local Chat Completions proxy that accepts streaming requests
at `/v1/chat/completions`. Supply its credential through `BENCHMARK_PROXY_KEY`.
Only the driver forwards it. Add `--live-port PORT --model MODEL` to run
the four text cases against that proxy. Each condition makes four requests per
client per round. Live trials vary an equal-length sample label at the start of each
long prompt by client and round. Each row records it as `workload_seed`. This avoids sharing long prefixes. The short
trimmed prompt is identical. Use isolated, equivalent cache namespaces
when the provider shares caches between clients. Account for warm-up and
cross-client cache hits before interpreting differences.

Pass `--prices INPUT CACHED OUTPUT` as USD per million tokens from the rate
card for that model. The driver uses the provider's prompt, cached and
completion counts. Missing usage or cache evidence leaves the aggregate price
unknown. Cost per successful turn includes charges from failed attempts when
all requests report usage. It is an estimate at the supplied rates.

## Verify the Linux worker

Use a Linux x86-64 agent, Docker and an existing `python:3.14-slim-bookworm`
image for that platform. The runner mounts only the agent, driver and optional
guest. It runs without root or external networking, with a read-only filesystem
and a temporary home. Run the same seven scenarios before deploying.
Use `embedded` in place of the guest path to test the bundled guest.
For either selection the runner keeps stdin open and checks that a 100 ms
process budget ends startup or the first input wait with exit status 124
before any protocol output. The elapsed time must be 100 to 500 ms,
including process creation, scheduling and exit observation.

```sh
experiments/harness-benchmarks/hosted-comparison/linux-worker \
  rsworkspace/target/x86_64-unknown-linux-gnu/release/trogonai-agent \
  rsworkspace/target/components/trogonai-hosted-acp.wasm
```

The container verifies a release in isolation. Deployment validation also
requires the actual worker image, network policy, approved model route and
supervisor. Never treat emulated Linux timings as production measurements.
