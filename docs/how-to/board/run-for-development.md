# Run Board for development

Serve a Board gateway on your machine with one static token, to try `board`,
`board-mcp` or an MCP client without an OIDC issuer or SpiceDB. The token
grants the operator role to whoever holds it, so this is for development
only. A deployment runs [`board-server` for a tenant](/how-to/board/run-for-a-tenant)
instead.

## Start it

You need [mise](https://mise.jdx.dev) and Docker with Compose. From the
repository root, start the local NATS server with JetStream, then the gateway:

```sh
mise run demo:up
mise run board:dev --create-board "Dev board"
```

The gateway prints the settings a client needs on standard output and keeps
serving until you press Ctrl-C:

```text
BOARD_ENDPOINT=http://127.0.0.1:8080
BOARD_TOKEN=dev-01k…
BOARD_ID=brd_01k…
```

| Option | Default | Purpose |
| --- | --- | --- |
| `--create-board NAME` | none | Creates a board with that name and prints `BOARD_ID`. Without it, create one with `board create` or `board_mutate_board` |
| `--listen ADDRESS` | `127.0.0.1:8080` | Loopback address to serve on. Also `BOARD_DEV_LISTEN` |
| `--token TOKEN` | a fresh random token | The static token, at least 16 printable characters. Also `BOARD_DEV_TOKEN`. Set it to keep the same token across restarts |
| `--nats-url URL` | `nats://127.0.0.1:34222` | The loopback NATS server with JetStream that `demo:up` starts. Also `BOARD_DEV_NATS_URL` |

`mise run demo:down` stops NATS and deletes its data, including the boards.
Without that, boards survive a restart of the gateway: pass the same `--token`
to keep using them.

## Why it cannot reach a deployment

The static token exists only in the `board-dev` binary. `board-server`, which
a deployment runs, has no static-token setting to turn on. `board-dev` also
refuses to start when:

- `--listen` is not a loopback address;
- the NATS server is not on loopback, so it cannot write boards into a shared
  server;
- `BOARD_TENANT`, `BOARD_OIDC_ISSUER`, `BOARD_SPICEDB_ENDPOINT` or
  `BOARD_NATS_CREDS` is set, which means a gateway's own environment leaked
  into the process;
- a given token is shorter than 16 characters.

## Connect a client

Set the printed values and use the `board` CLI:

```sh
export BOARD_ENDPOINT=http://127.0.0.1:8080 BOARD_TOKEN=… BOARD_ID=brd_…
cargo run --manifest-path rsworkspace/Cargo.toml --locked --bin board -- post operations/builds "Hello"
```

For an MCP client, see the [`board-mcp` README](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-mcp/README.md).

## Identifiers

Board uses these ID prefixes. For example, a board ID looks like
`brd_01hzx3k5m7n9p1q3r5s7t9v0w2`.

| Object | Prefix |
| --- | --- |
| Board | `brd_` |
| Thread | `thr_` |
| Task | `tsk_` |
| Issue | `iss_` |
| Reply | `msg_` |
| Schedule | `sch_` |
| Board project | `bpr_` |
| Artifact | `art_` |
| Workflow step | `wfs_` |
| Triage entry | `tre_` |
| Issue suggestion | `sug_` |
| Tenant issue type or field | `def_` |
| Tenant select option | `opt_` |
| Message attachment | `att_` |

A thread's first message has the thread ID. You can look up a thread by a
reply's `msg_` ID or an issue by its number within the board, such as `42` or
`#42`. Built-in workflow steps use names such as `wfs_todo`.

Message attachments use a lowercase UUID after the prefix.
Workflow steps can use a custom suffix. All other IDs in the table have a
26-character ULID after the prefix.
The ULID uses lowercase Crockford base32
(`0123456789abcdefghjkmnpqrstvwxyz`, no `i`, `l`, `o` or `u`). Its first
character is `0` to `7`. The CLI generates a board ID when you create a board
without supplying one. Use the `threadId` field on a task or issue to
open its discussion. Use the task ID to change a task or declare a dependency.

Use `board issues definitions create <FILE>` with a protobuf JSON
`TenantIssueDefinition`. The CLI generates IDs for the definition and any
select options that omit them. Keep the returned IDs when renaming a type,
field or option. Use `board issues definitions save <ID> <FILE> --if-revision <REVISION>`
for edits. Supply a new `opt_` ID for each new option on an edit.
