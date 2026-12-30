# Component delivery: versions, grants, build, and compatibility

What ships when trogonai runs as WebAssembly components, what it needs from a host,
and what may change between one build and the next. Everything here is read
from the tree; where a claim is not proved by a gate, it says so.

## Versions

| Piece | Pinned to | Where |
| --- | --- | --- |
| WIT package | `trogonstack:trogonai@0.1.0` | `rsworkspace/wit/*.wit` |
| Guest bindings | `wit-bindgen =0.64.0` | `rsworkspace/crates/harness/trogonai-harness-term`, `rsworkspace/crates/harness/trogonai-harness-core-component` |
| Host runtime | `wasmtime =51.0.2`, `wasmtime-wasi =51.0.2` (p3), `wasmtime-wasi-http =51.0.2` (p3) | `rsworkspace/crates/harness/trogonai-harness-wasmtime-host` |
| Tooling | `wasm-tools 1.261.0`, stable Rust with `wasm32-unknown-unknown` | `.config/mise/config.toml` |
| WASI | Preview 3 (`@0.3.0`) interfaces only: `wasi:cli`, `wasi:clocks`, `wasi:random/random`, `wasi:http/client` | `rsworkspace/wit/worlds.wit` |

Guest bindings, host runtime and component tooling move together. Use the
versions in `rsworkspace/Cargo.toml` for both sides of the component-model
async ABI.

## Profiles (worlds)

| World | Exports | Built artifact | Guest crate |
| --- | --- | --- | --- |
| `core` | `core-lifecycle` (`initialize`, `run`, `shutdown`); headless ACP over WASI stdin/stdout | `rsworkspace/target/components/trogonai-core.wasm` | `trogonai-harness-core-component` |
| `terminal` | `terminal-lifecycle`; the interactive TUI over host-owned terminal operations | `rsworkspace/target/components/trogonai-term.wasm` | `trogonai-harness-term` |
| `embed` | everything in `core` plus the typed `agent` interface (`open`, `reopen`, `session` resource, `events` stream) | `rsworkspace/target/components/trogonai-embed.wasm` | `trogonai-harness-core-component` with feature `embed` |
| [`hosted-acp`](/reference/harness/hosted-wasm) | `core-lifecycle` for one host-controlled turn over ACP v1 or v2 | `rsworkspace/target/components/trogonai-hosted-acp.wasm` | `trogonai-harness-core-component` with only feature `hosted` |
| `skills-embed` | Typed `agent` sessions with a host-supplied skill catalog and grant checks on each read | `rsworkspace/target/components/trogonai-skills-embed.wasm` | `trogonai-harness-core-component` with feature `skills-embed` |
| `workspace-read-tool` | `tool` (`describe`, `call`); reads and lists through host `workspace-read` | `rsworkspace/target/components/trogonai-workspace-read-tool.wasm` (`read_file`), `rsworkspace/target/components/trogonai-list-files-tool.wasm` (`list_files`) | `trogonai-harness-workspace-read-tool`, with feature `list` for the second artifact |
| `workspace-mutation-tool` | `tool` (`describe`, `call`); stages, authorizes, and commits through host `workspace-mutate` | `rsworkspace/target/components/trogonai-write-tool.wasm` (`write_file`), `rsworkspace/target/components/trogonai-edit-tool.wasm` (`edit_file`), `rsworkspace/target/components/trogonai-create-folder-tool.wasm` (`create_folder`), `rsworkspace/target/components/trogonai-delete-tool.wasm` (`delete_file`), `rsworkspace/target/components/trogonai-rename-tool.wasm` (`rename_file`), `rsworkspace/target/components/trogonai-copy-tool.wasm` (`copy_file`) | `trogonai-harness-mutation-tool`, with feature `edit`, `create-folder`, `delete-file`, `rename-file` or `copy-file` for each artifact after the first |
| `search-tool` | `tool` (`describe`, `call`); searches through host `workspace-search` | `rsworkspace/target/components/trogonai-grep-tool.wasm` (`grep_files`), `rsworkspace/target/components/trogonai-glob-tool.wasm` (`glob_files`), `rsworkspace/target/components/trogonai-candidates-tool.wasm` (`candidate_files`) | `trogonai-harness-search-tool`, with `glob` for path globs or `candidates` for candidate paths |
| `process-tool` | `tool` (`describe`, `call`); runs one shell command through host `process` | `rsworkspace/target/components/trogonai-process-tool.wasm` (`workspace_execute`) | `trogonai-harness-process-tool` |
| `check-tool` | `tool` (`describe`, `call`); runs one declared check through host `process`, reading input revisions through `workspace-read` and receipts through `check-receipts` | `rsworkspace/target/components/trogonai-check-tool.wasm` (`run_check`) | `trogonai-harness-check-tool` |
| `desktop-tool` | `tool` (`describe`, `call`); opens one approved URL or path through host `url-opener` | `rsworkspace/target/components/trogonai-desktop-tool.wasm` (`open_file`) | `trogonai-harness-desktop-tool` |
| `pty-tool` | `tool` (`describe`, `call`); runs one shell command on a host-owned pseudo-terminal through host `pty` | `rsworkspace/target/components/trogonai-pty-tool.wasm` (`terminal_run`) | `trogonai-harness-pty-tool` |
| `http-tool` | `tool` (`describe`, `call`); fetches one URL through the host-gated `wasi:http/client` | `rsworkspace/target/components/trogonai-http-tool.wasm` (`web_fetch`) | `trogonai-harness-http-tool` |
| `language-server` (`trogonstack:trogonai-lsp`) | `language-services` (`open`, `session` resource with `changed`, `diagnostics`, `shutdown`); starts configured language servers through host `process` and reads files through host `workspace-read` | `rsworkspace/target/components/trogonai-lsp.wasm` | `trogonai-harness-lsp-component` |
| `contract-checker` (`trogonstack:trogonai-contract`) | `checker` (`take-baseline`, `evaluate`); digests protected files through host `workspace-read` and runs the contract's own checks through host `process` | `rsworkspace/target/components/trogonai-contract-checker.wasm` | `trogonai-harness-contract-checker` |
| `contract-approver` (`trogonstack:trogonai-contract`) | `approver` (`review`); approves or denies a contract the model proposed, from the draft alone, with no host imports | `rsworkspace/target/components/trogonai-contract-approver.wasm` | `trogonai-harness-reference-contract-approver` |
| `otlp-exporter` (`trogonstack:trogonai-telemetry`) | `exporter` (`configure`, `send`, `shutdown`); turns the agent's finished-operation records into spans and cumulative metrics and posts them as OTLP/HTTP protobuf, through a `wasi:http/client` the host grants only `POST` to the configured endpoints' origins | `rsworkspace/target/components/trogonai-otlp-exporter.wasm` | `trogonai-harness-otlp-exporter` |

The terminal guest streams provider conversations, renders history, and supports
cancellation and session resume. Its shared agent driver advertises admitted host
tools, dispatches model tool calls, and presents approval and question workflows.
The native workspace command streams bounded stdout and stderr to the terminal.
The terminal masks complete lines before display and closes the stream on
cancellation. Other hosts can return the final result without sending chunks.
With `--lsp-component`, the terminal offers the `lsp` tool when the host opens
a language session for the workspace. Definition, references and hover accept
one-based lines and character columns from symbol results. The language server
reads the files. The terminal checks diagnostics after successful writes and edits.
With `--native`, the `core`, `terminal` and `headless` runners accept
`--script-sandbox <path.wasm>`. The terminal can offer `run_script` with
a language session even when no MCP broker is available.
The native launcher grants a journal to one resumed session with
`terminal <component> --native --terminal-journal --configuration '{"resume":{"id":"session-7"}}'`.
The session must exist in the native session store. The host selects the journal
under the profile's private `terminal-journals` directory by workspace and session.
With a host-issued `JournalAuthority`, the terminal opens `guest-journal` for
the active session and records saved turns, including interrupted turns.
Before each prompt, it checks the journal against canonical session history.
A mismatch or unfinished journal requires recovery by the host. The terminal
does not resume in-flight tool calls from this journal.
Built-guest acceptance covers file reads, retained write/edit previews,
approval and denial, question answers, cancellation, and stale-preview refusal.
These journeys do not establish terminal child-agent completion or every tool-role
configuration. `core` and `embed` additionally have native-backed child lifecycle
acceptance, including parent continuation and sensitive-call approval outcomes.

`embed` includes `core` and adds artifact/image imports and the typed `agent`
exports; an embedder must supply those imports too. Typed session events carry
`protocol-version`, currently `1`; a consumer that sees another value should stop
rather than guess.

The product guests do not import `wasi:filesystem`, and the host refuses a
component that does, however the import is reached
(`trogonai_harness_wasmtime_host::load_component`). The
`terminal` world imports no `wasi:cli/environment`; `core` does, for the
process environment map its ACP server needs.

`initialize`'s `configuration` bytes are a JSON object. `core` and `embed` read
`defaultModel` and `permissionMode` (`ask`, `auto`, or `yolo`, also spelled `full-access`), which sets the session's
permission mode in place of the one settings and the environment would choose; a value that names no mode is refused as
an invalid configuration. Both also read `permissionRules`, the ordered rules [`embedding`](/reference/harness/embedding) describes: a malformed
entry is refused as an invalid configuration, and `core` reports the refusals [`embedding`](/reference/harness/embedding) lists as the error of the
ACP `initialize` request. `embed` refuses a `credential` field; authentication stays on
the host provider (see [`embedding`](/reference/harness/embedding)). `terminal`
reads the launch document defined by `trogonai_harness_core::launch_document`: `resume`
(`"pick"`, `"last"`, or `{"id": ...}`), `record`, `upgradeRelaunch`,
`additionalDirectories`, `savedDirectoriesSuppressed`, and `model`, the model
this launch starts with ahead of the persisted one (native `--model`). Any
other key, or a value of the wrong shape, is `invalid-configuration` before
the terminal is touched. `trogonai-harness-wasmtime-host --configuration <json>` passes the
bytes through verbatim. The runner's `headless` world drives `embed` for one
prompt, with `ask`'s output contract; see
[headless-output.md](/reference/harness/headless-output#the-same-run-over-webassembly).

The loader accepts `pure-tool` for computation with invocation context and
no workspace, network or process access. Shipped tool roles include
`workspace-read-tool` (guest
`rsworkspace/target/components/trogonai-workspace-read-tool.wasm`), `workspace-mutation-tool` (guests
`rsworkspace/target/components/trogonai-write-tool.wasm` and `rsworkspace/target/components/trogonai-edit-tool.wasm`), and `search-tool` (guests
`rsworkspace/target/components/trogonai-grep-tool.wasm`, `rsworkspace/target/components/trogonai-glob-tool.wasm` and
`rsworkspace/target/components/trogonai-candidates-tool.wasm`), `process-tool` (guest
`rsworkspace/target/components/trogonai-process-tool.wasm`), `pty-tool` (guest
`rsworkspace/target/components/trogonai-pty-tool.wasm`), `http-tool` (guest
`rsworkspace/target/components/trogonai-http-tool.wasm`), and `desktop-tool` (guest
`rsworkspace/target/components/trogonai-desktop-tool.wasm`),
loaded by `trogonai_harness_wasmtime_host::tool_role`. One role component describes exactly
one tool. The search tools share a crate and each has its own artifact. The
loader reads the world a component targets from the imports it declares, links
only that world's imports, and refuses a component that matches no supported
world. The host loads `stream-provider` through `component_roles::provider`,
`mcp-server-next` through `component_roles::mcp` and lifecycle hooks through
`component_roles::hook`. The interactive CLI uses `trogonai-harness-host-native`
for hooks. The legacy `mcp-server` world has no loader. The `core` and
`terminal` guests use separate host imports for the configured MCP client
and workspace context. Neither import grants direct filesystem access.

The Wasmtime runner grants no MCP access by default. The `core`, `terminal`
and `headless` worlds accept `--native --mcp-stdio-config /absolute/grant.json`
once. The host reads up to 64 KiB of JSON. A grant for a local tool server
looks like this.

```json
{
  "name": "local",
  "program": "/opt/tools/bin/local-mcp",
  "args": ["--stdio"],
  "pass_env": ["LOCAL_MCP_TOKEN"]
}
```

Trust the grant file and executable as native code. The launcher runs the
absolute program directly with the host user's permissions. It passes only
the environment variables named in `pass_env`. Missing or empty bindings fail
startup. Omit `args` and `pass_env` for empty lists. Keep credentials out of
the file and arguments.

The launcher owns one stdio connection for the lifetime of the guest.
It initializes the server with MCP 2025-11-25 and requires the tools
capability. It supports tool discovery, selection, argument validation,
calls and tool catalog watches. The host checks the catalog before each
call. A definition change or list-change notification invalidates old
selections. Dropping the call stream requests cancellation. The host
shuts down the server when the guest exits.

Remote transports, interactive input, resources and prompts require an
embedding host with a suitable broker owner. Embedders can create a channel
with `McpBrokerHandle::channel`, install the handle with
`HostState::with_mcp_broker` and run a native task to answer requests.

The `core`, `terminal` and `headless` runners accept
`--provider-component <path.wasm>` with or without `--native`. The selected
`stream-provider` replaces the host's gateway provider. The host grants only
the model named in `--configuration`. Use `model` for the terminal launch document
and `defaultModel` for core and headless sessions. It rejects a missing model
or a component that advertises another model. Without `--native`, the terminal
keeps the conversation in memory while the provider component runs. Exiting
the terminal discards the conversation. This mode grants no filesystem or
network access.

With
`rsworkspace/target/components/trogonai-reference-provider.wasm` and
`{"defaultModel":"reference/offline"}` a headless ACP turn runs with no network
grant and no credential.

The native host serves a tool role to a running guest with
`trogonai-harness-wasmtime-host --native --tool-component <path.wasm>` (repeatable, native
only). Each component is described once at startup and its definition is
listed beside the other host tools exactly as the role declared it.
The agent runtimes apply tool permission targets, risk and approval handling.
The terminal can dispatch admitted host tools, but model-driven role coverage is
specific to each fixture in [component evidence](/reference/harness/component-evidence). Terminal
write/edit acceptance runs through the read, write and edit tool components that
`--allow-workspace-files` serves. Each role call runs in a fresh store under a resource budget, and
the invocation's
cancellation is the role's cancellation. The search tools `grep_files`, `glob_files` and
`candidate_files` are read-only and require path approval. `grep_files` carries `mode`
(`matches`, `files_with_matches`, `count`), `head_limit`, `offset`, and
`context_lines` (capped at 5 per side, read from files up to 200 KiB) and
renders the `[grep]` output text,
plus `regex` and a `cursor` that continues a truncated page. A cursor is bound
to the workspace, query, filters, mode, and context, so it cannot be replayed
with a different shape, and it is refused together with `offset` and in `count`
mode. A page that is cut by a count, a byte limit, or a host ceiling says so,
with the cursor when more can be fetched, and is never reported as complete.
`glob_files` keeps its path-per-line output. The role sees only the one workspace
the host admits: `--allow-workspace-files`, or `--admit-workspace` when the
file tools must stay off. Startup is refused for a name that another component
already provides, including the file tools `--allow-workspace-files` loads, a workspace-reading or searching role with no
admitted workspace, a component that is not a valid tool role, and the flag
without `--native`.

The `read_file` role renders with the shared `read_view` code: it
takes `path` and optional `start_line` and `line_count`, snapshots up to 10 MiB,
answers with the line-numbered excerpt, names and sizes a binary file without
its bytes, and attaches a complete PNG, JPEG, GIF, or WebP read. A path that is
missing or is not a regular file, and arguments the model can correct, are
answered as an error result carrying the structured body. It reaches a path
outside the workspace as described below. The host contract also means:

- A path inside the workspace is named back as it was sent, less `./`
  segments, since the guest never learns its canonical path. An external
  target is named by its canonical path.
- The host refuses a symbolic link in any intermediate component and as the
  final component.
- The text and any attached image must fit the invocation's result limit, so a
  read is clipped inside the excerpt and an image larger than the limit is named
  but not attached.

The `list_files` role renders with the shared `listing` code:
one directory level, entries marked `/` for a directory and `@` for a symbolic
link, the standard ignored names hidden, the first 100 visible entries shown, and
the scan notice when the directory holds more than the 200 entries it reads. A
missing path, a blank path, and a file are each answered in their own words. It
reads through `workspace-read.entries`, which names a directory's children and
their kinds without opening any of them, as `wasi:filesystem`'s
`read-directory` does: a child it cannot read, or one too large to take a
complete snapshot of, is still listed. `workspace-read.directory`, which proves
a revision for every entry, keeps refusing such a parent. It reaches a path outside the
workspace as described below. Inside the workspace, its heading is the path it
was sent relative to the workspace root.

Both `read_file` and `list_files` reach an approved path outside the workspace
(an absolute path, `~/...`, or a `../` escape); the description says
"external access is subject to permission policy". The permission layer
resolves the path, with `list_files` listed beside `read_file` among the tools
that may name one, and judges its rules against the canonical path. With no
rule configured, an external read or listing runs without asking. Before the call reaches the component, the host-tool runtime
holds the canonical path and its identity together (the target held before a
person was asked, when one was) and asks the live gate about exactly that
object. The host then lends the component that one object, for that one call,
under an id of its own, and `workspace-read.target` tells the component the id
and the canonical path to name back. The id reaches only the approved file
(`open` and `stat`) or the approved directory (`entries` and `stat`); a
neighbour, a child, a directory page, staging, and search are refused, and an
object replaced since it was judged is not admitted. A `~` path is named by its
canonical path even when the home directory is inside the workspace.

Each call a tool component answers is recorded in the diagnostic trace under
the `tool_component` scope (`TROGONAI_AGENT_TRACE_SCOPES=tool_component`) as a
`served` event naming the call id, the tool, whether an external target was
lent (`external_target=lent` or `none`, never the path), and whether the call
was answered or failed. A call that policy refused before any component ran
records nothing.

The `write_file` and `edit_file` roles are served only as staged changes, in
`trogonai-agent` and the native host alike. The shared staging service in
`trogonai-harness-tool-roles` (`staged_mutation`) decodes the call, proves the
target, derives the change and its preview with the shared preparation code,
and retains them before permission is asked. The component then runs once,
held to a sealed approval of exactly that change, after the target and its
contents are checked again. A call that was not staged is denied. Arguments
are admitted through the shared decode (`mutation_arguments` in
`trogonai-harness-tooling`), and a change the model can correct, such as an
edit whose `old_string` is not in the file or matches more than once, is
refused in that decode's words. A committed change is reported in one form:
the success line names the anchor-relative path and byte count, an
unchanged file answers `No changes to ...`, and the change is handed to the
session's change tracker. Over ACP the call completes
with the success line as text; neither sends diff content, so a client that
shows the change draws it itself. Size is bounded at 4 MiB of
arguments, and a 16 MiB file before and after the change, refused in the
preparation's words past either. The host contract also means:

- They change files only inside the admitted root. An absolute path outside
  it, `~/...`, and a `../` escape are refused at staging as a policy denial,
  and the description says paths are relative to the workspace root.
  A `..` that stays inside, such as `pkg/../pkg/note.txt`, names the file it
  reaches.
- The host refuses a symbolic link in any intermediate component and as the
  final component.
- An unchanged write is still committed through the component, which checks
  the target again, before it is answered `No changes to ...`.

The `check-tool` role serves `run_check`, which runs a check the person
declared under `checks` in their own settings (a project file cannot declare
one) and reuses an earlier pass while nothing it depends on has changed. A
declaration names an absolute `program`, its `args`, and the
workspace-relative `inputs` its result depends on. The component fingerprints
the declaration, the SHA-256 of the program's bytes (`program-identity`), and
each input's `workspace-read` content revision. A receipt is reused only for
an equal fingerprint, so an edited input, a rebuilt program or changed
arguments run the check again, and the result says whether it was reused. Only
a pass is recorded, and only when the fingerprint and each input's file
identity and modification time read the same after the run as before it, so an
input edited and restored while the check ran yields no receipt. A cancelled
check is answered as cancelled and records nothing. A missing program is
reported as unavailable even when a receipt exists, and a missing input runs
the check but records nothing. The host starts only a command exactly equal to
a declared check, in the workspace root, with no added environment and no
input. `trogonai-agent` keeps receipts in the profile's
`cache/check-receipts`, one directory per workspace, so they outlive the
process. An input left out of a declaration is an input whose edits are not
noticed, which is why checks are the person's own to declare. A dispatcher
such as the `rustup` proxy has the same bytes for every toolchain, so declare
the toolchain's own binary (`rustup which rustfmt`).

The `process-tool` role mirrors the native `workspace_execute` definition
(irreversible, standard approval, command-and-cwd permission target) and runs
`sh -c <command>` in the admitted workspace root. It needs an admitted workspace
and its own opt-in, `--admit-process`. The opt-in is separate from
`--allow-workspace-execute` because that flag advertises the native
`workspace_execute`, and the role takes the same name, so serving both is
refused as a collision. The host runs only the command the core approved for
that call: any other program, arguments, working directory, environment, or
input is denied before a child exists. The child starts in the workspace root
with a cleared environment that keeps only a short allowlist of host variables
(`PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`, `LC_ALL`, `LC_CTYPE`, `TMPDIR`,
`TERM`, `SHELL`), so credentials in the host environment never reach it. The
host caps captured output per stream, wall time, and concurrent children; the
guest reports exit status or terminating signal and says when output was cut.
Cancelling the call, dropping the handle, an interruption, or host shutdown
kills the child and its process group. The native `workspace_execute` takes no
input, so neither does the role (an unknown `input` argument is ignored): its schema is `command` and `timeoutMs`, and
the child's standard input is closed, so a command that reads it sees end of
file. The host still implements `write-input` and `close-input` for the
`process` contract, bound to the one input the core approved for the call
(none for `workspace_execute`): the guest may write exactly those bytes once,
within the input cap, and any other write is denied. The child launches when
input is closed, events are requested, or the guest waits. A role's `Outcome` keeps its error flag, touched paths,
coverage, and read evidence; its `CallError` maps to the host denied,
cancelled, invalid-request, or failed error. Other observations and error
messages are not carried across.

The `desktop-tool` role serves `open_file`: it opens one path or `http`/`https`
URL with the desktop launcher. The built-in `open_file` is path-only, so no
`open_url` tool ships. It needs an admitted workspace and its own opt-in,
`--admit-desktop`, which is never implied by `--allow-open-url`,
`--admit-pty`, `--admit-process`, or any other flag. The host opens only the
exact target the core approved for that call. A URL must be `http` or `https`
with a host; `file:`, `javascript:`, `data:`, and custom schemes are refused
before anything launches. A path is resolved by the host (`~/` against the
home directory, relative against the workspace root), must exist, and reaches
the launcher as an absolute path. At most one launch happens per call, and a
cancelled call launches nothing.

The `pty-tool` role serves `terminal_run`: it runs `sh -c <command>` on a
pseudo-terminal in the admitted workspace root and returns the output, with
terminal line endings normalized, and the exit code or terminating signal. The
input is `command`, optional `input` (written once when the terminal opens,
then the terminal's input is closed), and optional `timeoutMs`. It needs an
admitted workspace and its own opt-in, `--admit-pty`, which is never implied
by `--admit-process`, `--admit-workspace`, or any other flag. The host runs
only the command and input the core approved for that call; any other
program, arguments, directory, environment, bootstrap script, or input is
denied before a child exists, and the guest cannot write after the terminal
opens. The child gets the same cleared, allowlisted environment as the process
role plus `TERM`. The host ends the session and kills its process group when
output passes 8 MiB, when wall time passes 10 minutes (a smaller `timeoutMs`
is honored), when the call is cancelled or interrupted, and when the handle is
dropped; at most 4 sessions run at once. A killed-for-output or killed-for-time
session is reported as an error result that keeps the output captured so far.

The `http-tool` role serves `web_fetch`: a read-only GET of one `http` or
`https` URL, with the page returned as text under a notice that it is
untrusted. It needs no workspace. It needs its own opt-in, `--admit-network`,
and a network grant to admit: `--allow-network` or `--allow-network-to`. The
opt-in is separate from the grant because the grant also reaches the hosted
component's own `wasi:http`; admitting the role does not widen that, and the
grant alone does not give the role the network. The role runs under the same
`NetworkGrant` policy as every other `wasi:http` guest, so it reaches only HTTPS
and only the hosts the grant names. The host enforces this on every request,
whatever the guest asks: methods other than GET and HEAD are refused, a literal
private or loopback address, `localhost`, and a name any of whose resolved
addresses is non-public are refused unless the grant names that host (the
address checked is the address connected to), redirects are
never followed (the guest reports the `Location` so each hop is a fresh,
host-checked request), the whole exchange has a wall-time ceiling, the response
body has a byte ceiling, and cancelling the call ends a request in flight.
Plain `http` is available only to a library embedder that builds an `HttpGrant`
with `with_cleartext` over a grant that names its hosts; no flag reaches it.
The guest further cuts text at 1 MiB and counts rather than returns binary
content.

## Required grants

The reference host is default-deny. Every capability below is off until its
grant is given, and each grant is independent of the others.

| Capability | Host API | Runner flag |
| --- | --- | --- |
| Native stores (`~/.trogonai-agent` layout) | `native_host_state` / `HostStores` | `--native`; per-slot `--session-store`, `--oauth-store`, `--config-store`, `--prompt-history`, `--result-store` = `native` \| `memory` \| `none` |
| Clipboard writes | `NativeCapabilityOptions::with_clipboard` | `--allow-clipboard` |
| `workspace.execute` (shell in the workspace) | `with_workspace_executor` | `--allow-workspace-execute` |
| `read_file` / `write_file` / `edit_file`, confined to the workspace root, served by the read, write and edit tool components | `with_tool_roles(roles)` with the three components admitted to the root | `--allow-workspace-files --file-tool-components <dir>` |
| Opening URLs through the system launcher | `with_url_opener` | `--allow-open-url` |
| Outbound HTTPS (`wasi:http/client`) | `HostState::with_http_hooks(NetworkGrant)` | `--allow-network` (every host) or repeated `--allow-network-to <host>` |
| OTLP export (`otlp-exporter`) | `trogonai_harness_host_native::otlp_export::OtlpExport`, whose `CollectorGrant` admits `POST` to the configured endpoints' origins and nothing else | `TROGONAI_AGENT_TELEMETRY=1` with the `OTEL_*` exporter variables; see [telemetry](/reference/harness/telemetry) |
| Terminal ownership (size, polling, title, raw mode) | `with_terminal` | implied by the `terminal` world under `--native` |

Every file change goes through `host-mutations`, and the write or edit tool
component makes it; the host writes no workspace file of its own. The host
stages the exact change before approval and retains its target proof, preview
and content digests. Approval names who gave it and commits that resource once,
through the component, which may create only the missing directories the change
was approved with before its write. A direct call of a file-changing tool without
the staged protocol is denied. Denial, cancellation before commit, or a stale
target prevents publication of the staged change.

Plain `http://` is never granted by these runner network flags. Without a
network grant, guest-originated `wasi:http` requests fail before a connection is
attempted. Host-owned provider services are granted separately and can serve
model turns without granting guest HTTP.

The guests send no `wasi:http` `request-options`, the same as the native
client, which sets no transport deadline; stalls are the agent's to notice on
both. Wasmtime's defaults without options (600 s connect, first-byte, and
between-bytes) therefore bound a guest request where native has no bound, and
a body they cut ends as a typed timeout rather than a clean end.

Every store enforces a `ResourceBudget` (defaults: 1 GiB of linear memory,
2^20 table elements, 16 instances/tables/memories) and is interruptible at
every 10 ms epoch tick; a host that builds a `Store` without
`trogonai_harness_wasmtime_host::store` gets a guest that traps at once.

## Host service capacity

The Wasmtime host admits at most 64 live context turns and 256 live instruction
selections per context service. Cloned service handles share these ceilings.
Exhaustion returns `limit-exceeded` without replacing existing resources.
Dropping a selection releases its slot; dropping a turn also releases that
turn's selections. Discovery that finishes after its turn was dropped returns
`conflict` and retains no selection.

Each artifact service retains at most 1,024 artifacts and 64 MiB of payload
bytes, alongside the 8 MiB limit for an individual artifact. Empty payloads
consume an artifact slot. A put that exceeds either aggregate ceiling returns
`too-large` without evicting retained data. Releasing an artifact restores its
capacity when its last owner is removed. Closing the last invocation scope
reclaims invocation artifacts; session artifacts remain until explicitly
released. Dropping an open artifact handle does not release its retained data.

Artifact text-search pages return at most 1,000 hits and 8 MiB of combined
hit text, measured in UTF-8 bytes. Repeated matches on one long line each charge
that full line. The host stops before cloning a hit that would exceed the text
budget and returns its byte offset for resumption, preserving every match and
its full line text across pages.

Artifact media-type strings are limited to 1,024 UTF-8 bytes each and 256 KiB
in total across retained artifacts. These metadata limits apply even to empty
payloads. Exceeding either returns `too-large` without evicting existing data;
removing the last owner restores the metadata capacity. Dropping an open handle
preserves a session artifact's metadata allocation. Rich-content metadata is
encoded into the payload and remains subject to the payload-byte limits.

An artifact service also admits at most 64 live scope handles and 1,024 open
artifact handles. Reaching either ceiling returns `too-large` without evicting
existing handles. Dropping a scope or artifact handle releases its corresponding
slot. Removing an artifact's last owner also removes its open handles. Scope and
reference authorization errors are reported before open-handle capacity errors.
Image capture checks dimensions before retaining a session artifact, so a rejected
capture consumes neither an artifact slot nor retained payload capacity.

Each Wasmtime host state admits at most 64 live MCP broker handles, 256 selected
tool handles, and 128 pending-input handles. Reaching a ceiling returns the
existing typed `overflow` error without replacing live resources. Search results
are admitted as a batch: if their selected handles or resource identifiers do
not all fit, none are retained in the host map. Dropping a handle restores its
map capacity; cancelling a pending-input handle also releases its slot. Resource
identifiers remain monotonic and are never reused after a handle is dropped.

Selected-tool snapshots and pending inputs each have an independent 8 MiB
metadata allocation-capacity budget per host state. Selected snapshots charge
all retained strings, optional JSON fields, digest capacity, and selected or
rejected advertisement text. Pending inputs charge their operation's server
name, request-vector storage capacity, and every request id, message, form
schema or URL string. Spare capacity counts even when text or a vector is empty.
A refused search batch retains none of its selections and consumes no resource
identifiers. Dropping a selection or dropping/cancelling an input restores its
metadata capacity. Exhaustion returns the existing typed `overflow` error.

If a pending-input event cannot be admitted, its operation stream closes and
signals cancellation to the owner before returning the admission error. Existing
pending handles remain retained until explicitly cancelled or dropped. The MCP
owner still validates operation identity and epochs when handling an answer.

Each host state also admits at most 64 operation streams and 32 change
subscriptions across its broker handles. Selected calls and feature operations
share the operation ceiling. Admission happens before dispatch to the native
owner; a refused start returns `overflow` without sending a command. A different
host state has independent stream capacity, even when it uses the same owner.

An admitted start holds its slot while its owner reply is pending and then
transfers the slot to the stream producer. Owner refusal, cancellation of the
start future, explicit reader closure, observed end of stream or cancellation,
and store teardown release it. A host-owned `StreamReader` must be explicitly
closed or guarded according to Wasmtime's API; dropping the Rust reader value
alone does not close its in-store representation.

Each MCP broker driver limits charged queued events to 16 MiB per event and
64 MiB across its call, feature and watch streams, including cloned broker
handles. Charges include inline queue-envelope and shared payload-slot storage,
plus every retained string and vector capacity. Spare allocation capacity counts.
A count or byte refusal returns `DeliveryError::Overflow` with the original
payload, consumes no sequence number and preserves accepted queued events. It
does not cancel the stream.

Reading an event releases its byte credit before returning it. Dropping the
receiver reclaims queued payloads and their credit even while sender clones
remain alive; an in-flight sender retains its charge until it completes.
Cancellation alone keeps the charge for events still queued. These charges
exclude reference-count bookkeeping, allocator metadata, channel-block overhead,
unused channel capacity, dequeued caller-owned values and native owner state.

The map ceilings apply to retained host handles. An injected MCP owner retains
its own selected snapshots; the broker command contract has no
selection-release operation. Owner-side snapshot retention and reclamation therefore require
separate bounds. These ceilings also do not bound external server resources.
Metadata accounting covers the retained allocation capacities described above;
it does not measure allocator bookkeeping, temporary owner allocations, or total
process memory.

These are host policy limits, separate from Wasmtime's linear-memory and table
budgets. They bound the named resource maps and artifact payloads, rather than
total process memory or every host allocation.

## Build and install

```bash
mise run harness:wit-check      # the WIT resolves; worlds present; no wasi:filesystem import
mise run harness:components     # builds and validates the component artifacts, records provenance
```

`mise run harness:components` leaves the artifacts under `rsworkspace/target/components/` next to
`provenance.json`, which records the build time, commit and dirty flag, rustc,
wasm-tools, a digest of every file under `wit/`, and the sha256 of each
artifact. There is no separate install step: an embedder loads the `.wasm`
by path (`trogonai_harness_wasmtime_host::load_component`, or `run_core_with_state` /
`run_terminal_with_state`, or the runner:

```bash
cargo run -p trogonai-harness-wasmtime-host -- core     rsworkspace/target/components/trogonai-core.wasm
cargo run -p trogonai-harness-wasmtime-host -- terminal rsworkspace/target/components/trogonai-term.wasm --native
```

Ship the artifact together with its `provenance.json`; the test suite refuses
an artifact whose bytes or `wit/` digest do not match the record, and an
embedder should do the same.

## Upgrade compatibility

- **WIT is the compatibility boundary.** The host's bindings are generated
  from the `wit/` tree at compile time; a guest built from a different `wit/`
  tree is refused by the test suite and may fail to link in an embedder. Both
  sides are rebuilt together from one tree; there is no negotiation.
- **Package version.** `trogonstack:trogonai@0.1.0` has not been bumped for any
  change so far, breaking or not. Until it is, treat every host and guest as
  compatible only with artifacts built from the same commit.
- **Additive changes** (a new optional record field, a new world that
  `include`s an existing one) keep old guests linkable against a new host;
  the host linker defines more than any one guest imports.
- **Removed imports** are safe in one direction: a guest that imports less
  than its world declares links against any host for that world. The
  `terminal` and `core` worlds were trimmed to what the artifacts import.
- **Durable state** written through the session and settings host stores is
  in the native formats and shared with native trogonai; a guest upgrade does not
  migrate anything on its own. See `tests/store_contract.rs` and
  `tests/config_contract.rs`, which drive both backends through the same
  contract and read a real settings document. Those backend fixtures do not
  establish a complete guest restart on physical storage. Raw OAuth storage
  is not imported by the active product worlds.
- **Typed events.** `session-event.protocol-version` is the embedder's signal;
  a bump means the observation variants changed shape.

The native session adapter accepts bare durable records and component envelopes
with a string `state` and an `images` object. Image entries carry verified bytes
or explicit missing-image tombstones under full digests. Invalid envelopes,
unsafe snapshot locators and bytes that disagree with their attachment are
refused before publication. Captured guest locators are projected to canonical
native snapshot leaves when the guest serializes its durable history.

Image availability is published in the conversation journal. Each replacement
reserves a durable publication instance, and metadata, permissions and recovery
controls are bound to that instance. Native history appends preserve the latest
publication, including tombstones; bare archive replacement removes prior
component availability. Component revisions cover the envelope and complete
journal digest. An error after archive rename can leave the new publication
visible, so callers reload before retrying.

Built image acceptance uses native OS storage, releases the original backend and
provider, and restores through a fresh backend and guest. The ACP core route
supports image prompt and session load. Typed embedding accepts inline images;
the image-turn fixtures restore those saved turns through ACP core.

Typed `agent.reopen` separately loads the exact host-authorized canonical session
and its journal. It requires a host-issued journal grant bound to the store scope
and session identity. Reopen does not start provider work: the caller explicitly
drains an identified pending input or requests continuation. Exact command retries
retain their receipts; changed payloads and consumed-input replays are refused.

Process-kill acceptance covers acknowledged idle queues and interrupted or
published turns using native OS storage. A parent-owned worker is killed and
reaped, then fresh backends and guests check retained state and absence of
implicit work or effect replay. These bounded scenarios do not establish power-loss
durability or recovery from every crash point; see
[component evidence](/reference/harness/component-evidence).

## What is not verified

- A live model turn through a granted network. Every provider in the test
  suite is offline; see [component evidence](/reference/harness/component-evidence).
- Hosts other than `trogonai-harness-wasmtime-host`, including other engines and
  non-Rust Preview 3 bindings; see [typed session embedding](/reference/harness/embedding).
- A guest and host built from different commits.
- Power loss, arbitrary crash points, and every storage failure after restart.
  The owned-process kill fixtures cover their stated queue, interrupted-prompt
  and published-effect boundaries; they are not a universal durability proof.
- Terminal child-agent completion and terminal model-driven coverage for every
  tool-role configuration.
- Clean published-artifact and distribution provenance. Local guest acceptance
  does not establish release readiness.
- The provider world has a loader and a `core` runner path, exercised only
  with the offline reference provider. The MCP server component uses
  `mcp-server-next`. Its tests do not prove live wire transport behavior. The
  `workspace-read-tool`, `workspace-mutation-tool`, `search-tool`, `process-tool`, `check-tool`, `pty-tool`, `http-tool`, and `desktop-tool` roles are active with shipped
  guests and a host call path; other tool worlds still need guests and
  loaders before they ship.
- The `language-server` role is served by `trogonai-harness-host-native`
  (`language_services::LspComponent`, selected by `TROGONAI_AGENT_LSP_COMPONENT`)
  and by the `core`, `terminal` and `headless` runners through
  `--native --lsp-component <path.wasm>`.
  The runners use the native adapter to supply `language-sessions` to the guest.
  The generic role loader refuses this selection. Its `process`
  import is a separate policy from `process-tool`'s: only commands exactly equal
  to the host's own configured servers start, in a directory inside a workspace
  root; their input stays open for repeated writes; output streams with
  backpressure instead of a total cap; there is no wall-time cap while the
  session lives; and dropping a handle ends the process group. Its guest-driven
  tests run only with `--ignored` once `trogonai-lsp.wasm` is built, and use a scripted
  Python server. They do not verify a live language server.
- `trogonai-agent` serves `read_file`, `list_files`, `grep_files`,
  `glob_files`, `write_file`, `edit_file`, `create_folder`, `delete_file`,
  `rename_file`, and `copy_file` from tool components:
  `trogonai-workspace-read-tool.wasm`, `trogonai-list-files-tool.wasm`,
  `trogonai-grep-tool.wasm`, `trogonai-glob-tool.wasm`,
  `trogonai-write-tool.wasm`, `trogonai-edit-tool.wasm`,
  `trogonai-create-folder-tool.wasm`, `trogonai-delete-tool.wasm`,
  `trogonai-rename-tool.wasm`, and `trogonai-copy-tool.wasm`.
  There are no native file tools. `TROGONAI_AGENT_TOOL_COMPONENTS` chooses
  where the components come from:
  - Unset, the binary serves the copies it carries. A release always carries
    them (`mise run harness:release`; see [`release`](/reference/harness/release)), and any build does once
    `mise run harness:components` has built them into `rsworkspace/target/components`. A binary
    built before that has no file tools, and a session that asks for them is
    told to run `mise run harness:components` and rebuild.
  - Set to a directory, the components in it are served instead.
  - `native` is refused by name, since there is no native implementation left
    to select.

  There is no fallback: a directory missing one fails the launch, and components
  that cannot be compiled leave no file tool at all, with the reason printed.
  They compile beside the rest of the launch (in parallel for the embedded
  copies). The embedded copies' compiled code is kept in the profile's
  `cache/tool-components` (wasmtime's code cache, keyed by the component bytes
  and engine settings), so only the first launch of a release compiles them;
  without a profile they compile at every launch. The
  components that change files are admitted to the working directory only,
  so a path outside it is denied rather than judged by the external path
  policy. The read and search roles run without
  approval because their worlds import nothing that writes, spawns, or reaches
  the network; a component in any other world requires approval whatever it
  declares. A write or edit is staged and judged by the permission rules
  and prompts, then committed by its component as described
  above. `create_folder` declares the `create-directory` file mutation: a new
  directory has no content to preview, so its call is approved as a path and runs directly. The host then lets the
  component create only that directory and its missing parents, and the
  declaration answers `created_directory`, so auto mode lets an ordinary
  directory skip the reviewer. `delete_file`
  declares the `remove` file mutation and is approved as a path the same
  way. Its component looks at the entry first and removes it only as it was
  then, so an entry replaced in between is refused rather than deleted in
  its place, and the host lets it remove only that one entry and create
  nothing. Nothing about a removal lets it skip the reviewer. `rename_file`
  and `copy_file` declare the `rename` and `copy` file mutations. They name
  two paths, so each call is approved as a whole, and the host lets the component move or copy only from the approved source
  to the approved destination, in that order, and create only the
  destination's missing parents. Both look first and are held to what they
  saw, so a source or destination replaced in between is refused. The tools
  that run commands or use the network stay native in `trogonai-agent`,
  nothing is loaded under the isolated execution backend, and the
  limits listed below apply. End-to-end tests
  drive the real binary for every file tool above except `grep_files` and
  `glob_files`.
- The interactive CLI hosts one `status-hook` component through
  `trogonai-harness-host-native` (`hook_services::HookComponent`, selected by
  `TROGONAI_AGENT_HOOK_COMPONENT`, for example the built `trogonai-herdr-hook.wasm`).
  It runs on a thread of its own, admits only the `types` and `multiplexer`
  imports, and is called for the observer events alone: `turn-start`,
  `post-turn-end`, `attention-required`, `session-start`, and `session-end`.
  Tool guards, stop handlers, and request preparers are not hosted there. Its `multiplexer` reaches
  the pane named by `HERDR_SOCKET_PATH` and `HERDR_PANE_ID` (unless
  `TROGONAI_AGENT_HERDR=0`) and nothing else. Each event has a two-second
  deadline, and a trap or an exhausted deadline stops every later event.
  A release binary (`mise run harness:release`) carries `trogonai-herdr-hook.wasm` itself,
  embedded at build time through `TROGONAI_AGENT_EMBED_HERDR_HOOK`, and starts
  it when a Herdr pane is named and the variable names nothing else. Live
  turns reach it as `interactive` turns in the interactive session; a one-shot
  `ask` run is `ask`.
- `open_file` through `desktop-tool` is path-first: a relative path whose first segment looks like a scheme (`notes:v2.txt`) is refused unless written `./notes:v2.txt`, and there is no model-driven embed turn for this role.
- `terminal_run` is a bounded one-shot subset of the native `terminal` tool.
  Each call is a fresh store, so no terminal outlives its call: there is no
  read, screen, wait, inspect, list, signal, resize, or lease model, and no
  interactive input after the terminal opens. Output keeps the raw ANSI
  sequences the program printed. The wire signals for the host's output and
  wall-time ceilings reuse `denied` and `timed-out` from `execution-error`.
  The tool is covered by guest-driven tests and a role-call test; there is no
  model-driven embed turn test for it.
- `workspace_execute` through `process-tool` passes no input, like the native
  tool. Host `write-input` accepts only input the core approved for the call,
  which no shipped call carries, so only host-level tests exercise a write.
- `web_fetch` does not convert HTML to markdown, caches nothing, records no
  progress or trace events. A name is resolved once per request and the
  connection goes to one of the vetted addresses, so the checked address is the
  connected address; the original host still drives the TLS server name and the
  `Host` header. The host's own connector replaces the upstream default and
  enforces the connect and first-byte timeouts and the wall-time ceiling, but
  not the guest's between-bytes timeout.
- `create_folder`, `delete_file`, `rename_file` and `copy_file` are confined
  to the one admitted workspace: an absolute, `~/` or `../` path outside it,
  on either side of a move or copy, is denied rather than judged by the
  external path policy.
- `copy_file` copies at most the host's staged-write ceiling (16 MiB); a
  larger source is refused.
- `grep_files` confines its search root to the one admitted workspace (no
  external paths), and a page holds at most 100 results, with at most 2000
  matches collected per search. `glob_files` accepts `matches` or `count`
  as its `mode`. It has no `offset` or `context_lines`.
- `workspace-search` serves `glob`, `grep` and bounded `candidates` queries.
  Load `trogonai-candidates-tool.wasm` with `--tool-component` to opt into
  `candidate_files`. The default file tools stay unchanged. The tool lists
  paths without reading file contents. A request of up to 64 KiB accepts
  an optional `path`, an `include` glob, a `head_limit` from 1 to 100
  (default 100) and a `cursor` from a previous page. The JSON result has
  `paths`, `truncated`, `incomplete` and `cursor`. When `cursor` is a string,
  pass it with the same path and filter to fetch more. When `incomplete`
  is true, the host may have skipped paths even on the last page.
  The host refuses `semantic` queries. A cursor binds the workspace, query,
  filters and preceding page. It does not pin a revision of the workspace.
