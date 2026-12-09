# Who can authorize a Harness tool call?

Suppose a model asks to read `proof.txt`. The model supplies a tool name and a
path. The application chooses which tools and resources the session can reach.
Within that scope, session rules decide whether the read can proceed or needs
a person's approval.

## A file read in the native Rust SDK

An application that calls `LocalHost::read_only(workspace)?.profile()?` supplies
the directory and registers the read, list, glob and grep tools. When the model
requests `read_file`, the native adapter executes a Wasm file tool with access
to the selected workspace. The tool result goes back to the model provider that
the application installed. The profile gives those tools no write, shell,
network or secret access. The provider runs with the application's own authority.
[Run the read with an offline provider](../../how-to/harness/use-the-rust-sdk.md)

The default profile allows an ordinary in-workspace read automatically. To ask
first, the application can configure an `Ask` rule for `read_file` on
`proof.txt`. The run then emits `PermissionRequested`. The application can
show the pending call and answer it through the session. An approval lets this
read proceed. A rejection leaves the file unread. Approving a read cannot add
a write tool or widen the workspace. The Rust consumer tests exercise refusals
for outside paths, static symlinks to outside files, and forced write and shell
requests. [Native read-only profile tests](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-sdk/tests/fixtures/consumer/tests/native_session.rs)

## A session inside a Wasm component

In the `embed` world, the application holds a typed `session` resource and
calls `prompt`. The guest requests services through its Wasm imports. The
Wasmtime host chooses the tool catalog, storage and provider service. File
tools use narrow host operations such as `workspace-read`. Each tool role runs
in a fresh store with a resource budget. A guest filesystem import is refused.
[Component worlds and grants](../../reference/harness/component-delivery.md#required-grants)

The host's provider service authenticates model requests. The guest can select
a model by ID, and its session configuration rejects a `credential` field.
Guest HTTP access is denied by default. When the session needs approval, the
host can observe `permission-requested` in the event stream and call
`respond-permission` with the request ID and its decision.
[Typed session contract](../../reference/harness/embedding.md#commands-and-ownership)

## A shell command from the CLI

The CLI uses direct execution by default. A task contract can check a
command's result, but that check grants no isolation. Selecting the Docker
backend for headless `ask` runs each shell command in a disposable container.
The selected workspace is writable, the container root is read-only, and the
container shares the Docker host's kernel. Its network is disabled. An optional
host proxy can allow specific HTTPS requests and supply credentials at the
outbound connection. [Docker execution](../../how-to/harness/docker-execution.md)
and [isolated command egress](../../reference/harness/egress.md) describe this
backend.
