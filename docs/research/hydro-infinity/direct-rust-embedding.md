# Calling trogonai from another Rust package

Research and implementation checkpoint, 2026-11-07. The native pilot's standalone consumer now passes 12 tests over the production runtime. Registry publication and a stable release remain unverified. The convenience and durable APIs below remain proposals. The existing [adoption requirements](adoption-backlog.md) remain separate.

## Recommendation

Provide a small Rust facade over the production session runtime. An application configures its host and model once, opens a session, then awaits a result or consumes typed events. Keep durable identity, execution ownership and observation distinct as the application grows beyond a single prompt.

The facade should make the existing engine easier to use. It should preserve the same tools, permissions, journal, command receipts, cancellation and recovery behavior used by the product. The public API should avoid exposing ACP server construction or a transport type parameter for an ordinary conversation.

Use `trogonai` as the import name. The pilot uses a Cargo dependency alias for its provisional package name; registry availability and a stable public name remain unverified.

## Implemented native pilot

The pilot lives in `trogonai-harness-sdk` and `trogonai-harness-sdk-native` in the Rust implementation checkout. Another Rust package imports them through Cargo aliases `trogonai` and `trogonai-native`. The provisional package names are `trogonai-harness-sdk` and `trogonai-harness-sdk-native`; neither registry publication nor a stable public release is claimed.

The implemented call shape is:

```rust
use trogonai::{ModelId, Prompt, RequestId, System};
use trogonai_native::LocalHost;
use futures_util::StreamExt;

// workspace is an absolute local path; provider implements StreamProvider.
let system = System::builder()
    .host(LocalHost::read_only(workspace)?.profile()?)
    .model(ModelId::new("gpt-4")?)
    .provider(provider)
    .build()?;
let session = system.open().await?;
let prompt = Prompt::identified(RequestId::new("inspect-1")?, "Read proof.txt");
let mut run = session.start(prompt).await?;
while let Some(event) = run.next().await {
    handle_event(event?);
}
let outcome = run.finish().await?;
println!("{}", outcome.text);
```

This fragment omits the application's provider implementation, event handler and error wrapper. The complete executable consumer lives in `trogonai-harness-sdk/tests/fixtures/consumer`, with integration cases in `tests/native_session.rs` and `tests/lifecycle.rs`. That package has its own workspace and imports only the facade, native adapter and ordinary async helpers. It supplies an offline provider that requests a real file read and requires the actual successful tool result before returning an answer.

The consumer passes its configuration, end-to-end, confinement and lifecycle cases. It proves typed observations, authoritative command receipt and stop reason, answer text, exact request retry without another provider call, and changed-input conflict. Owning ACP, agent and native-host library tests, affected strict Clippy, the portable SDK Wasm build, formatting and repository lint also passed. These are local pilot results, separate from whole-workspace and hosted acceptance.

The standalone consumer passes 12 cases: 5 native-session cases and 7 lifecycle
cases. Its dedicated `github:workflows:ci:sdk-consumer` task checks formatting,
locked strict Clippy for all targets and features, and locked all-features tests.
The actual task passes locally, and the native CI test job invokes it before
workspace tests. The canonical verifier's optional SDK Wasm selection and
separate consumer gates remain a private, unactivated proposal.

The supported starting profile is volatile, local-executor and read-only. Its host serves `read_file`, `list_files`, `glob_files` and `grep_files` from the read and search tool components, which the native adapter carries and admits to the workspace alone, reading through the host's own directory tree. The runtime itself has no file tools: a host that serves none gives its sessions none. It grants no process, network or secret services, and opens no background executor. The supplied provider remains application-owned. The facade does not grant filesystem authority to that provider's own implementation.

A `Run` drives the production turn when polled. `finish` drains it and returns its outcome. Identical-request replay returns retained terminal metadata with empty answer text in this initial contract. The current pilot has no convenience `session.run`, managed executor or suspension API. [`Session::respond_permission`](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-sdk/src/lib.rs) answers the exact observed question under one retained command identity, and refuses a question from another session, one that is not pending or one whose details changed. [`System::reopen`](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-sdk/src/lib.rs) loads a completed session without calling a model, but only for a canonical profile such as `LocalHost::durable_read_only`; a volatile profile refuses it, and so does a stored session that holds a recovery checkpoint. The standalone consumer also passed real outside-path and static file/directory symlink refusals, plus forced unadvertised write and shell calls with unchanged files. Public lifecycle tests also pass busy admission, unpolled and partially polled run drop, distinct turns, deterministic provider refusal and real observation overflow. The overflow regression first exposed cancellation starvation from an always-ready provider stream. Checking cancellation between provider events makes the unchanged test stop that source early, release it, preserve `ObservationLimit` through `finish`, and perform no later provider polling. The original failure remains retained with the repair evidence.

A separate replay-overlap regression exposed an ownership bug: finishing a
replayed request could clear the active-run marker belonging to a newer turn.
The repair limits that release to the run that owns the turn. The new public
consumer case now passes while preserving the original cases, including busy
admission and exact retry. This focused repair does not establish every session
concurrency or release scenario.

Observation retention refuses more than 65,536 events or 16 MiB of encoded observations. Canonical session state refuses encoded state above 16 MiB after serialization; that check does not establish a pre-allocation memory bound. Static confinement and descriptor-relative reads must not be generalized into a claim that every filesystem tool resists concurrent path replacement.

## What Infinity contributes

Infinity's [quickstart](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/README.md) begins with a system builder, launches a thread, sends text and reads events. Its [builder](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/builder.rs) separates shared configuration from individual threads and offers local and externally driven execution.

Adopt that small conceptual surface: shared host configuration, session identity, identified input and typed output. Keep trogonai's current authority and persistence contracts underneath it. Local scheduling and durable continuation should become progressively available capabilities, rather than prerequisites for writing a first Rust caller. This design does not require an Infinity dependency.

## The existing Rust entry point

The [embedding reference](../../reference/harness/embedding.md#host-and-dependency-stability) explicitly identifies `trogonai-harness-acp::embedding` as an internal runtime adapter, not a stable native facade. WIT is the existing external stability boundary.

Direct Rust calls are possible today through [SessionRuntime](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-acp/src/embedding.rs). Opening it requires a `ServerState<T>`, a `SessionBackend<T>` and a `PromptHandler<T>`. Host, provider, model, tools, settings, storage and permissions are composed through the existing server configuration. The caller installs an observer and drives the returned turn future.

This source-checked fragment illustrates that existing call boundary after the caller has constructed the runtime. It was not compiled as a standalone consumer during this research:

```rust
use trogonai_harness_acp::embedding::{CommandResult, SessionRuntime};
use trogonai_harness_host::http::HttpTransport;

async fn run_existing<T>(
    session: &SessionRuntime<T>,
    request_id: &str,
    text: &str,
) -> CommandResult
where
    T: HttpTransport + Clone + 'static,
{
    let (_, task) = session.prompt(request_id, text, &[]).await;
    if let Some(task) = task {
        task.await;
    }
    session.result(request_id)
}
```

This returns a command receipt, not the model's answer. A `SessionObserver` receives text, tools, permissions, usage and completion observations. Constructing the runtime and collecting those events are the ergonomic gaps the facade should address.

The runtime contains `Rc`/`RefCell`, and its `TurnTask` has no `Send` bound. The supported starting point is a local executor. A facade must not silently promise compatibility with `tokio::spawn`, create an independent runtime, or add unsafe `Send` implementations. An optional executor adapter can run the local owner and expose bounded command/event channels after its behavior is verified.

The workspace declares edition 2024 and Rust 1.90. Every side effect the session itself has goes through a Wasm component and only the capabilities its host grants. The exception is the application-supplied provider, which is native code that does its own I/O. Native embedding therefore does carry the file-tool components and the Wasmtime engine that runs them; the native adapter embeds them at build time, so nothing is installed beside the application. The portable facade itself stays free of Wasmtime: compiled for Wasm, it has the file tools its embedding supplies as host tools, and none otherwise.

## Proposed everyday API

The convenience calls in this section are proposed extensions to the implemented pilot above. These sketches are not runnable installation instructions.

```rust
let system = trogonai::System::builder()
    .host(host)
    .model(model)
    .build()
    .await?;

let session = system.session().open().await?;
let answer = session.run("Explain this repository").await?;
println!("{}", answer.text());
```

`host` is an application-supplied capability profile: provider transport and credentials, admitted workspace access, tools, storage, clock/timer and permission handling. Native presets can assemble those capabilities without making a new caller reproduce ACP server setup. The model selection resolves against that host's provider configuration.

`run` drives the production turn and collects a typed outcome. The outcome retains the request ID, terminal command disposition, stop reason, usage and observation cursor alongside convenience text. An empty answer, a tool failure and successful completion must remain distinguishable. Generating a request ID for this convenience call does not authorize automatic retry after uncertainty.

A caller-supplied permission handler can resolve interaction requests. Without one, the convenience operation must return a typed interaction-required failure and cooperatively cancel its active invocation while preserving the command receipt. It must not silently approve, hang forever or retry the prompt. Interactive applications should use the run handle below so the pending turn can remain live while a person responds. This wrapper behavior requires its own public regressions before implementation.

## Streaming and interactive applications

```rust
use futures_util::StreamExt;

let prompt = trogonai::Prompt::identified(request_id, "Inspect the failing build");
let mut run = session.start(prompt).await?;

while let Some(event) = run.next().await {
    handle_event(event?).await?;
}

let outcome = run.finish().await?;
```

`Run` is the execution owner. Polling its stream drives both the underlying local turn future and delivery of typed observations; polling only an event receiver must not leave the turn unpolled. `finish` drains any remaining observations and returns the authoritative outcome. It does not start another turn or reconstruct success from displayed text.

Applications answer permission events through an exact session/request-bound response API. They can obtain a cancellation handle independently of the event stream, so cancellation does not wait for a held session lock. Existing request IDs, options and approval scopes must survive the adapter intact.

The stream adapter must be bounded. A slow consumer cannot create an unlimited queue, and lost events cannot be reported as a contiguous replay. Define and test the capacity refusal/cancellation path through the real observer seam. Event payloads retain their existing sensitivity; applications still choose what to redact before displaying or exporting them.

## Public concepts and ownership

| Proposed concept | Responsibility |
| --- | --- |
| `System` | Shared immutable model/host/tool configuration and admission limits; no automatic run merely because it was constructed |
| `Session` | Conversation and current runtime ownership; closes its volatile execution resource according to the existing cancellation contract |
| `Prompt` | Identified input, images and explicit turn options |
| `Run` | One admitted invocation, its event stream, cancellation and terminal receipt |
| `Event` | Typed observation projected from existing session events; never execution authority |
| `TurnOutcome` | Terminal disposition, stop reason, usage, identities and convenience answer text |
| Explicit durable profile | Admitted journal/store and fresh worker authority for recovery and later activation |

Keep the initial session and run handles local-executor values. A run must not outlive its session owner accidentally. Dropping a run cancels that invocation; dropping a read-only observation subscription does not itself cancel the session. A detached durable operation needs a separately acknowledged suspension/ownership transfer contract. Ordinary Rust handle drop must not acquire that meaning.

Expose domain errors such as busy session, invalid input, unavailable host capability, interaction required, cancelled work and uncertain outcome. Avoid making applications parse ACP JSON or error strings. Reuse existing value objects and receipts where their contracts already fit; introduce public wrapper types only where isolation from internal APIs is needed.

## Durable and event-driven use

Add durable operation as an explicit profile of the same facade after the underlying lifecycle acceptance passes. Reopening an identified conversation loads state without calling a model. Enqueueing identified input returns a durable receipt. Activating queued work requires a current host claim. A callback can retain a result without creating execution authority.

The current built-component E1 run advances through suspension, teardown,
external-input acceptance and reopen, then the successor refuses a saved turn
without captured provider, model and credential authority. Source inspection
shows that a host-managed provider captured without a host binding lacks
persistent identity; the refusal does not establish capture metadata loss. A
provider that declares a host binding is captured with it, and the
[durable provider authority](durable-provider-authority.md) note separates that
implemented path from the unbound case that still refuses. Preserve legacy
missing-authority and changed-authority refusals while establishing that
contract. The facade's suspension API remains unimplemented, and its reopen
loads only a completed canonical session.

Keep these actions separate in the API:

| Action | Required meaning |
| --- | --- |
| Open/load | Construct or recover a session without implicitly replaying an effect |
| Run/start | Explicitly admit active work |
| Enqueue | Acknowledge durable input before reporting success |
| Observe/reconnect | Read retained observations without activating work |
| Cancel | Stop current execution and preserve effect uncertainty |
| Suspend/transfer | Release only resources whose ownership was explicitly transferred and acknowledged |
| Resume/activate | Acquire fresh authority before consuming retained work |

The existing worker/inbox/scheduler contracts already provide much of this vocabulary. The [external-work host profile](../../reference/harness/external-work-profile.md) describes its supported library boundaries. A facade should compose that work rather than invent another queue or journal.

Do not advertise zero idle compute, arbitrary cross-store relocation, completed-effect restart recovery or built-component suspension from this API design. Those require the open HYD lifecycle and measurement evidence. A small synchronous file operation should still use the existing immediate path.

## Package boundary

Create a dedicated public facade crate over the production session machinery. Do not use the smaller low-level agent loop as a shortcut that drops product session behavior.

The portable facade owns its public request/event/outcome/error types and async entry points. Concrete filesystem, process, HTTP, credentials and executor integration stay in a native composition crate or explicitly selected platform layer. Wasmtime hosting remains optional. The core continues to use host capabilities and standard futures.

Keep ACP JSON, server internals, concrete HTTP transport parameters and unrelated terminal rendering types out of public signatures. Re-export only intentionally supported domain types. The facade should not start a listener, worker or background runtime as an import side effect, and native host presets must state their capabilities.

The current ACP adapter has dependencies beyond what a small SDK caller should need. Rendering is no longer one of them: the subagent status line it used now lives in `trogonai-harness-output::status_line`, and `trogonai-harness-core` remains only a dev-dependency for `/trace` tests. First map which production composition requires the rest. Then move shared session composition downward or isolate adapter-only dependencies without copying the engine or creating a cyclic crate graph. Measure the external consumer's dependency graph before promising a lightweight package.

Pin a Git revision or use a path dependency during the pilot. Registry publication, package-name availability, MSRV and feature compatibility need explicit checks before installation instructions are presented as supported.

## Implementation sequence and acceptance

Start with the local Rust facade and an application-shaped external consumer. Follow with native presets and streaming/interaction support. Add a managed executor adapter only when a caller needs it. Durable/local-step APIs follow actual lifecycle conformance.

Before calling the first release usable:

- A separate Rust package depends only on the intended public facade and chosen host adapter, with no workspace-internal imports.
- An offline scripted provider drives the real production session through prompt, text, tool intent/result and terminal outcome.
- The caller can consume events and finish a turn on a local executor; admission does not accidentally launch work twice.
- Identical request retries retain their receipt; changed payloads conflict, including after a lost command reply.
- Permissions require an exact response; the missing-handler path terminates with its documented interaction outcome.
- Cancellation, abandoned run handles, dropped observers, provider failures and bounded slow consumers release the resources they own.
- Multiple sessions make progress within explicit limits, while one session preserves ordering.
- The native consumer carries its file-tool components inside the native adapter and needs nothing installed beside it. The portable facade passes the prescribed Wasm check without Wasmtime, and an executor adapter has a separate threading/cancellation proof.
- Durable examples are enabled only for the profiles with actual restart, fencing, pending/completed-effect and ownership-transfer acceptance.

The local standalone consumer now passes 12 tests for the limited profile described above. The remaining acceptance requirements still govern a usable release. The convenience sketches in this document have not passed an external-consumer gate.

## Source boundary

The upstream design comparison uses Infinity commit `e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8`. The later pilot results above do not establish merged source, registry publication or a stable release.
