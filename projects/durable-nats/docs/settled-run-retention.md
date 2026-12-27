# Settled run retention

An origin keeps all of its promises, tasks, and timers in one state document, and
that document must fit the [origin payload budget](payload-limits.md). Settled
runs would fill it for good, so the engine evicts them after a retention window
and keeps a small receipt for each one.

## What gets evicted

A settled root run leaves origin state once it has been settled for longer than
the retention window. The engine removes the run, every settled descendant, and
their tasks when a request persists changes. Even a read such as `promise.get`
can process overdue timeouts and trigger eviction. A request that leaves
state unchanged skips the write and does not evict runs.

A run stays when any of these hold:

- Any promise in its family is still pending.
- The root holds an [archive reference](run-retention.md). After archive
  deletion, this protection continues until the reference expires, by
  default after 30 days. The usual eligibility rules then apply.
- Any promise in its family has a cancellation or compensation record. The
  retention window never applies to those runs. They keep their promises,
  tasks, and records as [cancellation](cancellation.md) describes.
- A listener, a callback, or a task that is waiting on a family promise still
  refers to it, or an open signal inbox is bound to a family task.
- A family member is not a workflow run, meaning it has no `workflow:target`
  value, or it is a timer, an external promise or a global promise. Approval,
  callback and marker promises have no separate receipts, so their run stays
  whole.
- A descendant's ID does not start with the run's ID followed by `.` or `/`.
  A receipt could not refuse a repeated create beneath it.
- A task version is at least 2,147,483,646. A later offer and acquisition
  would need two more versions than that task used, exceeding the signed
  32-bit limit.
- The run itself is not a workflow run. External promises, timers, and signal
  state are not evicted.

A run is also kept when the write being made settled it or names one of its
promises.

When a write would exceed the state budget, the engine retries it with room
made on purpose. It evicts the oldest eligible settled runs, even inside the
retention window, only until the estimated shortfall is covered. If that is not
enough it drops the oldest receipts, only as far as needed. A write that still
does not fit after a few rounds fails with the usual state size error. Pending
work and runs settled or named by the write are never evicted this way.

## What a receipt answers

Each evicted root run leaves one receipt with its final state, timestamps, and
settlement sequence. The receipt also keeps the tags and settled value when they
are small enough. The original param is never kept.

| Request for an evicted run | Receipt kept the value | Receipt dropped the value |
| --- | --- | --- |
| `promise.get` | 200 with the original state and value, empty param | 410, `already settled` |
| `promise.create`, `task.create`, or `task.fence` create with the same ID | 200 with the original outcome, nothing runs again | 410, `already settled` |
| `promise.settle` | 200 with the original outcome | 410, `already settled` |

A caller that polls `result()` keeps working across eviction when the value
fit the receipt. A caller whose result was too large to keep gets the 410
instead of a result with a missing value. Store large results outside the
engine and settle with a reference, as described in
[request payload limits](payload-limits.md#what-to-do-with-a-larger-value-today).

Over Connect, the engine includes a `durable_nats.v1.GoneErrorDetail` in
the `failed_precondition` error for a discarded outcome. Updated SDKs use
this detail to distinguish 410 from 422 without reading the error text.

Only the root has a receipt. While the receipt for `r` exists, these rules
apply to a create with a new ID:

- A child with `workflow:parent` set to `r` gets 410. A missing parent
  beneath `r.` or `r/` also gives 410, even if a live root shares a longer
  prefix. A child of an actual live parent can start normally.
- With no parent and a nonempty `workflow:target`, `r.1` starts an
  independent root. Set `workflow:parent` on children to preserve ownership.
- A journal entry with neither parent nor target follows the longest root
  prefix. For example, `r/sleep` gets 410, but a live independent root
  `r.1` can create `r.1/sleep`.

`task.fulfill` for an evicted run answers 409, as it did once the run settled.
Every other request that names an evicted ID answers as for an unknown ID.

Evicted runs are gone from `promise.search`, `run.inspect`, and run listings.
Only the requests in the table above keep answering, through the root receipt.

The receipt TTL starts at eviction. Older receipts without an eviction
timestamp use the settlement time. The engine applies expiry and the count
limit before answering each request. Lowering `--max-receipts` drops surplus
receipts on the next request to that origin, even with both duration flags
at `0s`. The count limit and payload pressure remove the oldest settlements
first.

After a receipt disappears, `promise.create` can reuse the ID. The origin
keeps a minimum version for new task offers above every task version removed
by eviction. This survives receipt removal and restart. A delayed acquire or
fulfillment from the previous run gets 409. Workers must use the version
returned with each offer and acquisition.

## Configuration

These options apply to `serve`, `connect-serve`, and `dev`.

| Option | Default | Meaning |
| --- | --- | --- |
| `--settled-run-retention` | `5m` | How long a settled root run stays in origin state. `0s` keeps settled runs forever and turns eviction off. |
| `--receipt-ttl` | `24h` | How long after eviction a receipt answers repeated requests. `0s` disables expiry. Count and payload limits still apply. |
| `--max-receipts` | `512` | Most receipts one origin keeps. |

The `5m` default comes from these flags. A process that never installs a
policy, such as a program embedding the library, does not evict.

A receipt keeps tags and value only while they serialize to 512 bytes or fewer.

Choose a window longer than the longest time a caller waits for a result after
a run settles. The TypeScript SDK waits up to one minute by default. The
receipt covers a caller that arrives later, as long as the value was small.

## Upgrade every writer before enabling eviction

Start upgraded engines with `--settled-run-retention 0s` while replacing
writers on origins that have never used eviction. Drain older engines and
maintenance processes. Verify that every writer understands both `receipts`
and `taskVersionFloor` before enabling eviction. Use the same window, TTL
and count limit on every engine.

Keep incompatible writers off an origin once eviction has run, including
during rollback. An older engine can accept duplicate work or drop either
field on an unrelated write, even with a successful revision check. Turning
eviction off does not restore removed records or lost task versions. For
origins that already evicted tasks without recording their versions, use
fresh IDs and drain stale deliveries before reusing IDs.

## Not covered

- Actor invocation records, including inputs and results, are not evicted. See
  [durable actors](durable-actors.md).
- Runs with a cancellation or compensation record are left untouched, along
  with their acknowledgement and reconciliation evidence. They keep their
  promises, tasks, and records exactly as [cancellation](cancellation.md)
  describes, and the retention window does not apply to them.
- A receipt for a run with a dropped value cannot return the value. Only the
  fact that the run settled and its final state survive.
