# Harness documentation map

Explore the [Harness product page](../../product/harness.md) to see how a Rust
application or a Wasm host embeds an agent and controls its tools. To try the
command-line interface, [run your first turn](../../get-started/harness/first-turn.md).

## How-to guides

| Page | Use it to |
|---|---|
| [Validate a release](/how-to/harness/validate-release) | Work through the live checks that a release needs before it can claim distribution acceptance |
| [Capture HTTP and prepare an offline fixture](/how-to/harness/capture-http) | Record provider traffic and scrub it into a fixture |
| [Use the Rust SDK](/how-to/harness/use-the-rust-sdk) | Drive a read-only turn from a Rust application |
| [Verify an embedded Wasm session](/how-to/harness/embed-session) | Open a typed session in Wasmtime and check its events and receipts |
| [Run headless commands in Docker](/how-to/harness/docker-execution) | Run the headless agent's commands inside a container |
| [Trust an extra certificate authority](/how-to/harness/trust-an-extra-ca) | Make the harness accept a private certificate authority |
| [Write a skill the agent loads](/how-to/harness/write-a-skill-the-agent-loads) | Lay out a skill and write a description that gets it loaded |
| [Deploy the harness skill dashboard](/how-to/harness/deploy-skill-dashboard) | Promote a pinned dashboard revision through Grafana GitOps and verify its queries |
| [Measure worker lifetimes offline](/how-to/harness/measure-worker-lifetimes) | Measure worker activation and lifetime without a provider |
| [Run fuzzing locally](/how-to/harness/run-fuzzing-locally) | Replay seeds and fuzz targets on your machine |
| [Turn a fuzz crash into a seed](/how-to/harness/turn-a-fuzz-crash-into-a-seed) | Keep a crash as a regression test |
| [Fix a seed that no longer decodes](/how-to/harness/fix-a-stale-fuzz-seed) | Repair seeds after an `Input` change |
| [Add a fuzz target](/how-to/harness/add-a-fuzz-target) | Add a new property to the fuzz crate |

## Explanation

| Page | Explains |
|---|---|
| [Harness architecture](/architecture/harness) | Dependency boundaries, host capabilities, concurrency and invariants |
| [FreeHand and Pi styles](/architecture/harness/styles) | How each binary configures the harness, where behavior differs and how to measure fidelity |
| [Security boundaries](/architecture/harness/security-boundaries) | Which host grants access, when a tool needs approval, and where command isolation applies |
| [Why measure harness skills](/architecture/harness/skill-metrics-rationale) | The decisions each measure informs and how to interpret changes |
| [How fuzzing works](/architecture/harness/fuzzing) | How properties, seeds, the corpus and crashes fit together |
| [Seed-driven fuzzing, a possible alternative](/architecture/harness/fuzzing-seed-driven-alternative) | What storing a number instead of an input file would gain and cost |
| [Harness tuning loop](/architecture/harness/tuning-loop) | How measured candidates report regressions and pass reshuffled-task and multi-source checks |

## Reference

| Page | Lists |
|---|---|
| [Behavior decisions](/reference/harness/divergences) | Policies that need explicit product approval to change |
| [Supported session and settings formats](/reference/harness/formats) | On-disk formats and their compatibility rules |
| [Hosted ACP](/reference/harness/hosted-acp) | One turn with a host-owned prompt, model proxy and tools |
| [Hosted ACP in a component](/reference/harness/hosted-wasm) | The opt-in guest for that turn, what it can reach and what the host keeps |
| [WASM capability coverage](/reference/harness/wasm-capability-coverage) | Which profiles expose each service and how to verify the grants |
| [WASM policy inventory](/reference/harness/wasm-policy-audit) | Decisions a component can change and limits the host enforces |
| [Supported ACP and MCP capabilities](/reference/harness/protocols) | What the harness advertises and accepts on each wire |
| [Headless `ask`: output, exit codes and permissions](/reference/harness/headless-output) | Output shapes, exit codes and permission flags |
| [Rust release surface](/reference/harness/release) | Platforms, limits, artifacts and upgrade behavior |
| [HTTP recording format](/reference/harness/http-recordings) | The recording and fixture file format |
| [Typed session embedding](/reference/harness/embedding) | The typed embedding ABI and its stability |
| [Shared durable session host](/reference/harness/session-host) | The application-driven session host |
| [External work host profile](/reference/harness/external-work-profile) | Portable host adapters and local conformance for external work |
| [Isolated command egress policy](/reference/harness/egress) | How isolated commands reach the network |
| [Component evidence: what each check proves](/reference/harness/component-evidence) | The checks behind each component claim |
| [Component delivery: versions, grants, build, and compatibility](/reference/harness/component-delivery) | Pinned versions, capability grants and the build |
| [Telemetry export: OTLP traces and metrics](/reference/harness/telemetry) | Exported spans, metrics and settings |
| [Harness skill metrics](/reference/harness/skill-metrics) | What to measure for each skill, why it matters and where the data comes from |
| [Fuzzing: targets, tasks and settings](/reference/harness/fuzzing) | Fuzz targets, files, tasks and libFuzzer options |
