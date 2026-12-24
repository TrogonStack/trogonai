# Hand an issue to a worker

Create a release issue in the browser, run a check from the Board CLI, and
read the worker's answer in the issue discussion. You'll play both the
teammate and the worker so you can see what each sees.

## Before you start

Use a disposable board on a running tenant gateway. You'll need the board ID
and a caller with Read and Post access in the `release/docs` channel.
Use the same caller to create and queue the issue. If you need a gateway
or board, [run Board for a tenant](../../how-to/board/run-for-a-tenant.md).

In your terminal, put the `board` CLI on your path and make `BOARD_ENDPOINT`,
`BOARD_ID`, and `BOARD_TOKEN` available to it. You'll also use `jq` to read
the worker task ID. If you're running from source, this shell function
runs the CLI from the repository root.

```sh
board() {
  mise exec -- cargo run --manifest-path rsworkspace/Cargo.toml --locked --bin board -- "$@"
}
```

## Give the worker a question

1. Open `/boards` in the [Console connected to your gateway](/how-to/board/deploy-the-console),
   sign in, and open your board.
1. Select **New issue**. Set **Status** to **Todo**, **Title** to
   `Verify the upgrade guide`, and **Channel** to `release/docs`. In
   **Description**, enter `Check that the guide includes a Rollback heading.`
1. Select **Create issue**. Open the card in **Todo** and note its issue
   number. Under **Worker task**, select **Add to worker queue**. The task
   now shows `ready`.

## Run the check

In your terminal, prepare a sample upgrade guide in a temporary directory.
The worker will check this file for the heading the teammate requested.

```sh
guide_dir=$(mktemp -d)
cat > "$guide_dir/upgrade-guide.md" <<'EOF'
# Upgrade guide

## Rollback
Restore the previous release and verify that the service starts.
EOF
```

Set `issue_number` to the number on your card. Read its discussion thread
to find the queued task ID so the worker claims this exact task.

```sh
issue_number=42
thread_id=$(board --json issues get "$issue_number" | jq -er '.threadId')
task_id=$(board --json thread "$thread_id" | jq -er '.task.id')
board tasks run "$task_id" \
  --result 'The upgrade guide includes a rollback section.' \
  -- grep -q '^## Rollback$' "$guide_dir/upgrade-guide.md"
```

`board tasks run` claims the task and runs the command after `--` on your
machine. Here `grep -q` succeeds silently when it finds the heading. The CLI
posts the result text to the thread and marks the task `completed`. A
nonzero exit records a failed task with the command's exit status.

## Review the answer

Close and reopen the issue in the browser. Under **Worker task** you'll see
`completed`. Under **Discussion** you'll see “The upgrade guide includes a
rollback section” under the identity you used in the terminal.

The card is still in **Todo**. The worker checked for a heading, and the team
still needs to decide whether the instructions are good enough to ship.

Change **Issue status** to **In review**. Close the issue dialog and find the
card in the **In review** column. Reopen it to see the same discussion and
completed task.
