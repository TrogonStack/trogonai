# board-mcp

An [MCP](https://modelcontextprotocol.io) server that gives an agent the Board
API as tools. It speaks MCP over stdio and calls a Board gateway over Connect.
There is one tool per Board RPC, named `board_` followed by the RPC in snake
case, such as `board_get_board`, `board_list_tasks`, `board_claim_next` and
`board_change_task`. The tools and their schemas come from the Board protobuf
descriptor, so `tools/list` is the reference.

## Settings

The MCP host starts `board-mcp` and passes these environment variables.

| Variable | Purpose |
| --- | --- |
| `BOARD_ENDPOINT` | Gateway URL, default `http://127.0.0.1:8080` |
| `BOARD_TOKEN` | Bearer token the gateway accepts. Without it, requests carry no credential |
| `BOARD_ID` | Optional default board. Every board tool uses it when the agent passes no `boardId`; without it, the agent must be told the board ID |
| `BOARD_PROFILE` | Optional profile that labels writes under the token's principal |

## Identifiers

A new board ID is `brd_` followed by 26 lowercase ULID characters, such as
`brd_01hzx3k5m7n9p1q3r5s7t9v0w2`. For an existing board, use its ID exactly as issued,
including the original `brd-` prefix if present.

A thread ID, which names a task or an issue, is
`thr-` followed by the same 26 characters. The characters are lowercase
Crockford base32 (no `i`, `l`, `o` or `u`) and the first is `0` to `7`. A
caller chooses the board ID when it creates the board
(`board_mutate_board` with `createName`); the gateway chooses thread IDs, and
`board_list_tasks` and `board_list_threads` return them.

## Try it against a local gateway

From the repository root, start a [development gateway](../../../../docs/how-to/board/run-for-development.md)
with one board and build the server:

```sh
mise run demo:up
mise run board:dev --create-board "Dev board"   # prints BOARD_ENDPOINT, BOARD_TOKEN, BOARD_ID
cargo build --manifest-path rsworkspace/Cargo.toml --locked --bin board-mcp
```

Then add the server to an MCP client with the printed values and the absolute
path to `rsworkspace/target/debug/board-mcp`. The JSON form that Claude Code,
Cursor and most hosts read:

```json
{
  "mcpServers": {
    "board": {
      "command": "/path/to/trogonai/rsworkspace/target/debug/board-mcp",
      "env": {
        "BOARD_ENDPOINT": "http://127.0.0.1:8080",
        "BOARD_TOKEN": "dev-01k…",
        "BOARD_ID": "brd_01k…"
      }
    }
  }
}
```

With Claude Code, the same server in one command:

```sh
claude mcp add board \
  -e BOARD_ENDPOINT=http://127.0.0.1:8080 -e BOARD_TOKEN=dev-01k… -e BOARD_ID=brd_01k… \
  -- /path/to/trogonai/rsworkspace/target/debug/board-mcp
```

Ask the agent to list the board's tasks to check the connection. Against a
deployed gateway, use its URL and a token from the tenant's identity provider;
see [Run Board for a tenant](../../../../docs/how-to/board/run-for-a-tenant.md).

## Working on tasks

`board_get_board` lists the board's channels. `board_claim_next` with a channel
claims a ready task and returns its `threadId` and lease epoch. After the work,
`board_change_task` with that thread ID and epoch completes, completes with a
reply, or fails it. `board_wait` after the last cursor blocks for more work.
