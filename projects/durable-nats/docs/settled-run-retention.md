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

A create for a child or journal entry of an evicted run, meaning one
whose `workflow:parent` tag or ID prefix names the run, answers 410 and does not
start anything. Only the root has a receipt, so children are refused by their
owner rather than remembered one by one.

`task.fulfill` for an evicted run answers 409, as it did once the run settled.
Every other request that names an evicted ID answers as for an unknown ID.

Evicted runs are gone from `promise.search`, `run.inspect`, and run listings.
Only the requests in the table above keep answering, through the root receipt.

The receipt TTL starts at eviction. The engine checks expiry before answering
each request, even on an idle origin. Older receipts without an eviction
timestamp use the settlement time. The count limit and payload pressure can
remove receipts sooner, oldest settlement first. After the receipt expires or
is removed, `promise.create` can start a new run with the same ID.

## Configuration

These options apply to `serve`, `connect-serve`, and `dev`.

| Option | Default | Meaning |
| --- | --- | --- |
| `--settled-run-retention` | `5m` | How long a settled root run stays in origin state. `0s` keeps settled runs forever and turns eviction off. |
| `--receipt-ttl` | `24h` | How long after eviction a receipt answers repeated requests. `0s` keeps receipts until the count limit drops them. |
| `--max-receipts` | `512` | Most receipts one origin keeps. |

The `5m` default comes from these flags. A process that never installs a
policy, such as a program embedding the library, does not evict.

A receipt keeps tags and value only while they serialize to 512 bytes or fewer.

Choose a window longer than the longest time a caller waits for a result after
a run settles. The TypeScript SDK waits up to one minute by default. The
receipt covers a caller that arrives later, as long as the value was small.

## Not covered

- Actor invocation records, including inputs and results, are not evicted. See
  [durable actors](durable-actors.md).
- Runs with a cancellation or compensation record are left untouched, along
  with their acknowledgement and reconciliation evidence. They keep their
  promises, tasks, and records exactly as [cancellation](cancellation.md)
  describes, and the retention window does not apply to them.
- A receipt for a run with a dropped value cannot return the value. Only the
  fact that the run settled and its final state survive.
