# Infinity findings

Research snapshot: 2026-11-06. See [method and scope](method.md) and the [research index](index.md).

## Overall assessment

Infinity is a coherent example of designing an agent runtime around events that arrive later. Its useful contribution is the relationship between a short execution slice, a durable thread, an asynchronous tool invocation, and a callback that becomes new input. That model is relevant to coding agents waiting on builds, tests, reviews, remote jobs, and approvals.

The public repository contains a Rust core, local scheduler, Lambda application, RAP protocol and client crates, MCP and RAP bridges, provider adapters, daemon, coding interfaces, and sandbox implementations. The core manifest declares version `0.2.0`; this is a source version, not a verification of registry publication or API stability. (U01; U28.)

Infinity should not be equated with adopting all of Hydro's distributed programming machinery. The inspected agent-core dependencies are conventional Rust async and protocol dependencies. `hydro_lang` appears in the Slack dataflow/application portion, with its own simulation-related dependency constraints. The event-slice pattern can be studied independently of that stack. (U28; U29.)

## Execution slices and durable identity

### The useful abstraction

The architecture describes one input queue carrying user text, tool results, subscription events, child reports, authentication challenges, and wake-ups. A group identity routes a message to a conversation thread. An execution slice reconstructs history and processed-input state, prepares input, obtains model output, synchronizes accepted history, dispatches asynchronous work if needed, and returns. A later result arrives through the same input boundary. (U30; [U03:423-592](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/thread.rs#L423-L592).)

This creates a separation that ordinary agent loops often blur. The conversation can remain logically alive while no model request is active. The operation can remain alive at a tool server while the agent's execution slice has ended. The scheduler needs only enough durable information to admit another slice later.

For trogonai, the relevance is not that all tools should become remote. It is that waiting for an external system need not retain the entire turn machinery. A local file read still benefits from an immediate result; a CI completion after an hour is a different lifecycle.

### What a slice still waits for

The documentation's “never blocks on anything external” formulation needs a precise reading. The implementation awaits storage, model-provider initiation and streaming, and the invocation HTTP acknowledgement. The core uses Tokio cancellation and timer primitives. It avoids waiting for the long-running tool's final result within a step; it does not eliminate every network wait or every allocated future. ([U03:482-590](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/thread.rs#L482-L590); [U02:1520-1580](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/event_processor.rs#L1520-L1580); [U12:71-129](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/tools/rap_tool.rs#L71-L129); U28.)

This matters for cost. Waiting for model output can still consume a serverless invocation's billed duration. Tool acknowledgements need timeouts and admission budgets. Store loads and history reconstruction create latency on every cold slice. “No idle compute” can be a deployment property between slices, but it is not a claim that the system has no storage, queue, networking, or external-worker cost.

### Synchronous loopback is a deliberate exception

Tools advertise whether they support synchronous execution. A synchronous tool can return a result inline and trigger another model round within the same slice. Thread spawning uses that path, with a history synchronization before creating a child. Unknown tool names also loop back with a corrective result. ([U47:75-122](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/tools/mod.rs#L75-L122); [U02:1780-1884](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/event_processor.rs#L1780-L1884).)

The reason is semantic as well as performance-related. Splitting a tiny control operation across queue deliveries creates an interruption window and an unnecessary store round trip. This is a useful pattern for trogonai: distinguish immediate host control from externally pending work by contract, rather than treating every async Rust function as a durable suspension.

## History, streaming, and commit order

### Buffered output versus accepted input

`HistoryManager` separates committed history, known-safe pending items, unvalidated inputs, and the assistant's in-flight turn buffer. A successful flush moves buffered output into the persistent history path. A failed model stream can discard its partial turn before retrying. Inputs not yet validated by a model response remain distinct from committed history. ([U02:141-180](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/event_processor.rs#L141-L180); [U02:355-447](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/event_processor.rs#L355-L447); [U02:471-572](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/event_processor.rs#L471-L572).)

That separation is worth learning from because a UI may already have displayed partial text even though it never became authoritative history. A model-visible transcript is not the same object as a durable work queue. In particular, trogonai must retain the acknowledgement of accepted work even if it chooses to withhold a failed model round from conversational history.

### Commit before dispatch

The high-level step calls `history.sync()` before invoking the asynchronous action. This means a result that returns quickly has a stored call to attach to. That is a good ordering barrier and a pattern trogonai should preserve wherever it adds external callbacks. ([U03:563-590](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/thread.rs#L563-L590).)

The barrier does not make the dispatch atomic with persistence. If a process exits after the history commit and before the POST, a call can be recorded without ever reaching the tool server. If the server accepts the POST but the acknowledgement is lost, the runtime cannot infer whether the external operation exists. The examined high-level path does not constitute a transaction across the conversation store, network, and tool server. A separate durable dispatch protocol or reconciliation contract is required for that stronger guarantee.

### Deduplication is not one indivisible transaction

`HistoryManager::sync` appends messages through the conversation store, then adds selected processed-input IDs through the state store. It ignores the returned error from adding those processed IDs. User text and subscription events are the selected durable IDs; tool-result matching uses history instead. ([U02:627-671](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/event_processor.rs#L627-L671).)

The documentation describes these actions as occurring in the same synchronization operation. The implementation uses distinct trait calls and, in Lambda, distinct storage systems. “Same method call” is not “same atomic commit.” A crash or store failure between them is an explicit failure window to test, not evidence for end-to-end exactly-once processing.

The DSQL conversation store reads the maximum message order, builds following orders, opens a transaction, and inserts with `ON CONFLICT (session_id, message_order) DO NOTHING`. The implementation relies on serialized writers for a thread. It is not a substitute for trogonai's epoch-fenced write contract if two workers can overlap. ([U19:228-286](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-lambda/src/conversation_history.rs#L228-L286).)

### Local persistence is weaker than an acknowledged journal

The daemon wraps in-memory stores with per-thread JSON files. Its metadata, conversation snapshot, and state save helpers call `std::fs::write(...).ok()`. Their signatures do not return those write errors. The separate session index saves with a direct file write. ([U23:348-374](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-daemon/src/memory_store.rs#L348-L374); [U23:1053-1062](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-daemon/src/memory_store.rs#L1053-L1062); [U24:94-98](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-daemon/src/session_store.rs#L94-L98).)

Verified source observation: these helpers do not expose a failed disk write to their caller. Inference: successful in-memory mutation can be mistaken for persistence if the application relies on these helpers for crash durability. This study did not inject a disk-full failure or trace every caller. It is enough to conclude that trogonai should not import this persistence strategy in place of acknowledged journal writes, exact retry identity, and fencing.

## Local scheduling and hibernation

### A pool of active drivers

The local router owns a `FuturesUnordered` pool of thread-driver futures and a map of routing channels. It reuses a live driver when one exists, removes a completed driver's entry when appropriate, and creates a driver for admitted input when none is live. This avoids retaining a separate spawned task and its worker entry indefinitely for each completed idle thread. ([U04:239-395](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/local/router.rs#L239-L395).)

The router also catches panics around individual driver futures, containing a failed driver rather than silently losing the entire router. That is useful fault isolation, although catching a panic does not itself repair any external effects or persistence that were in progress. ([U04:365-385](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/local/router.rs#L365-L385).)

### Idle is not identical to waiting on a tool

The final idle check is synchronous with the router on the same local executor. It drains attach requests, checks for queued input without yielding, then chooses whether to continue, park, or exit. If `thread.awaiting_tool_result()` is true, it returns `AwaitInput`. Otherwise it can exit. Established subscriptions do not keep the driver resident. ([U05:321-364](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/local/driver.rs#L321-L364).)

This is a material qualification to the broad landing-page description. A locally idle subscribed thread can release its driver and later respawn on an event. A local thread with an unanswered tool call retains its driver while awaiting the result. Step-mode Lambda slices can return after dispatch because their queue and storage provide the later activation boundary. The two modes have different retained-resource behavior.

For trogonai, measuring this distinction should precede any claim of “agent hibernation.” The question is which objects remain: a session, journal cache, Wasmtime store, observer, provider future, MCP owner, subprocess, subscription, or only durable identifiers. Destroying a guest resource that owns cancellation can terminate work; it is not automatically a safe hibernation mechanism.

### Unbounded channels are part of the implementation

The local router and driver interfaces use unbounded Tokio channels. Its worker map and future pool are shaped by active input, but the examined paths do not provide a universal per-tenant or global admission budget. A burst can therefore create memory and provider pressure independently of the efficiency of idle driver cleanup. ([U04:239-261](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/local/router.rs#L239-L261); [U04:359-364](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/local/router.rs#L359-L364); [U48:125-147](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/builder.rs#L125-L147).)

The transferable idea is scheduling only active work. The exact unbounded transport is a poor default for trogonai, which already models bounded resource admission and explicit capacity failures. A production scheduler also needs fairness across sessions and limits on active model requests, queued bytes, histories being loaded, and tool-owner resources.

## Ordering, interruption, and deferral

### Per-thread serialization

Step mode partitions a delivered batch by group, runs groups concurrently, and expects steps for one group to be serialized by the embedding transport. The documentation presents SQS FIFO message groups as the Lambda mechanism. Within a single system instance, the mutable system reference serializes calls. (U31; U48.)

This is a division of responsibility: the core expects a scheduler guarantee. It should not be mistaken for a storage-level fence. Misconfigured queue visibility, overlapping consumers, direct invocations, or stale workers are questions for the embedding and its durable owner contract. trogonai already has a stronger place to express owner takeover, and should keep it even if a queue usually serializes deliveries.

### Steering and synthetic events are different

The local driver cancels an in-flight completion when user text arrives, collects other queued inputs, and feeds the user interruption into the next round. Non-user inputs are held for later processing while the completion remains in flight. The local deferral policy holds subscription events and child reports while an active tool call is pending, preventing an unrelated event from replacing that pending call with a synthetic interrupted result. ([U05:134-209](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/local/driver.rs#L134-L209); [U07:1-31](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/defer.rs#L1-L31).)

This avoids a common agent bug: a progress event or sibling report arrives, the runtime treats it as a new user turn, and a valid tool result later gets classified as stale. The design insight is to classify input by its scheduling semantics, rather than append everything to a transcript on arrival.

### Platform parity has an explicit caveat

The Lambda application calls `system.step` with `NoDeferral`, explaining that there is no in-process place to retain deferred events. The core's `NoDeferral` processes those events immediately and accepts their interruption semantics. The local driver's `InMemoryDeferQueue` also explicitly loses deferred items if the process dies. ([U18:174-178](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-lambda/src/event_handler.rs#L174-L178); [U07:28-82](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/defer.rs#L28-L82).)

Therefore local and Lambda code share much of the engine but do not provide identical event-deferral behavior. For trogonai, a durable inbox should retain arrival order and pending events independently of either a resident future or a Lambda invocation. The implementation should make policy differences explicit if exact equivalence is not intended.

## Reactive Agent Protocol

### Invocation and callback model

RAP sends a JSON POST containing operation, arguments, tool call ID, optional provider call ID, callback URL, group ID, and optional user/ancestor metadata. The tool acknowledges reception and later posts a callback. Callback families include result, subscription event, OAuth challenge, user choice, and view update. Toolsets advertise discovery metadata and schemas. ([U10:42-60](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/rap-protocol/src/lib.rs#L42-L60); U32; U33.)

The central benefit is decoupling a request's lifetime from a long-lived transport connection. Tools can run as ordinary web services and deliver results after the initiating agent process disappears. This is especially attractive for external build services, scheduled monitoring, and approval workflows. It is less compelling for fast local operations where callback routing and durable admission would add overhead without reducing meaningful retained resources.

### Acknowledgement is not completion

The spec requires an immediate HTTP 200 and says the body is an acknowledgement, not a result. The reviewed `invoke_rap_tool` treats any 2xx as accepted and converts non-2xx into a descriptive error callback path. The helper performs one HTTP POST through its abstract client. It does not itself implement the spec's suggested exponential retries. (U32; [U12:61-129](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/tools/rap_tool.rs#L61-L129).)

The compatibility policy should be explicit if trogonai implements RAP: whether to accept all 2xx, how to handle 202, where durable acceptance occurs, and which failures are retryable. A timeout after the request reached a server is an indeterminate outcome, not proof that nothing happened.

### Subscription identity is the major adoption gap

`RapSubscriptionEvent` names the group and originating tool call, carries text, and offers `associative` and `final`. It has no per-event ID or sequence. The common bridge assigns a fresh UUID to every subscription callback it receives, specifically to preserve repeated legitimate events from one subscription. Tool results instead get a deterministic ID based on their tool call. ([U10:165-176](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/rap-protocol/src/lib.rs#L165-L176); [U09:39-59](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-rap-bridge/src/lib.rs#L39-L59).)

That choice means an HTTP retry of one subscription event cannot be distinguished from a second real event with identical content using these fields alone. Content hashing is not a general fix: two legitimate log lines or alerts may have identical bytes. A durable trogonai integration needs a producer delivery identity, a monotonic producer position, or an explicitly documented weaker delivery contract. This should be resolved before allowing callbacks to spawn automated agent work.

### Subscription routing and transcript shape

An established subscription receives an initial result. Later events cannot be appended as repeated results for that already-answered call without breaking provider transcript structure. RAP recommends synthetic tool-call/result pairs. Associative events go inline; non-associative events normally create child threads. A final flag ends tracking. (U35.)

This is a useful presentation technique, but the synthetic call is a projection of external input. It must never become permission to execute a reserved tool name or evidence that the model requested an operation. trogonai should retain the original source event and apply its own bounded transcript projection. A callback's preference for inline versus child execution is input to host policy, not authority to create unlimited children.

### Cancellation, closure, and migration

RAP cancellation and thread closure are best-effort notifications. Cancellation may be ignored and is sent to all configured tool servers. Subscription tracking is per thread, and the spec does not require automatic cancellation on thread closure. (U36; U35.)

Migration is more ambitious: servers declare `needsMigration`, the runtime stops the source loop, starts destination tool services, transfers server state, waits for success, transfers conversation state, then cleans up the source. The daemon has a concrete orchestration path for this. The protocol does not define a global atomic transaction across all migrated services. (U37; [U46:55-115](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-daemon/src/migrate.rs#L55-L115).)

For trogonai, cancellation should mean local revocation and eventual cleanup receipts, with a remote cancellation attempt as one part of it. Migration should be treated as a future relocation protocol with owner fencing and resumable reconciliation, not a transparent move enabled by copying history.

## Security and trust

The RAP specification leaves the authentication scheme to the implementation and recommends schema validation, authentic callbacks, matching pending calls, replay protection, and HTTPS. The wire's `user_id`, `group_id`, and `thread_ancestors` are data supplied in a message, not cryptographic proof of identity or authority. (U32; U33.)

The local callback listener binds loopback and handles JSON POSTs. Its handler collects the body before parsing, with no explicit body limit or authentication check in that function. Malformed callback logging includes the raw body. The plain client documents itself as unauthenticated. In contrast, the inspected CDK construct configures the Lambda callback Function URL with AWS IAM authentication. ([U11:15-22](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/rap-client/src/callback_server.rs#L15-L22); [U11:101-132](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/rap-client/src/callback_server.rs#L101-L132); [U41:46-77](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/rap-client/src/http.rs#L46-L77); [U22:175-196](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/agent/lib/infinity-agents/index.ts#L175-L196).)

These are different deployment boundaries. It would be inaccurate to describe all Infinity callbacks as publicly unauthenticated, and equally inaccurate to treat the local listener's trust assumptions as sufficient for a remotely reachable trogonai service. The trogonai adapter should derive identity from admitted host transport and registered operations, cap bytes before allocation, and avoid raw-body logs.

The protocol crate is not a serialization-only dependency: `rap-protocol` includes `PlainCallbackClient`, which owns a reqwest client, and helper functions that log send failures rather than return them to a durable retry owner. Its plain client's POST does not call `error_for_status`. This is a reason to avoid adding the crate directly to trogonai's portable core without a dependency split and explicit delivery contract. ([U10:239-291](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/rap-protocol/src/lib.rs#L239-L291); U51.)

## Threading and inherited context

Child threads can inherit ancestor history up to a safe spawn position or start fresh. The store loads ancestor slices and substitutes applicable compaction summaries. The safe cutoff excludes unanswered calls. The spawn tool seeds the child's own copy of its spawn call so later parent compaction cannot erase the context it needs to pair instructions and reports. ([U06:9-22](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/traits.rs#L9-L22); [U06:60-151](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/traits.rs#L60-L151); [U17:111-165](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/tools/thread.rs#L111-L165).)

The useful lesson is that child history needs provenance and stable cut positions. A parent's later mutation or compaction must not silently rewrite what a child was supposed to know. Conversely, inherited conversational context is not inherited permission. trogonai already re-resolves child authority through host-owned ancestry; an external ancestor list must not replace that mechanism.

A non-associative subscription event's new thread can still inherit substantial ancestor context. “New thread” does not guarantee a small prompt or cheap memory use. Fresh context is an explicit choice. Benchmarking should include ancestor reconstruction and duplicated provider context rather than count only tiny child records.

## Observers, reconnect, and configuration

`ThreadObserver` receives events synchronously at the point they are emitted and can answer attach requests with a replay snapshot. The snapshot includes history, current reasoning, whether completion is active, and pending user choices. The intended invariant is that a subscriber sees an event either in its attach snapshot or through later broadcasts without an in-process attach race. ([U13:11-40](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/observer.rs#L11-L40); [U14:71-88](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/events.rs#L71-L88).)

This is useful architecture for a daemon with multiple clients. It does not automatically give durable exactly-once delivery across disconnects and process crashes. A UI subscription, a durable observation cursor, and a work-inbox position are distinct cursors. trogonai already has versioned observations and a durable history projection with prefix-bound cursors; reuse those rather than replacing them with an unversioned snapshot format.

`ThreadConfigSource` resolves tools, prompt additions, and lifecycle notifier when loading a thread; `ModelSource` resolves the provider, model identity, context window, and image capability for a completion. This makes policy selection explicit and lets one runtime serve different sessions. ([U15:15-45](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/config.rs#L15-L45); [U16:12-42](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/model.rs#L12-L42).)

The pattern is worth preserving in trogonai's existing settings and model boundaries. A newly selected model can apply to a future completion while an in-flight request retains its original selection. Security-sensitive tool admission and credentials still need host authority independent of mutable display or model metadata.

## MCP compatibility and coding harness

The MCP bridge presents lazily connected stdio or Streamable HTTP servers as Infinity tools. It owns concrete Tokio subprocess and reqwest transports, initializes a server, and serializes operations through its client. The inspected stdio response shape does not carry a JSON-RPC ID and its read loop returns the first parseable response shape. This supports a focused interoperability surface, not an assumption of parity with trogonai's richer MCP owner and interaction machinery. ([U25:33-59](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-mcp-bridge/src/lib.rs#L33-L59); [U25:76-136](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-mcp-bridge/src/lib.rs#L76-L136); [U25:138-210](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-mcp-bridge/src/lib.rs#L138-L210).)

Infinity Code adds a daemon for session lifetime independent of the terminal. Its docs describe backgrounding busy work, headless task submission, session switching, and persistent history. Those are useful product patterns for trogonai if users need detached work, but each requires a precise stop-versus-detach contract and durable ownership. (U40.)

Git and Jujutsu coding workflows isolate per-thread changes in worktrees or workspaces. Child changes are incorporated through a squash operation. A regression test explicitly preserves a child's changes when the thread closes without squashing, which is a useful distinction between completing a conversation and integrating its output. (U38; U39; U45.)

The local sandbox backend optionally applies macOS `sandbox-exec` or Linux bubblewrap. The inspected macOS profile starts from allow-default and denies writes outside admitted paths; the Linux command read-only binds the host root and makes selected paths writable. It is not a universal proof of network isolation or secret invisibility. The unsupported-platform path warns about unsandboxed execution. Worktree isolation and operating-system security isolation are separate properties. ([U26:104-122](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/sandbox-local/src/backend.rs#L104-L122); [U26:300-442](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/sandbox-local/src/backend.rs#L300-L442).)

Adopt the ability to inspect a child result and integrate it explicitly. Do not adopt a broad “sandboxed” label, automatic squashing, unrestricted environment inheritance, or platform fallback without a host-owned capability contract.

## Performance claims and maturity

The website and README say the runtime is light enough for 75,000 agents in Raspberry Pi memory. The retained benchmark source is a useful reproducible starting point: it launches agents in waves against a scripted in-process provider and synthetic tool, with defaults of 10,000 agents, 20 turns, and waves of 500. Each turn exercises model/tool/result plumbing; RSS is sampled after agents are idle. (U01; [U08:1-21](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/examples/agent_scale.rs#L1-L21).)

The workload does not run a real `cargo test`, despite the synthetic tool name and model arguments. It returns fixed output text. It does not establish real provider concurrency, subprocess cost, per-agent Wasmtime memory, external tools, long-lived pending-call footprint, or Raspberry Pi hardware results. No benchmark was run in this task.

The benchmark's strongest contribution is methodological: measure the memory of idle identities after realistic message round trips instead of counting empty handles. trogonai should extend that method to separate guest resources, host resources, active model work, histories, subscription owners, and tool processes. A design can retain very little CPU while still consuming substantial memory or durable storage.

The project is a promising source of ideas with concrete implementations and tests, but its crate version and claims are insufficient adoption gates. The persistence and delivery qualifications above argue for selective architectural adoption with focused proofs, rather than assuming the entire stack carries trogonai's current authority and recovery guarantees.
