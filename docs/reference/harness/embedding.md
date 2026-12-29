# Typed session embedding

The `trogonstack:trogonai@0.1.0` `embed` world adds a typed session interface beside
the existing ACP lifecycle worlds. `trogonai-embed.wasm` uses the production ACP
session runtime, permission handling, history handler, and provider transport.
The WIT declaration is [embed.wit](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/wit/embed.wit).

## Commands and ownership

`agent.open` takes the component configuration JSON. `defaultModel` selects the
model for this session. `permissionRules` is an ordered array of
`{"permission", "pattern", "action"}` rules (`action` is `allow`, `ask` or
`deny`) added after the session's configured rules; the last match wins, so a configured deny still applies unless a later rule overrides it,
and a malformed entry refuses the session rather than being dropped. A session refuses to open with
`DenyRuleIgnoredInFullAccess` when a `deny` rule is given to a full-access session, where no rule applies, and with
`PermissionRulesUnreadable` when anything but a `deny` follows settings rules that could not be read.
`permissionMode` (`ask`, `auto`, or `yolo`, also spelled `full-access`) sets the session's permission mode in place of
the one settings and the environment would choose; a value that names no mode refuses the session. A `credential` field is refused: the host-owned provider
service authenticates, and the configuration must not carry a credential string.
The host owns the imported storage, tools, clock, random, and HTTP capabilities.
The default Wasmtime host denies HTTP. A host must explicitly install its
allowed provider transport.
Typed sessions use the permission policy resolved at startup. A valid
`TROGONAI_AGENT_PERMISSION_MODE` overrides configured settings; absent a preference, the
existing Rust startup default is `auto`. Selection prefers the registry default
when it enforces that policy, then the first registered mode with the same
policy. The reported mode and enforced permission policy always agree.

If no registered mode represents the startup policy, opening or restoring a
session fails before changing the active session or writing session storage.
Custom registries retain their mode names and policies; trogonai does not synthesize
a mode or substitute a more permissive policy. The shipped registry offers
`auto` (Auto), `ask` (Ask), and `full-access` (Full access), in that order,
enforcing `auto`, `ask`, and `yolo` respectively.
The registry default is `auto`. All shipped modes admit the full tool set;
permission policy determines whether an action needs approval or safety review.
The removed `code` identifier is unknown and cannot change session settings.
ACP mode option values report their permission policy in
`_meta.trogonai.permissionMode`.

New, loaded, and resumed sessions repeat startup selection. A session-local
mode switch affects future turns, preserves authority captured by an active
turn, and does not write a durable permission preference. Durable preferences
remain owned by the host's startup settings storage. Unresolved sensitive calls
produce permission observations for the embedding host to answer.

A session resource owns its runtime and event journal. Dropping it cancels its
turn, closes pending permission requests, and aborts its stream producers.
`prompt`, `steer`, `cancel`, and `respond-permission` carry caller-chosen request
IDs. Retrying the same ID and payload returns the retained receipt; changing
the payload under that ID is rejected. IDs are scoped to the session.

| Disposition | Meaning |
| --- | --- |
| `pending` | Work is admitted and its terminal disposition is not known yet |
| `accepted` | The command completed successfully at the runtime boundary |
| `rejected` | The command was refused or failed at that boundary |
| `unknown` | No receipt exists, or admitted work lost its completion before it could be recorded |

Use `command-status` after losing a reply. `unknown` is not permission to retry a
side effect under a fresh ID. A prompt receipt is separate from tool outcomes;
inspect the events to learn what happened during a turn. `steer` adds guidance
to the active ACP turn. A steer that arrives while the model is still writing
its reply, before the reply names a tool call, stops that model call: the text
already written stays in history, the guidance follows it, and the same turn
continues with the next model call. Only one steer stops a given model call;
others that arrive before the turn continues join the same continuation. A
steer that arrives after the reply names a tool call, while tools run, or while
context is compacted waits for the next model call. A cancel wins over a
pending steer, and a reply that finishes before the stop is seen keeps its own
ending. Retrying a steer's ID does not enqueue it again. It is rejected when no
active turn accepts guidance or its queue is full.

`prompt` images are `embedded-image` values: either an `artifact` reference the
host already owns, or `inline` bytes with a declared media type for a caller
with no artifact scope. Both are capped at 5 MiB of raw bytes, must be a media
type trogonai supports, and must have content matching that type; an artifact must
also match its digest. A prompt with no text and only images is valid.

Permission observations include a session-local request ID. Pass that ID to
`respond-permission` with `allow-once`, `allow-always`, or `reject-once`. A reply
for a missing or already settled request is rejected. Dropping a session closes
its permission waiters even while the turn holds its runtime lock.

Native file mutations retain the host-staged preview through permission
handling. Allow Once commits that exact change; Allow Always retains only the
offered file scope. A stale target or preimage is refused without substituting a
replacement change.

## Provider-executed web search

For an explicitly declared provider-executed `web_search`, the guest checks
the host catalog for the request's selected model before sending it. This can
require one additional catalog fetch per request. A missing model, a denied
catalog or a missing search capability withholds search. Cancellation stops
the request. The guest refuses a forced search or a required tool choice with
no remaining tools. A host callback with the same name follows the ordinary
host tool policy.

## Host-supplied skills

Build `trogonai-skills-embed.wasm` with `mise run harness:component-skills-embed`.
The `skills-embed` world extends `embed` with the `host-skills` interface.
Use `HostState::with_skills` to supply a bounded `SkillCatalog` and
`instantiate_skills_embed` to select the profile. A catalog alone does
not enable skill reads on the other profiles.

The guest checks capability discovery at session open. When the host
grants `SkillService` and the session permits it, the model can see the
catalog and use `skill` to read a listed skill or a relative text resource.
A location such as `host-skill:release` identifies a catalog entry.
Use the returned `next_offset` in bytes when a chunk is incomplete.
The host rejects a byte offset inside a UTF-8 character.

The host checks its live grant on every read. To suspend access, call
`set_capability_availability(Capability::SkillService, false)`. To withdraw
the grant, call `revoke_capability(Capability::SkillService)`. Neither action
can remove content already sent to the provider or retained in history.

## Durable queue and recovery

Durable queue recovery requires a host-owned journal grant for the exact
session and store scope. The Rust host installs a `JournalAuthority`; the guest
cannot choose a different journal or acquire authority by naming a session. Use bindings and
components built from the same WIT source.

After opening a fresh idle session, call `attach-journal` before admitting work.
`follow-up` acknowledges a queued prompt without running it. `pending-inputs`
returns its durable input ID, and `run-pending` explicitly starts that input
under the current session policy. Exact follow-up retries retain their receipt;
changed payloads are refused, and a consumed input cannot be run again.

`agent.reopen` loads the host-authorized session and its journal without making
a provider request. The host must restore the session admission and grant the
current journal writer epoch before reopening. Old resources are fenced after
writer takeover. Reopening does not automatically drain queued inputs or replay
an interrupted tool call. Use `run-pending` for queued work and `resume` for a
saved interrupted turn. Ambiguous tool effects require reconciliation rather
than automatic redispatch.

`snapshot-journal` checkpoints acknowledged journal state while retaining
pending inputs and interrupted work. It does not compact the model context.
The durable work journal is separate from the observation journal below;
reopening does not restore the earlier event stream's sequence cursor.

## Rust journal-owned read admission

Rust embedders using `SessionRuntime` can explicitly admit an anonymous recorded
read with `admit_recorded_read_resume().await`. The runtime must already be
loaded for the exact session and attached through a confirmed current worker
claim, as with `SessionRuntime::open_for_claim`. Admission itself starts no turn:

```rust
runtime.admit_recorded_read_resume().await?;
```

The supported profile requires a completed canonical baseline matching the
journal's authenticated history, a fully recorded successful local workspace
read, and no ambiguous or yielded effects. It excludes native recovery
checkpoints, images, partial assistant output, context compaction, external
operations and subscriptions. Current tools and their mode must remain within
the admitted read-only workspace tool set; MCP, subagent and additional-directory
capabilities are outside this admission.

The current explicit provider must be anonymous, with no credential or declared
host binding. Admission binds that provider instance and its selected route and
model, the current tool and permission policy, the exact checkpoint and journal
state, and the confirmed claim and store. A changed bound provider cannot use
an anonymous capture. Captured credentials and attempt budgets are preserved.
Saved turns with a captured host-provider binding continue through the existing
identity-matching path.

A successful admission stores a runtime-local, nonserializable grant. Prompt
handling consumes it once and revalidates current state and authority. The
method returns no transferable credential or durable execution receipt.
Cancellation revokes an unused grant; further recovery requires fresh admission.
Ordinary `resume` retains its existing credential checks. Continue through the
existing worker lifecycle; input acceptance and this grant do not replace
current-claim fencing at provider and tool boundaries.

The experimental [Rust SDK guide](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-sdk/README.md) describes
`JournalCapability`, application-driven queued hosts and the explicit
`System::register_queued_read_resume` entry. These Rust admissions add no
credential field to the component protocol.

## Code mode

The `core` world, and so `embed`, imports `script-runs`, as does the `terminal`
world
([script-runs.wit](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/wit/script-runs.wit)): the sandbox a code-mode
program runs in. The host runs the program; the guest answers every request it
pauses on under the turn's own permission policy, so the host never calls a tool
for it. A host without a sandbox still links the interface and answers
`available()` with `false`. The guest offers `run_script` only when a program has
something to call: the host brokers MCP or runs language servers, or a tool
allows it.

A tool allows it by answering `true` from `Tool::script_callable`, and a program
then calls it as `tools.<name>(arguments)`. A tool an embedder describes to the
agent, in a host-tool manifest or through `list-tools`, never does: such a tool
always needs approval, and registering one does not hand it to programs. The
application that composes a native agent opts a tool in, either in its own `Tool`
or by admitting a component or host tool itself
(`HostToolRuntime::from_admitted_definitions`): one that only reads and runs
unattended, or one that declares the file change it makes. Whatever a tool
answers, it is callable only when the account under a script's result can say
what its calls did: it is `ToolRisk::ReadOnly`, it returns the one file change it
makes from `Tool::declared_file_change`, or it runs commands and answers
`Tool::script_commands`.

`ScriptCommands` is how a tool runs a command for a program. `script_command`
reads a call's arguments into the command and its timeout, or refuses a call that
asks for a session. `running_to_the_end` returns the same tool, which then waits
for each command to end, leaves no process running, and reports a `CommandRun` on
`ToolObservations::command_run`. The program's answer is made from that, never
from the text. `ShellTool` and the presentations' `BashTool` answer it. A tool
described in a host-tool manifest or through `list-tools` cannot, whatever its
name, so an embedder's own command tool is not one a program may call.

`Command::ending_detached` and `Pipeline::ending_detached` ask a process host to
end what a command started and let go of. A `ProcessSpawn` or `PipelineSpawn` of
your own has to honor `Command::detached` for scripts to leave nothing running.

A program's change is prepared, staged and approved with what the turn uses for
a direct one, which a host that runs `dispatch_step_calls` gets without doing
anything. A `CallPermission` that puts file changes to a person must do so in
`decide_nested` too: `TurnCallPermission::decide_nested_asking` takes the
prompter. A `ToolExecutor` carries `ToolExecutionRequest::approver` into its
`ToolMachine`, as it did for MCP calls; without it no staged change can run.
What a script committed comes back on `ToolExecutionResult::script_changes`,
and the turn hands each change to the host's `CommittedFilePublisher`. Its
`ran_commands` says whether the script ran a command.

A program's time waiting on a command does not count against its deadline. The
agent says so before it answers (`PendingRequest::not_counting`,
`WaitingRun::not_counting`), and a `ScriptSandbox` that enforces the deadline has
to move it in `extend_deadline`; the default ignores it. `script-runs` has no way
to say it, so a WebAssembly host counts all of a program's waiting. Nothing is
lost there: a component has no process to run a command in, so its programs are
never offered one.

`tools.<name>` crosses `script-runs` and `trogonstack:trogonai-script` as an
ordinary tool call whose name starts with `tools.`, so neither interface changed
for it. A host that answers a component's calls itself must accept that prefix.

The Wasmtime host installs a sandbox with `HostState::with_script_sandbox`,
lowering every limit a guest asks for to the cap it is given. The runner loads
one with `--script-sandbox <component>` in `--native` mode, for the `core` and
`terminal` worlds alike. The terminal offers `run_script` only beside a broker,
since it runs no language servers and none of its tools allows it.

`script-runs` hands the guest one request at a time, so a program's calls run
one after another through it. A native agent drives the sandbox component
directly instead, and there a program's tool calls are async imports
(`trogonstack:trogonai-script@0.3.0`): calls a program awaits together, as with
`Promise.all`, are all open at once, the agent runs them side by side through
the turn's dispatcher, and a call the program stops waiting for is abandoned.
Approvals for those calls are still asked one at a time. MCP calls still reach
their servers one after another. A stdio server's connection can carry several
requests at once, but the agent holds the server for a call's whole round trip:
over ACP the session's MCP runtime stays locked for the call, and the CLI keeps
the called server borrowed until it answers, so a second call waits for it.
Until that changes, side by side only overlaps a program's calls with the rest
of its work. On that path a program
also reads fixed inputs: its clocks stand still at the time the call started,
and `Math.random` is seeded from the call's id. When the session keeps a
portable journal, the start time and every answer the program is given are
recorded with the call, so a rerun of an interrupted `run_script` call reads
the same time and is answered from the record, in the order the first run was
answered, without calling the tools again. A read (`tools.<name>` or `lsp`) is
the exception: a file may have changed since, so it is made again, and the
record goes on answering only while the read still answers the same. The first
request that differs from the record, and every request past it, runs live,
unless the interrupted run had started changing files or running commands: then
the rerun stops there and reports what had been done. `script-runs` carries no such inputs, so a
WebAssembly host chooses them itself.

A host that keeps its own `ScriptReplayJournal` records a change twice. A command
is a change here: `ScriptChange` is a file change or a command, whose text has its
secrets masked, and `ChangeEnding::Exited` and `ChangeEnding::TimedOut` are how
only a command ends.
`change_starting` is called before the change can take effect, and it must return
an error when it could not record it: the change is then refused. `change_ended`
says how it ended and carries the program's answer, in place of `answered`. A
change with no ending is one that may have been made. `interrupted_changes`
returns what a script had started once its call was answered as interrupted, so
that a new call with the same script is stopped instead of making those changes
again. The portable journal writes these records in a version band of their own;
see [the session host](session-host.md).

A model resumed after the process died reruns the script as a new call. If the
provider gives that call an id the turn has already used, the harness renames
it, so the two are never confused. In a session with a journal, the first call
with the same script counts as that rerun: it reads the interrupted run's start
time, however much later it runs, draws that run's `Math.random` values, and
each MCP call it makes carries the idempotency key the interrupted run's call
carried. A key names every call the program asked for up to its own, by tool
and arguments, so the keys match only while the rerun asks for the same calls
in the same order. From the first call that differs, every key is new, and a
server never sees one key for two different actions. Two kinds of retry get new
keys, and the server may apply them twice: a rerun whose script text changed,
and a direct call that repeats one the script made.

That rerun happens only when the interrupted script had not started changing
files or running commands. When it had, the first call with the same script does
not run: it answers with the files the script changed and the commands it ran, or
may have.

A program may print with `console.log`, `console.info`, `console.debug`,
`console.warn` and `console.error`. The sandbox component sends each line to its
host as it is printed (`write-console` in `trogonstack:trogonai-script@0.3.0`),
so a program stopped for its fuel or its deadline still reports what it printed.
`script-runs` returns that text with the step that ends a run, in
`script-finished` and `script-stopped`. The host and the guest each keep at most
4 KiB of it, in whole lines, ending with `[console output truncated]` when a
program printed more. The model reads it under a `[console]` header after the
result or the error. When the result, the console, the list of changed files and
commands and the line of calls together exceed the turn's output ceiling, the
result is cut first, with a line saying how many of its bytes are shown, and the
console after it. The list of changed files is never cut to make room; one too
long for the ceiling by itself says how many changes it leaves out.

## Language servers

The `core` world, and so `embed`, imports `language-sessions`
([language-sessions.wit](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/wit/language-sessions.wit)): language servers
for the agent's workspace, in the model's terms (paths and one-based character
columns, with the `trogonstack:trogonai-lsp` types). The guest names only workspace
roots; the host decides which servers run there, so a guest never chooses a
command. With a session open, the agent gets step-end diagnostics after edits,
the read-only `lsp` tool, and `lsp.*` in code mode. A host without language
servers still links the interface and answers `available()` with `false` and
every `open` with `none`. An editor embedding the agent can answer from the
servers it already runs.

The Wasmtime host installs an opener with `HostState::with_language_sessions`,
admitting only roots inside the workspace it is given. The runner loads the
language-server component with `--lsp-component <component>` in `--native`
mode and opens the person's own servers and the workspace's that they approved
(`trogonai-agent lsp approve`), as the native CLI does.

## Shared tool-role code

The native Rust host can retain an application-owned `Arc<CompiledToolRoles>`
and create separate `NativeToolRoles` views for sessions with different admitted
workspaces. Compile the fixed set once, then admit each view:

```rust
use std::sync::Arc;
use trogonai_harness_wasmtime_host::{CompiledToolRoles, NativeToolRoles};

let code = Arc::new(CompiledToolRoles::load(&component_paths).await?);
let first = NativeToolRoles::from_compiled_admitted(
    code.clone(), Some(first_workspace), None, None, None, None,
)?;
let second = NativeToolRoles::from_compiled_admitted(
    code.clone(), Some(second_workspace), None, None, None, None,
)?;
```

The compiled set retains no workspace, service grants or runtime stores. Each
view validates its required workspace, process, network, PTY and desktop
admissions. Calls retain the existing describe-and-call path with fresh stores,
and `with_budget` changes only that view's `ResourceBudget`. Dropping one view or
the original code handle leaves other views usable. The last shared owner drops
the set's compiled-code handles.

A view reaches its admitted workspace through this machine's filesystem unless
the embedding serves its own: `NativeToolRoles::with_host_files` hands the view
a `DirectoryTree` and a `FileSystem` over the same files (for example
`Host::shared_directories` and the `Host`'s own file system). Every component
read, listing, search, and staged change then goes through those alone, and the
workspace is an absolute path in that tree, not resolved through the local
filesystem.

This is a fixed code set without automatic cache eviction. Existing `load`,
`load_with_process` and `load_admitted` remain convenience APIs that create their
own code set and check admission before running each component's description.

Production native startup can opt into the same code set with
`native_host_state_with_compiled_tools(options, code.clone()).await?`. Each call
captures its current working directory, selected profile and process context,
and constructs a fresh view using that call's workspace, process, network, PTY
and desktop admission options. It reuses compiled code without reopening its
artifact paths or describing it again, while retaining native tool-name
collision checks. Supplying nonempty `options.tool_components` together with
compiled code is rejected before profile or store initialization. The existing
`native_host_state(options)` API continues to load its own component paths.

`NativeBootstrapOptions::tool_role_budget` selects the `ResourceBudget` for each
fresh tool-role invocation store created by either bootstrap API. It defaults
to `ResourceBudget::default()`. Hosts sharing compiled code can select different
budgets while supplying their own independent admissions. The budget covers
linear memories, tables and instance counts within each invocation store;
shared compiled-code retention and process-wide budgets remain application-owned.

## Host residency policy

The Rust reference host exposes `residency::ResidencyOwner<A, P>` for embedders
that own a live runtime and its compiled code. `A: ResidencyAdapter` supplies
the real durable suspend, compile and restore operations. The policy only
recommends a sleep depth; it cannot bypass lifecycle admission, fencing or
fresh-authority requirements. The volatile SDK does not acquire durable
suspension support by using this owner.

`ResidencyOwner::new(adapter, compiled_code, live)` uses the zero-sized
`KeepResident` policy. A host can install its own typed decision inputs:

```rust
use trogonai_harness_wasmtime_host::residency::{
    ResidencyDecision, ResidencyPolicy, SleepDepth,
};

struct RequestedSleep;

impl ResidencyPolicy for RequestedSleep {
    type Context = Option<SleepDepth>;

    fn decide(&self, request: &Self::Context) -> ResidencyDecision {
        match request {
            None => ResidencyDecision::KeepResident,
            Some(depth) => ResidencyDecision::Suspend(*depth),
        }
    }
}
```

Call `owner.with_policy(RequestedSleep)` to replace the policy while preserving
the owner's current resources and suspension receipt. The returned owner has
the new concrete policy type. Its caller can request light sleep with
`owner.consider_sleep(&Some(SleepDepth::Light)).await`, then explicitly call
`owner.wake().await` after a result arrives. `KeepResident` leaves a sleeping
owner asleep; replacing policy does not implicitly wake or suspend work.

Light sleep drops live Store/session resources only after successful suspension
and retains compiled code. Deep sleep also drops this owner's code handles.
Shared clones elsewhere can keep that code allocated. An already sleeping
owner can deepen light sleep without suspending the work again. Failed or
cancelled code compilation retains deep sleep. Once compilation succeeds, its
code is retained in light sleep even if reopening fails or is cancelled. The
durable suspension receipt remains until restoration succeeds.

Policy and adapter calls use concrete generic types and native futures, with
no required virtual dispatch or boxed future at this seam. Actual suspension,
compilation and restoration still cost resources. `policy_mut` supports runtime
tuning of one policy type. Hosts selecting different policy implementations at
runtime can implement `ResidencyPolicy` for an enum and match its variants;
that adds the explicit branch rather than requiring a trait object.

The owner retains borrowed resources while an adapter call is pending. It does
not roll back backend effects: adapters must make refusal, cancellation and
retries safe for their actual durable lifecycle, including work already applied
before cancellation. No automatic scheduler or default wait-time thresholds
are installed. The host supplies both policy inputs and invocation timing.

## Events and replay

`SessionEvent` in `trogonai-harness-output` contains observations only. The pure `trogonai-harness-agent`
projection discards UI commands and uses original stream data for text,
reasoning, phases, and token counts. ACP progress encoding consumes these same
observations. The ACP golden transcript checks that its wire bytes stay stable.

Every envelope carries protocol version `1`, a per-session sequence beginning
at `1`, a session ID, and a turn ID. The observation variants cover text,
reasoning, tools, permissions, usage, phase, compaction, completion, and errors.
An event's sequence identifies its position, not a timestamp.

`events(after-seq)` replays events strictly after the cursor, then follows the
active turn until it ends. A cursor beyond the retained tail is rejected. Save
the last processed sequence, drop a disconnected stream, and resubscribe with
that cursor. A subscription opened while the session is idle closes after its
retained suffix; open another subscription for a later turn.

`EventJournal::to_jsonl` and `from_jsonl` provide the Rust log representation.
Import validates protocol version, session ownership, and contiguous sequence
numbers. WIT and JSONL carry the same observation data.

Redaction belongs to the consumer. Emitters preserve the original tool
arguments, results, reasoning, and text. A host must redact before showing,
logging, exporting, or persisting data for a less privileged audience. HTTP
recording has its own [scrubbing workflow](/how-to/harness/capture-http).

## Bounds and failure

The component retains at most 65,536 events and 16 MiB of serialized observation
payload per session. Reaching either bound closes admission and cancels the
session; subsequent event subscriptions return `retention-limit`. Event loss is
never reported as a successful contiguous replay. At most 32 stream producers
may exist per session.

Dropping a reader while its producer waits at an active event tail releases the
subscription on the next observation or turn completion. The Preview 3 guest
writer API currently has no independent reader-closed notification. Dropping
the session or exhausting its journal aborts all producers immediately.

Command IDs are at most 256 bytes. The runtime retains at most 4,096 command
receipts without eviction. Exhaustion closes admission and cancels work so an
old retry cannot accidentally execute again after its receipt disappears.
Cancellation and resource cleanup do not wait for the session runtime lock.
Ordinary `cancel` is cooperative: it signals the ACP turn and releases pending
permission waits, but does not abort an in-flight WASI HTTP request. The host
must bound its HTTP operations. Dropping the session resource aborts its prompt
task and releases a pending HTTP call when immediate teardown is required.

## Host and dependency stability

| Surface | Intended dependency and stability |
| --- | --- |
| `core` and `terminal` WIT worlds | Existing versioned lifecycle ABI |
| `embed` WIT world | Additive typed ABI; breaking changes require package versioning |
| `trogonai-harness-output::session_event` | Versioned event data; Rust API may evolve with the workspace |
| `trogonai-harness-acp::embedding` | Shared internal runtime adapter, not a stable native facade |
| `trogonai-harness-wasmtime-host` | Reference Rust host and integration proof |

The [direct Rust SDK](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-sdk/README.md) provides an experimental
native facade with a bounded local profile. Its local path dependencies and Rust
APIs do not establish a stable SDK release. WIT remains the versioned component
boundary. See also [architecture](/architecture/harness).

The requested non-Rust host example awaits upstream binding support. As checked
on 2026-10-16, Python's component adapter leaves
[future and stream value conversion unimplemented](https://github.com/bytecodealliance/wasmtime-py/blob/280ce73b0e89c9522e75168553d4050a681d08c3/wasmtime/component/_types.py#L1096)
and [calls component functions synchronously](https://github.com/bytecodealliance/wasmtime-py/blob/280ce73b0e89c9522e75168553d4050a681d08c3/wasmtime/component/_func.py#L43).
The C adapter likewise leaves
[future and stream conversion unimplemented](https://github.com/bytecodealliance/wasmtime/blob/3c4c9651687c4c9abd1ad6333a1b0416c0ac76fc/crates/c-api/src/component/val.rs#L365).
Track [Python component async support](https://github.com/bytecodealliance/wasmtime-py/issues/333)
and [C Preview 3 support](https://github.com/bytecodealliance/wasmtime/issues/13705).
Async host calls alone do not prove typed stream support. The JS/jco/browser
exclusion remains in force. Revisit the example when a supported non-Rust
binding can instantiate this world and consume its typed stream; the Rust proof
does not close that item.
