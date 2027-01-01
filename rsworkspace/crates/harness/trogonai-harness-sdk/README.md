# Direct Rust sessions

This experimental facade lets another Rust package call the production trogonai
session runtime. Configure host capabilities and a model provider, open a
session, then drive an identified turn through a local executor.

The native profile keeps its workspace read-only. Its file tools (`read_file`,
`list_files`, `glob_files` and `grep_files`) run as Wasm tool components the
native adapter carries, admitted to the workspace alone; a host factory of your
own serves them with `trogonai_native::register_file_tools`, or serves none.
Building the native adapter needs the components built first
(`mise run components`); a build without them refuses to open a session. Session
state is volatile by
default; an explicitly selected state directory enables persistence and reopen
for completed sessions. This remains an experimental local integration with
macOS consumer verification. Registry publication, a stable API, a supported
SDK release and broader platform compatibility are not established.

## Add local dependencies

For an application directory next to the repository checkout:

```toml
[dependencies]
trogonai = { package = "trogonai-harness-sdk", path = "../trogonai/rsworkspace/crates/harness/trogonai-harness-sdk" }
trogonai-native = { package = "trogonai-harness-sdk-native", path = "../trogonai/rsworkspace/crates/harness/trogonai-harness-sdk-native" }
futures-util = "0.3"
```

The aliases give application code short import names. These are local path
dependencies into the implementation checkout, not registry installation
instructions.

## Run an identified turn

```rust
use std::path::Path;
use std::sync::Arc;

use trogonai::provider::StreamProvider;
use trogonai::{Error, ModelId, Prompt, RequestId, System, TurnOutcome};
use trogonai_native::LocalHost;

async fn inspect(
    workspace: &Path,
    model: ModelId,
    provider: Arc<dyn StreamProvider>,
) -> Result<TurnOutcome, Error> {
    let system = System::builder()
        .host(LocalHost::read_only(workspace)?.profile()?)
        .model(model)
        .provider(provider)
        .build()?;
    let session = system.open().await?;
    let prompt = Prompt::identified(RequestId::new("inspect-1")?, "Read proof.txt");
    session.start(prompt).await?.finish().await
}
```

Supply an absolute workspace path and an application-owned provider. Building
configuration and opening the session do not call that provider. `finish`
drives the admitted turn and drains its observations; it returns the command
receipt, presentation outcome, stop reason, answer text, usage and event cursor.
Inspect the outcome and stop reason as well as the text.

When the model provider fails the turn, `finish` returns
`Error::Provider(ProviderFailure)`, which says how: an HTTP error, an error the
provider reported, an answer that stopped partway, or retries that kept failing.
The session still works, so the application can prompt it again under a new
request identity. Repeating the failed identity returns the same error without
calling the provider. The provider's own message is not included.
`Error::Runtime` means the session or its host failed instead.

For live observations, retain the run and poll it with
`futures_util::StreamExt::next` before calling `finish`. Polling drives the
production turn. The handles use a local executor and do not promise `Send`
or compatibility with `tokio::spawn`.

## Keep and reopen a completed session

Use `LocalHost::durable_read_only(workspace, state_root)` to select persistence.
Pass absolute paths to an existing workspace and an application-owned session
state directory. Tool access to the workspace stays read-only; session storage
writes to the selected state directory.

```rust
use std::path::Path;
use std::sync::Arc;

use trogonai::provider::StreamProvider;
use trogonai::{Error, ModelId, Session, SessionId, System};
use trogonai_native::LocalHost;

fn durable_system(
    workspace: &Path,
    state_root: &Path,
    model: ModelId,
    provider: Arc<dyn StreamProvider>,
) -> Result<System, Error> {
    System::builder()
        .host(LocalHost::durable_read_only(workspace, state_root)?.profile()?)
        .model(model)
        .provider(provider)
        .build()
}

async fn reopen_completed(
    system: &System,
    saved_id: &SessionId,
) -> Result<Session, Error> {
    system.reopen(saved_id).await
}
```

Call `system.open()` and finish the turn as in the example above. Inspect the
outcome; after a completed turn, retain `session.id().clone()` in application
storage. In a fresh process, configure a new system with the same workspace,
state directory and selected model, then call `reopen_completed` with that ID.
Reopen loads the completed conversation without invoking the provider or
executing its old tool calls. A later identified prompt starts new work using
the retained conversation.

Reopen checks the saved workspace and exact model against the fresh host
selection. Saved preferences must also use default reasoning effort, Fast
disabled and no premium service tier. A workspace mismatch returns
`Error::Reopen(SessionReopenError::WorkspaceMismatch)`; an incompatible model,
nondefault preferences, malformed state or an unfinished recovery checkpoint
returns `Error::Reopen(SessionReopenError::InvalidState)`. A missing ID returns
`NotFound`; unavailable selected storage returns `Unavailable`, both wrapped by
`Error::Reopen`. A volatile profile returns `Error::NotImplemented`.

Completed-session consumer coverage includes successful `read_file`,
`list_files`, `glob_files` and `grep_files` results, a missing-file read error,
an explicitly denied `read_file`, and image reads with admitted model metadata.
Other error shapes and forced mutation-call results are not covered by this
persistence contract. Importing arbitrary native archives or execution states
is outside this SDK profile.

## Accept queued input and drive its host

A completed canonical conversation and its durable work journal have separate
admissions. Create `trogonai_native::LocalJournal` for an existing private journal
directory, then obtain a `JournalCapability` for the saved session ID. The
capability selects storage; it does not grant execution authority.

Inside the application's async context, with a durable `system` and `saved_id`:

```rust
use trogonai::{QueuedInputId, QueuedSessionHost};
use trogonai_native::{JournalLimits, LocalJournal};

let journals = LocalJournal::new(journal_root, JournalLimits::default())?;
let intake = system.intake(&saved_id, journals.for_session(&saved_id).await?).await?;
let accepted = intake.enqueue(QueuedInputId::new("queued-read")?, "Read proof.txt").await?;

let mut host = QueuedSessionHost::new(bounds);
let client = system.register_queued(
    &host, journals.for_session(&saved_id).await?, claims,
).await?;
host.rescan().await?;
let completion = host.drive_next().await?;
host.shutdown().await?;
```

Supply an absolute `journal_root`, finite `SchedulerBounds` and an
application-owned `Rc<dyn QueuedClaimSource>` for `claims`. Its `next_request`
receives the selected `WorkerBinding` and the runtime's actual clock. The host
chooses the worker identity, predecessor, deadline and recovery budget; the
store must confirm that request. Input IDs and scheduling hints supply none of
that authority.

`accepted` acknowledges retained input without invoking a provider or tool.
After a lost reply, retry the same input ID and text; changed text under that ID
is refused. `intake.reconnect()` and `client.reconnect()` inspect retained work.
Registration starts no background service. The application drives its executor,
rescans for durable work and polls `drive_next`; inspect the returned completion's
settlement. Keep the host and finish `shutdown` when stopping. Dropping a client
or cancelling a borrowed `drive_next` wait leaves work owned by the host.

## Continue a fully recorded read

Use `System::register_queued_read_resume` in place of `register_queued` only for
the explicit journal-owned read profile. It admits an existing interrupted
journal whose successful local read results are fully recorded, with no
ambiguous tool intent. The canonical conversation must still provide the
matching completed baseline and selected default preferences.

Activation confirms current worker authority before restoring the original
checkpoint and using its recorded results. Saved anonymous turns require
explicit admission to the current anonymous provider route, model and read-only
policy; saved bound providers retain their credential identity checks. Unknown
or unsupported effects are refused. Ordinary `register_queued` remains the
completed-session path.

## Admit provider image capability

Supply host-admitted `trogonai::provider::ModelMetadata` through
`System::builder().model_metadata(metadata)` before building a system that
should send image pixels to its provider. The metadata must describe image
capability for the exact selected model. The builder rejects a different
`metadata.id`. Without confirmed image capability, provider requests omit the
pixels and retain a textual notice.

Capability metadata does not add filesystem authority or authorize saved
nondefault preferences on reopen. The image consumer verifies both provider
admission and persistence of its completed image conversation; it does not
establish support for every native image or checkpoint representation.

## Answer permission questions

The default profile keeps automatic read-only execution. A host can instead
select a permission mode and explicit rules before opening the session:

```rust
use trogonai::{PermissionAction, PermissionMode, PermissionRule, PermissionRuleSet};

fn configure(workspace: &std::path::Path) -> Result<trogonai::HostProfile, trogonai::Error> {
    trogonai_native::LocalHost::read_only(workspace)?.profile()?
        .with_permission_rules(
            PermissionMode::Ask,
            PermissionRuleSet::new(vec![PermissionRule::new(
                "read_file", "proof.txt", PermissionAction::Ask,
            )]),
        )
}
```

Use workspace-relative patterns for targets inside the admitted workspace. These
host-owned rules replace configured rules for this profile. They do not add
tools or filesystem authority.

Keep polling the run until it yields `SessionEvent::PermissionRequested`.
Obtain the application's decision, then copy the observed question unchanged
into the answer while retaining the run:

```rust
fn answer(
    session: &trogonai::Session,
    envelope: trogonai::EventEnvelope,
    choice: trogonai::PermissionOption,
) -> Result<(), trogonai::Error> {
    if let trogonai::SessionEvent::PermissionRequested {
        request_id, call_id, tool_name, arguments_json,
    } = envelope.event {
        session.respond_permission(
            trogonai::RequestId::new(format!("permission-answer-{}", request_id.get()))?,
            trogonai::PermissionAnswer {
                session_id: envelope.session_id,
                request_id, call_id, tool_name, arguments_json, choice,
            },
        )?;
    }
    Ok(())
}
```

Continue polling or call `finish` after answering. The accepted answer receipt
means the core delivered the decision; the turn's outcome reports execution.
Retrying an identical command returns its retained receipt. Changed input
under that identity is a conflict. Another command cannot answer a settled
question, and answers from another session or with changed question details
are refused.

`session.cancellation_handle()?` returns the core cancellation capability
without taking the runtime's mutable state lock. Calling `cancel()` releases
a live permission wait and prevents a late answer from authorizing the tool.

## Opt-in policy services and capability grants

Default profiles stay read-only and opt out of hooks, model-call plugins, task
contracts, project context providers, and web search. Attach any of these
explicitly on `HostProfile` (or on `trogonai_native::LocalHost` before calling
`profile()`):

- **Lifecycle hooks (`trogonai::hooks`):** Build a `HookRuntime`, register
  handlers, freeze it into a `HookRuntimeView`, and pass it to
  `with_lifecycle_hooks`. Direct SDK turns run `TurnStart`, `PrepareRequest`,
  `PreToolUse`, `Stop`, and `PostTurnEnd`. `PreToolUse` fails closed on handler
  errors and runs before workspace and permission checks, so rewritten
  arguments remain subject to host authority. For a native `status-hook` WASM
  component, load it explicitly via `trogonai_native::LocalHooks` (with
  `None` for no multiplexer grant).
- **Per-model-call policy (`trogonai::model_call`):** Pass an
  `Arc<dyn ModelCallHook>` to `with_model_call_hook` or a bounded
  `ModelCallPlugin` to `with_model_call_plugin`. `ModelCallPlugin::new`
  withholds conversation excerpts unless you opt in with `.with_excerpts()`.
  A `before_call` error or invalid append aborts dispatch to the provider.
  An `after_call` error or invalid notice suppresses only the plugin notice.
  The turn continues. For a native
  `model-call-plugin` WASM component, load it via
  `trogonai_native::LocalModelCall::load_component_file` or
  `load_component_bytes` and wrap it with `LocalModelCall::plugin`.
  Cross-turn adopted-transcript persistence is inactive in SDK sessions because
  the SDK uses `WasmSessionBackend` without a writable native `SessionLog`.
- **Task contracts and checkers (`trogonai::contract`):** Attach a checker via
  `with_contract_checker` or `with_contract_checker_opener` alongside a
  `TaskContract` via `with_task_contract`. Building a `System` with a
  `TaskContract` and no checker fails closed with
  `Error::MissingConfiguration("contract_checker")`; an opener returning `None`
  or a failing baseline check fails closed before calling the provider.
  Canonical `System::reopen` with an active `TaskContract` fails closed with
  `Error::NotImplemented` because `WasmSessionBackend` does not persist or
  restore `TaskContractRecord` across process reopen. For a native
  `contract-checker` WASM component, load it via
  `trogonai_native::LocalContractChecker` (passing no extra environment
  variables by default).
- **Project context (`trogonai::context`):** Pass an
  `Arc<dyn ContextProvider>` to `with_context_provider`. Default profiles keep
  `EmptyContextProvider` and never probe disk instruction files.
- **Host web search (`trogonai::search`):** Pass an
  `Arc<dyn SearchProvider>` to `with_search_provider` to admit `web_search`
  under the profile's permission mode and rules. Default profiles omit
  `web_search` and refuse forced calls.

## Ownership and limits

One session admits one active run. Dropping an active run cancels and releases
its owned future. It does not prove that an already completed external effect
was undone. Reusing an identical request identity returns retained terminal
metadata without another provider call; its answer text is empty in this
initial replay contract. Changing that identity's input is a conflict.

The default native profile registers `read_file`, `list_files`, `glob_files` and
`grep_files` and grants no process, network or secret services. The provider
implementation has whatever authority the application gives it separately. Static outside-path and
symlink reads and forced write/shell calls have public denial tests. Concurrent
filesystem replacement across every tool is not a verified sandbox guarantee.

Observation retention is limited to 65,536 events and 16 MiB of encoded data.
Overflow closes the invocation and surfaces `Error::ObservationLimit`,
including through `finish`. Volatile session state refuses more than 16 MiB
after serialization. The durable native profile limits encoded session state to
512 KiB. These checks are not pre-allocation memory bounds.

Native records containing an unfinished recovery checkpoint remain outside
this SDK profile. Journal-owned recorded-read continuation requires a matching
completed canonical baseline. The encoded-state native writer used by this
facade refuses new image-checkpoint inputs that contain only a saved image
handle without inline images. Detached work, explicit suspension and managed
execution adapters remain outside this profile.

## Grant a service to a session

Start with `LocalHost::read_only(workspace)?.profile()?` or a custom
`HostProfile`. Select each service separately before calling
`System::builder().host(profile)`. The caller owns the service lifetimes.

| Method | Authority |
| --- | --- |
| `with_subagent_backend` | Ask a factory for persistence scoped to the parent session. A refusal leaves the child tool unavailable. |
| `with_mcp_broker` | Search, select and invoke tools through a host broker. The SDK opens no native MCP transports. |
| `with_language_services` | Query the supplied language server with a positive deadline. |
| `with_script_sandbox` | Run programs in the provided engine when a callable tool or broker exists. Each nested call still passes through admission. |
| `with_file_writes` | Request staged mutations from the factory. The native adapter supplies only the workspace-scoped `write_file` component. An unavailable component fails session creation. |
| `with_request_policy` | Control duplicate read folding, tool and prompt order, schema keys, dynamic tool limits, stale context and cache suppression. This grants no execution rights. |

The permission mode and rules still apply to each admitted service.
Use `with_approval_policy` to require revalidation or human escalation
after admission. The policy cannot override a denial.
Giving a profile a language service or a script engine does not enable
workspace writes, shell execution or native server discovery.

## Exercise the external consumer

CI builds the file tool components its sessions load, then runs it:

```sh
mise run github:workflows:ci-harness:sdk-consumer
```

Once those components are built, run the tests alone from `rsworkspace`:

```sh
CARGO_TARGET_DIR=$PWD/target mise exec -- cargo test --locked --manifest-path crates/harness/trogonai-harness-sdk/tests/fixtures/consumer/Cargo.toml --all-features
```

The [standalone package](tests/fixtures/consumer/Cargo.toml) has its own workspace
and imports only the facade, native adapter and ordinary async helpers. Its
offline provider requires a real successful file-tool result. The tests cover
streaming, receipts, exact retries, static scope refusals, dropped runs,
separate turns, provider refusal, observation overflow, permission answers and
completed-session reopen across fresh processes.
