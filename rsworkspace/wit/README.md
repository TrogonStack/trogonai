# WIT contracts

This directory is **contracts only**. Worlds here define ABIs. They do not add
Wasmtime registries, Rust adapters, or `.wasm` implementations. The native
host loads the `workspace-read-tool`, `workspace-mutation-tool`, `search-tool`, `process-tool`, `pty-tool`, `http-tool`, and `desktop-tool` roles through
`--tool-component`; see
`docs/reference/component-delivery.md`.

## Packages

| Package | Version | Owns | Worlds |
| --- | --- | --- | --- |
| `trogonstack:trogonai` | `0.1.0` | Lifecycle, hosted turns and typed session ABIs | `core`, `terminal`, `embed`, `skills-embed`, `durable-embed`, `durable-bound-embed`, `hosted-acp`, `artifact-services`, `oauth-storage`, `builtin-definitions` |
| `trogonstack:trogonai-tool` | `0.2.0` | Tool export plus host-admitted workspace/process/PTY/desktop imports | `pure-tool`, `workspace-read-tool`, `workspace-mutation-tool`, `search-tool`, `process-tool`, `pty-tool`, `http-tool`, `desktop-tool` |
| `trogonstack:trogonai-provider` | `0.1.0` | Model turn stream | `stream-provider`, `http-provider` |
| `trogonstack:trogonai-hook` | `0.3.0` | Eight agent-lifecycle events plus a pane-bound multiplexer channel | `pure-hook`, `status-hook`, `http-hook` |
| `trogonstack:trogonai-model-call` | `0.1.0` | Per-model-call policy: the outline of each request and the counts of each answered call, answered with keep, abort or one bounded appended text. Custom because a model call and its request are trogonai product semantics; it imports only its own types | `model-call-plugin` |
| `trogonstack:trogonai-script` | `0.3.0` | The code-mode JavaScript engine: runs one program, reaching its host only for tool calls, catalogue lookups and console lines. Custom because a sandboxed program whose every call the agent admits is trogonai product semantics | `script-sandbox` |
| `trogonstack:trogonai-mcp` | `0.2.0` | In-process MCP server catalog/call | `mcp-server`, `mcp-server-next` |
| `trogonstack:trogonai-lsp` | `0.1.0` | Language services: diagnostics for changed files and navigation (definition, references, hover, symbols), in paths and character columns rather than LSP URIs and offsets. Custom because WASI has no process package and language-server sessions are trogonai product semantics | `language-server` |
| `trogonstack:trogonai-contract` | `0.1.0` | Task-contract judgement: digests the files a contract protects and runs its acceptance checks, reporting a met, unmet or tampered verdict. Custom because a contract and its verdict are trogonai product semantics; it imports exactly what `language-server` does. Also approval of a contract the model proposed, by a pure policy that imports nothing but the package's types | `contract-checker`, `contract-approver` |
| `trogonstack:trogonai-telemetry` | `0.1.0` | Telemetry export: the agent's finished-operation records (turns, model requests, tool calls, each with its W3C span position and none of what a person typed) handed to an exporter that ships them. Custom because WASI has no exporter interface, and `wasi:otel` has the guest emit telemetry for the host to export, the opposite direction; the world imports only WASI clocks, random and HTTP. Also the `sink` interface `core` and `terminal` import, through which an agent running as a component hands the same records to its host | `otlp-exporter` |
| `trogonstack:sandbox-wasmcloud` | `0.1.0` | The wasmCloud sandbox runner: the `capture` interface through which a stdio component hands a composed `wasi:cli/run` guest's captured output to the runner. Custom because WASI has no interface for reading another component's stdout and stderr | `stdio-capture`, `runner` |

`trogonstack:trogonai@0.1.0` stays the shipped `core` / `terminal` ABI. Guests import
stores and tools; `trogonai-harness-wasmtime-host` fills those slots. Native Rust is the
adapter, not a second product.

The additive `embed` world includes `core` and exports the `agent` interface in
`embed.wit`. Its session resource drives the same ACP runtime through typed
commands, retained receipts, and replayable observation streams. It is a new
Rust product surface. Existing `core` and
`terminal` imports and exports are unchanged. See the
[embedding contract](../docs/reference/embedding.md) and
[host verification guide](../docs/how-to/embed-session.md).

`embed` introduces no dependency package. The WASI packages and digests already
in `wkg.lock` apply unchanged.

`skills-embed` includes `embed` and adds the `host-skills` import. The host
supplies an immutable catalog and checks the current `SkillService` grant on
each read. A resource name is relative to a listed skill. Offsets are byte
positions at UTF-8 boundaries. Other embedding worlds keep their existing
imports.

`hosted-acp` runs one ACP turn over standard input and output. Its
`hosted-model` import accepts headers and a request body. The host owns the
destination, credential and approval for each POST. The `hosted-hooks`
import offers the lifecycle events of the isolated hook the launcher
selected. Without a hook the guest receives an empty event list.

### Hosted history policies

The [hosted policy worlds](hosted-policy.wit) define the decisions a launcher can delegate.
The `hosted-policy` import lets the launcher reduce the history budget or
stop an opening overflow retry. The optional `hosted-policy-plugin` world
exports those decisions and has no imports. It receives numeric limits,
message counts and HTTP status codes. The separate `hosted-context-policy-plugin`
world selects whole exchanges, supplies bounded summaries and can narrow the
opening retry. The launcher controls text excerpts via `hosted-policy-config`.
See the
[hosted launcher](../../docs/reference/harness/hosted-wasm.md).

First-party packages live under `wit/deps/trogonstack-trogonai-*-0.1.0/` so they
version independently of the embed package. Bump a package's `0.1.0` when that
package's world import, export, or type is breaking. Additive host-only flags
do not bump WIT. Do not couple these versions to each other or to
`trogonstack:trogonai`.

## Rules

- **Independent plugs, never a bundle.** Each store is its own host slot.
  Mixing memory sessions with native oauth and denied history is normal.
- **Default-deny.** Missing capability ⇒ `unavailable` / `denied`. Host HTTP
  policy (`DeniedHttp`, allowlists) stays on the implementation; importing
  `wasi:http/client@0.3.0` is the wire, not a permit.
- **No POSIX in guests.** No `wasi:filesystem`, no preopens, no guest
  `std::fs`. Workspace confinement is product policy; tools receive host-opened
  file handles and staged commits.
- **WASI first.** Clocks, random, stdio/environment/terminal streams, and
  outbound HTTP come from the vendored Preview 3 packages in `wit/deps/`. Do
  not invent `trogonai-http-client`, trogonai clocks, trogonai entropy, trogonai stdio, or an trogonai
  sockets clone.
- **Custom imports only for trogonai product semantics.** Each custom import states
  why WASI does not cover it (workspace handles, credential lease, PTY,
  process spawn, hook events, MCP catalog, provider turn stream).
- **Records first, opaque bytes last.** Types live in `types.wit`; operations
  `use` them. JSON / `list<u8>` is only for per-implementation payloads (a
  tool's argument document, MCP `arguments-json` / schema JSON, opaque
  `provider-state`). Do not encode known structure as `messages-json`.
- **Do not grow `core` / `terminal` until they contain every tool.** Extra
  roles belong in the packages above. The `terminal` world imports
  `script-runs` for parity with `core`: the terminal runs code-mode programs
  the same way, not a new role.

CI: `mise run wit-check` encodes the root package and every first-party package
with Component Model async enabled, requires each world, and fails if a guest
world imports `wasi:filesystem`. `mise run components` fails if `trogonai-core.wasm`
or `trogonai-term.wasm` or `trogonai-embed.wasm` imports `wasi:filesystem`.

## How you customize storage

| Role | Direction | How you change it |
| --- | --- | --- |
| `core` / `terminal` | export lifecycle, import stores | Do not fork these to change storage |
| Store interfaces in `stores.wit` | imported by those worlds | Implement the matching Rust trait and install the slot |

There is no `session-store-provider` world. A NATS backend is another
`SessionBackend` on `HostStores`. Guests keep importing `session-store`.

```bash
cargo run -p trogonai-harness-wasmtime-host -- core target/components/trogonai-core.wasm --native \
  --session-store memory
```

`--session-store` / `--oauth-store` / `--config-store` / `--prompt-history` /
`--result-store` each take `native`, `memory`, or `none`.

`session-store`: `load` / `commit` (CAS) / `list-sessions` / `remove`. Bytes
are native `DurableSessionState`; revision is a content stamp (SHA-256 on the
native adapter).

## How you change the agent definition

`definitions.wit` lets the host serve the guest's agent definition one named
part at a time: the system prompt sections (`identity`, `workspace`,
`source-routing`, `interaction`, `safety`, `tools-and-verification`),
`turn-guidance`, and `finish-review`, which a headless `ask` run's final
answer is sent back with after a long turn that changed files (empty turns the
review off). The guest asks for every part once when it starts; a part
the host does not serve is left out, and any error stops startup. A host that
installs no source runs the guest with no system prompt, as before this
import existed; `BuiltinDefinitions` serves the agent's shipped definition.
The guest never learns where a part came from, so a host can serve
parts from its own binary, a file, or the network behind the same import.

The native runner serves Markdown files, one per part, from a directory:

```bash
cargo run -p trogonai-harness-wasmtime-host -- core target/components/trogonai-core.wasm --native \
  --definitions ./agent    # reads ./agent/safety.md, ./agent/turn-guidance.md, ...
```

A part with no file keeps its shipped text and an empty file drops it.
Embedders install any other source with `HostState::with_definitions`.

The native agent (`ask`, `acp`, and the TUI) reads the same layout from
`TROGONAI_AGENT_DEFINITIONS=./agent`. It reads the directory once at
startup and refuses to start when the directory is missing or a part cannot
be read.

The native agent also reads two optional layers that replace parts for some
models only ([ADR#0103](../../docs/adr/0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md)):
`families/<family>/<part>.md`, where the family is `anthropic`, `openai`,
`gemini`, `grok`, `zai` or `unknown`, and `models/<model id>/<part>.md`,
where a model id with slashes is a nested path. A model's own parts win over
its family's, and its family's over the directory's own. Each turn runs under
the parts for the model it is sent to. An empty
`models/<model id>/finish-review.md` turns the finish review off for that
model alone, which suits a strong model: on two of them it rarely fired and
almost never led to an edit (see `experiments/harness-benchmarks/lean-prompt`).

The definition can also travel inside the component instead of coming from
the host. `trogonai-definitions-builtin.wasm` exports `definitions` and serves
the shipped text, and `mise run harness:components` composes it into the core
as `trogonai-core-builtin.wasm`, which imports no `definitions` at all and so
runs the shipped prompt on any host. To ship a different prompt, build a
component that exports `definitions` (world `builtin-definitions`) and plug
it in the same way:

```bash
wac plug target/components/trogonai-core.wasm --plug my-definitions.wasm -o my-agent.wasm
```

## Host-enforced limits

Documented on the WIT types and enforced by native code today:

| Surface | Limit |
| --- | --- |
| Host tools | 64 entries; 64 KiB schema and 64 KiB description each |
| Hooks | 128-byte handler names; 4 KiB block reasons; 64 KiB continuation context; 1 MiB rewritten argument JSON |
| MCP | 1 MiB discovery frames; 4 MiB feature frames; 8 MiB tool-result frames; 5 MiB encoded images; completion ≤ 100 values / 64 KiB total / 4 KiB each |
| Model-call plugin | 8 excerpts of 2 KiB each; 4 KiB appended text; 512-byte notice; 8 MiB component; 16 MiB memory and 50 million fuel per invocation |

## Capability profiles (`trogonai-tool`)

| World | Extra imports | Why not WASI |
| --- | --- | --- |
| `pure-tool` | `invocation-context` | Computation without workspace, network or process access |
| `workspace-read-tool` | `workspace-files` | Host admits paths and lends handles; `wasi:filesystem` preopens a POSIX tree |
| `workspace-mutation-tool` | `workspace-files` | Staged writes, host authorization, then commit; active |
| `search-tool` | `workspace-search` | Path globs, text matches and candidate paths under host-admitted roots, with grep output mode, context lines, and offset (`grep-options`) and a window, counts, and incomplete flag on the page; WASI 0.3 has no search package |
| `process-tool` | `process` | WASI 0.3 has no spawn package; `wasi:cli/run` is the guest's own entry; `write-input` accepts only the input the core approved for the call; active |
| `pty-tool` | `execution-values`, `pty` | No PTY package; `wasi:cli/terminal-*` is guest stdio; active |
| `http-tool` | `wasi:clocks`, `wasi:random`, `wasi:http/client@0.3.0` | Standard WASI; the host grants hosts and schemes and caps body size and wall time; active |
| `desktop-tool` | `url-opener` | No desktop-open package; same product rule as embed `url-opener`; active as `open_file` |

Do not import `wasi:sockets` on PTY or MCP worlds. Transport and process
ownership stay in the host.

## Native-to-component mapping

Tools by the world that serves or would serve them. The rows marked active
with "component only" have no native implementation any more; the rest are
constant tools from `trogonai-harness-tools` `builtin_tools` or runtime-injected
tools that are still native.

| Tool | World |
| --- | --- |
| `read_file`, `list_files` | `workspace-read-tool` (active, component only) |
| `file_info`, `read_tool_result` | `workspace-read-tool` |
| `glob_files`, `grep_files`, `candidate_files` | `search-tool` (active, component only) |
| `semantic_search` | `search-tool` (proposed; the host refuses `semantic`) |
| `write_file`, `edit_file`, `create_folder`, `delete_file`, `rename_file`, `copy_file` | `workspace-mutation-tool` (active, component only) |
| `memory` | `workspace-mutation-tool` |
| `skill` | `skills-embed` reads host-supplied skills through `host-skills` |
| `open_file` | `desktop-tool` (active) |
| `--allow-workspace-files` `read_file` / `write_file` / `edit_file` (wasmtime `--native`) | `workspace-read-tool` / `workspace-mutation-tool` (active; the host serves no file tool of its own) |
| `bash` / shell (runtime, needs process) | `process-tool` (active as `workspace_execute`) |
| `terminal` (runtime, needs PTY) | `pty-tool` (active as `terminal_run`, the bounded one-shot subset; durable multi-call sessions are not served) |
| `web_search`, `web_fetch` (runtime, needs HTTP) | `http-tool` |
| MCP-backed dynamic tools | `trogonai-mcp` `mcp-server-next` plus host catalog, not legacy `mcp-server` and not `host-tools` fallback |

A mutation-component write into a missing directory creates exactly the
directories the staged change was approved with, from the deepest one that
existed at approval, and then writes the file in the directory it created. Any
other directory, or a replacement of the one it created, is refused; there is no
native mutation committer to fall back to.

A component that declares the `create-directory` file mutation is not staged:
a new directory has no content to preview, so its call is approved as a path
and runs directly. The host then admits a directory creation of exactly that
path, with its missing parents, and nothing else. A component that declares no
directory creation may still only create the parents of its approved path, so a
write cannot turn its target into a directory.

A component that declares the `remove` file mutation is approved as a path the
same way. The host admits a removal of exactly that path, held to the revision
the component looked at, and nothing else; no other component may remove
anything.

A component that declares the `rename` or `copy` file mutation names two paths,
so its call is approved as a whole. The host admits that one move or copy from
the approved source to the approved destination, in that order, and the
destination's missing parents, and nothing else; no other component may move
or copy anything.

Providers (`StreamProvider` in `trogonai-harness-contracts`): `stream-provider` when the
route needs no extra I/O; `http-provider` for HTTP routes, importing
`wasi:http/client@0.3.0` and `credential-lease` (host-managed secrets, not a
second HTTP WIT). The provider loader admits `stream-provider` only.

Hooks (`PreToolUse`, `Stop`, `PostTurnEnd`, `AttentionRequired`, `TurnStart`,
`SessionStart`, `SessionEnd`, `PrepareRequest`): `pure-hook`, `status-hook`, or
`http-hook`.
Unused event methods are still on the export so one world covers every event;
a later loader chooses which to invoke. The hook loader admits `pure-hook` and
`status-hook`. `status-hook` imports only `multiplexer`, a channel the host
binds to the terminal multiplexer pane the agent runs in (Herdr's
`HERDR_SOCKET_PATH` and `HERDR_PANE_ID`); the guest owns the request format and
never sees a path or a socket. The interactive CLI hosts a `status-hook`
component natively, selected by `TROGONAI_AGENT_HOOK_COMPONENT`.

`trogonai-hook` moved to `0.2.0` when `TurnStart`, `SessionStart`, and `SessionEnd`
joined the `hook` export: a guest built against `0.1.0` lacks those exports, so
the host refuses it rather than calling a function it does not have.
It moved to `0.3.0` when `PrepareRequest` joined: once per turn, after
`TurnStart` and before the first model request, a handler sees the model, the
system prompt and the turn guidance and may replace either text. Handlers run
in order, each seeing what the ones before it replaced. One that fails, traps,
times out, or returns a piece over 1 MiB is skipped and the turn keeps the
instructions it had. A replaced system prompt is part of the provider's cached
prefix, so return the same text each turn and put per-turn changes in the turn
guidance.

Model-call plugins (`trogonai-model-call`, world `model-call-plugin`) run around
each model call of a turn, retries included, apart from the eight lifecycle
hook events. The loader refuses any import but the package's own types and
runs every invocation in a fresh instance. The guest sees the call index and
the outline of the request; text excerpts are shown only when a Rust host
grants them. The host builds every message: the guest may keep the request,
stop it, or append one user message, and a failed or invalid decision stops
the call. `trogonai-agent acp` and `trogonai-agent ask` load one when their
launcher sets `TROGONAI_AGENT_MODEL_CALL_COMPONENT` to an absolute path, and
refuse to start when that selection does not load. Child turns get a separate hook
that sees only the child's request outline.

### Host policies and SDK grants

The [Rust SDK service grants](../crates/harness/trogonai-harness-sdk/README.md#grant-a-service-to-a-session)
apply to individual sessions. Loading a policy component does not grant
write access or permission to run tools.

The `core`, `terminal` and embedding worlds import `host-lifecycle-hooks`,
`host-model-call` and `host-contracts`. Rebuild hosts and guests together.
The host links the interfaces even when it selects no components. In that
case the guest sees no handlers, model policy or active contract.

Use `HostState::with_lifecycle_hooks` to register components in execution order.
Use `with_model_call_component` for an outline-only plugin. The host rejects
requests that include excerpts. To enforce a contract, install a checker,
select an optional approver and call `bind_host_contract` before running the
guest. The host pins the canonical workspace and protected file baseline.
A guest cannot add a command, change the baseline or reset the attempt budget.
The single-turn `hosted-acp` world keeps its separate, narrower imports.

### MCP

The legacy `mcp-server` exports lifecycle, capability discovery, tools,
resources/templates, prompts, and completion, and imports `host-callbacks`
(progress, elicitation, and client-notification).
The admitted loader is `mcp-server-next` (import `server-callbacks`, export
`server-next`). External stdio/HTTP/SSE, OAuth, restart, authority epochs,
trust policy, and JSON-RPC framing stay native.

## Out of scope on every ABI here

JS / jco / browser hosts are cancelled.

- Dynamic `.wasm` plugin directory scanning or a host-tools registry of arbitrary guests
- `http-provider` credential and egress, `http-hook`, and legacy `mcp-server`
  (`host-callbacks` and the `mcp` export). Those worlds stay in WIT. Role
  loaders refuse them, with no stub or native fallback. Admitted adapters are
  `stream-provider`, `pure-hook`, `status-hook`, and `mcp-server-next`. `workspace-read-tool`,
  `workspace-mutation-tool`, `search-tool`, `process-tool`, `pty-tool`,
  `http-tool`, and `desktop-tool` are the active tool roles
- In-tree NATS WIT
- Adding `wasi:clocks/timezone`, `wasi:cli/exit`, or `wasi:http/handler` to
  `core` / `terminal`
- WASI key-value / blob / config proposals; `wasi:cli/run`; `wasi:sockets`
  for MCP/PTY
- Filesystem / keychain / real home paths inside guests
- Process identity, job control, `HostLauncher`, host upgrade (native only)
