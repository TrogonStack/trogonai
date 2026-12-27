# Archive and delete finished runs

Archiving moves the journal out of the origin and frees the space it used
in the [payload budget](payload-limits.md). Deleting the archive is a
separate, later step. Both operations require an explicit request.

Set `--settled-run-retention 0s` on every server if you need to keep journals
until you archive them. Otherwise [automatic eviction](settled-run-retention.md)
can remove eligible runs before you archive them, even inside the retention
window under payload pressure. You cannot archive a receipt.

While the archive reference remains on the root, starting the same ID again
returns the recorded result. The last column applies until the deleted
archive reference expires.

| | Live | Archived | Archive deleted |
| --- | --- | --- | --- |
| Root promise, its task, cancellation and compensation records | In the origin | In the origin | In the origin |
| Children, markers and their tasks | In the origin | In an archive object | Gone |
| Start the same root ID again | Recorded result | Recorded result | Recorded result |
| Retry a create or settle for a recorded child | Recorded child | Recorded child | Refused |
| Read a numbered child | 200 | 200 | 410 `run_archive_deleted` |
| Add a new child to the run | Accepted | 409 `run_archived` | 409 `run_archived` |

Upgrade every engine that can write the origin before you archive anything. See
[compatibility](compatibility.md#discovery-and-capability-requirements).

## Archive a run

See which runs are ready. The report asks the engine about each settled root.
It does not archive or delete records, but normal engine processing can still
settle overdue work and evict eligible runs while the search runs.

```sh
durable-nats promises retention-report --older-than 30d --origin default
```

Check one run, then archive it.

```sh
durable-nats promises archive order-1042 --older-than 30d --origin default --dry-run
durable-nats promises archive order-1042 --older-than 30d --origin default
```

`--older-than` is measured from the last record of the run to settle, not from
the root. A refusal lists every reason, up to the first 100:

| Reason | What to do |
| --- | --- |
| `pending` | Wait for the record to settle. This includes detached children and in-flight markers. |
| `too_recent` | Wait, or pass a shorter window. |
| `live_reference` | Unfinished work still refers to the record. Let it finish. |
| `unresolved_effect` | [Reconcile the canceled effect](cancellation.md). |
| `open_compensation` | [Finish or resolve the compensation](compensation.md). |
| `not_a_root` | Archive the run this child belongs to. |
| `unattributed_child` | The ID reads as a child, but the record does not name this run. It may be an unrelated run, so the engine will not move it. |
| `settlement_time_unknown` | A settled record has no settlement time to compare with the window. |
| `no_history` | The run has no journal, so there is nothing to move. |

A child with its own ID, such as an RPC started as `invoice-7`, is a run of its
own. Archive it separately.

## Read an archived run

`promises journal`, `promises inspect` and `wasm-capture` work as before, so an
[offline replay](how-to/replay-a-wasm-run.md) sees the same history. So do
`promise.get`, `task.get`, `cancel.get` and `compensation.get` for a child, over
NATS and Connect.

`promise.search` lists live records only. Pass `archivedRun` with the root ID to
search one archive instead. The SDK inspection helpers do not pass it, so use the
CLI to list the version and in-flight markers of an archived run.

Repeating a `cancel` or `compensation` request for a child returns the record it
already has. A request that would record something new is refused with
`run_archived`.

If an archive is missing or fails its digest, reads fail with
`run_archive_unavailable`. They never report a shorter journal.

## Delete an archive

`--older-than` is measured from when the run was archived. This cannot be
undone.

```sh
durable-nats promises delete-archive order-1042 --older-than 30d --origin default
```

Other record IDs under the run, such as version markers, read as 404.
Deletion does not erase the root's input and result, copies in a backup, or
requests still retained in the `WORKFLOW` stream.

## Interruptions and races

Repeat any `archive` or `delete-archive` command that failed or lost its reply.

- The archive is written before the origin commit that removes the live
  records. A crash in between leaves the run fully live. Repeating the command
  reuses the objects already written, unless the run changed in the meantime.
  In that case the earlier objects stay behind under `blob.archive.` and nothing
  collects them.
- Eligibility is checked again on every write conflict, so a parent or listener
  that registers first keeps the run live.
- Deletion is committed before any object is removed. Readers are refused from
  that point. Repeating the command removes what is left.

## Wire contract

An engine with this support advertises `run.archive.v1`. The three operations
are requests in the run's origin over NATS. They have no Connect method or SDK
helper.

| Kind | Data | Success |
| --- | --- | --- |
| `archive.create` | `id`, `olderThanMs`, optional `dryRun` | `archive`, `alreadyArchived`, `dryRun` |
| `archive.get` | `id` of a run or an archived child | `runId` and its `archive`, or a null `archive` for a run that is still live |
| `archive.delete` | `id`, `olderThanMs` | `archive`, `alreadyDeleted` |

A refused `archive.create` returns 409 `run_not_archivable` with `blockers` and
`blockerCount`. `archive.delete` returns 409 `run_not_archived` for a live run.

## What still grows

Archived runs keep the root's input and result. Keep large values out of the
root if you expect many runs in one origin. A deleted archive reference stays
for 30 days by default so retries can still be fenced. Once request traffic
removes the internal `workflow:archive` tag, the root is subject to the
[settled run retention policy](settled-run-retention.md).

Actor invocations, signal deduplication records and object receipts are not
covered by this default window. The
[roadmap](../ROADMAP.md#history-retention-and-garbage-collection) tracks them.

The [pipeline tests](../tests/run_archive_test.rs) stop an archive at each write
and race it against new references. The [live test](../tests/run_archive_live_test.rs)
compares the journal, inspection and Wasm capture before and after archiving.
