# Harness architecture

The architecture separates portable agent libraries from application
composition and platform access. Native applications and WebAssembly components
share the core while supplying different host implementations.

External embedding uses the versioned [WIT contracts](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/wit/README.md). The
[embedding stability table](/reference/harness/embedding#host-and-dependency-stability)
distinguishes the typed ABI from internal Rust adapters. The opt-in
[Docker execution surface](/how-to/harness/docker-execution) is selected by the
CLI composition root; core crates retain capability traits and direct execution
remains the default.

## Dependency boundaries

The production crate graph is acyclic so an embedder can link the agent without
pulling in a CLI or a native host.

- Shared behavioral types live in `trogonai-harness-contracts`. Permission policy,
  dispatch, and the agent loop consume those contracts rather than importing
  each other's implementations.
- MCP call-result types stay in `trogonai-harness-mcp`, below dispatch. Protocol
  transport does not need to know the tools that consume its results.
- `trogonai-harness-tooling` knows the `Tool` trait. The composition root registers
  concrete built-ins, MCP tools, and subagent tools, so dispatch names no tool.
- Application values are injected. Rendering accepts the application version,
  and terminal-title changes use the host's `TerminalTitle` contract.
- `WorkerSurfaceTick` and `ApprovalFrameRequester` let application driving depend
  on behavior rather than on a concrete worker or renderer.
- Terminal polling uses `terminal_input::{TerminalInput, TerminalPoll}`. Native
  and component shells implement that contract independently.

## Crate graph

These library boundaries illustrate the direction of dependencies. Names below
omit the common `trogonai-harness-` prefix. Cargo manifests define the complete
graph, including external and development dependencies.

| Crate | Direct internal production dependencies |
| --- | --- |
| `types` | None; external value/serialization dependencies only |
| `text` | `types` |
| `host` | `types` |
| `telemetry` | `host`, `types` |
| `workspace` | `host`, `text`, `types` |
| `images` | `host`, `text`, `types`, `workspace` |
| `contracts` | `host`, `images`, `text`, `types` |
| `auth` | `host`, `text`, `types` |
| `terminal` | `contracts`, `gateway`, `host`, `permissions`, `session`, `text`, `tooling`, `types`, `workspace` |
| `composition` | `agent`, `auth`, `config`, `contracts`, `gateway`, `host`, `images`, `input`, `interaction`, `mcp`, `output`, `session`, `skills`, `text`, `tooling`, `types`, `workspace` |

`trogonai-harness-core` composes the interactive application: the app loop,
frames and input. The composition that draws no terminal (bootstrap order,
session transitions, MCP, skills, permission preferences, auth, submission,
background tasks, `/trace` reports) lives in `trogonai-harness-composition`,
which core re-exports at its old paths and headless surfaces can use directly. The
CLI supplies native capabilities. Everything that reaches `trogonai-harness-core`,
`-render` or `-tui` lives in `trogonai-harness-tui-app`, which depends on the CLI and
builds the `trogonai-tui` binary; the CLI never names those crates, and it links none of them. `trogonai-harness-host-native` is an adapter beside the
portable core, never a dependency of a core crate; the in-memory host is its
peer, not a mode of the native implementation.

Text policy stays separate from value objects. `trogonai-harness-types` defines
values; `trogonai-harness-text` decides how untrusted text reaches a model, log,
or terminal. Workspace search uses the same boundary policy when it quotes file
content back to a model.

## Host capabilities

`trogonai-harness-host` expresses filesystem, process, clock, HTTP, credential,
and terminal capabilities as traits. Core crates do not call `std::fs`,
`std::process`, or an HTTP client directly.

This boundary makes the core portable to `wasm32-unknown-unknown`, lets tests
exercise real tools against an in-memory filesystem and offline transport, and
allows embedders to choose a transport without inheriting an HTTP client.
`Host::process` returns `Option`, so tools requiring subprocesses can remain
unadvertised on a host that cannot provide them.

Tool components are loaded, admitted, and run by `trogonai-harness-tool-roles`,
a platform crate beside `trogonai-harness-host-native`. It classifies a
component by the imports its world names, refuses a world the caller did not
admit, and runs each call in a fresh store. `trogonai-harness-wasmtime-host`
builds on it to serve whole guest worlds, and `trogonai-agent` uses it to serve
its read-only file tools. The crate owns no session, provider, or guest
lifecycle and does not depend on that host. It is not a minimal dependency,
though: it links `trogonai-harness-tooling` and `trogonai-harness-tools`, and
through them the configuration, session, and gateway crates.

## Concurrency and ownership

The core is async over `std` futures and names no runtime; `tokio` belongs to
binaries. Object-safe async capability traits use `async-trait`.

Tools in a turn execute sequentially because they mutate shared workspace state.
A write followed by a read must observe that order. Provider output arrives as
a stream; cancellation and resource teardown belong to the owner of that stream
and the surrounding turn, rather than to callback bookkeeping.

Permission outcomes use variants carrying only the data valid for that outcome.
`ToolRisk` represents the admissible risk states directly, so callers cannot
construct a contradictory pair of risk flags.

## Invariants

- **Registration is explicit and collision-free.** Duplicate tool names are
  rejected rather than resolved by insertion order. A shadowed tool would change
  what the model can do, including when an MCP server introduces a collision.
- **Advertised order is stable.** Tool ordering must preserve provider prompt
  cache prefixes across equivalent requests.
- **Model-caused failures are results.** Unknown tools, malformed arguments, and
  denied calls return actionable `ToolResult` values.
- **Advertisement and admission share policy.** `ToolAdvertisement` is a
  supertrait of `PermissionGate`, and the dispatcher reads the advertised list
  from its own gate. A second independently supplied policy could drift.
- **Unresolved targets and approval requests deny.** Rules are evaluated against
  resolved targets; a missing approval handler cannot grant a call.
- **Permission changes carry their generation.** Concurrent surfaces cannot
  overwrite one another's answers or persist half a change.
- **Saves are idempotent.** Retrying a completed save cannot duplicate a
  transcript.
- **Session bytes are an explicit format.** Internal types can change shape
  while codecs preserve the documented on-disk representation. Fixtures and
  round-trip tests establish that mapping; deriving serde is not evidence of
  compatibility.
- **Paths are proven before use.** `PathResolver` combines lexical normalization
  with host canonicalization. Containment follows where a path lands, including
  a dangling symlink along a create target's path.
- **Roots and scopes are typed.** `WorkspaceRoot` rejects empty or relative
  roots. `AccessScope` contains active directories, while configuration can retain
  suppressed or unplugged directories separately.

See [behavior decisions](/reference/harness/divergences) for policies that need explicit product
approval to change, and the [format contracts](/reference/harness/formats) for
persistence compatibility.
