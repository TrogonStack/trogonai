---
number: "0113"
slug: scheduler-recurrence-and-jetstream-wakeups
status: draft
date: 2026-12-14
---

# ADR#0113: Trogon Plans Occurrences and JetStream Provides One-Shot Timers

## Context

A schedule can fire late. Consumers need to know which occurrence a delivery
represents, when it was due and whether it exceeded its catch-up window.
The schedule history and the next run shown to the user need to agree with
those deliveries, even after a broker outage.

JetStream supports one-shot `@at` timers and recurring `@every` and cron
timers. We considered using recurring timers to wake Trogon internally
and letting Trogon handle recording, expiry and delivery. This would save
the work of arming a timer after each occurrence.

The difficulty is recovery. When several firings are overdue, NATS Server
2.14.2 fires once and skips ahead. For
[`@every`](https://github.com/nats-io/nats-server/blob/v2.14.2/server/scheduler.go#L326-L345)
it can calculate the next firing from recovery time.
[Cron](https://github.com/nats-io/nats-server/blob/v2.14.2/server/scheduler.go#L362-L375)
keeps calendar alignment but also skips missed firings. A recurring wakeup
would still leave Trogon responsible for reconstructing missed occurrences
and reconciling its next due time with the broker's.

## Decision

Trogon owns recurrence for `At`, `Every`, `Cron` and `RRule`. JetStream owns
the durable timer for the next planned occurrence.

- The scheduler **MUST** persist the intended time of the next occurrence
  and arm a native JetStream `@at` wakeup for that time on an internal subject.
- The scheduler **MUST** match the wakeup to the pending occurrence before
  recording it. A stale or repeated wakeup **MUST NOT** advance the schedule.
- Before dispatch, the scheduler **MUST** record the intended time, the
  schedule's occurrence sequence and the expiry decision. Delivery retries
  **MUST** preserve those values.
- For an active recurring schedule, the scheduler **MUST** calculate the
  successor from the previous intended time. Processing delays and retries
  **MUST NOT** shift the cadence.
- An `Every` schedule **MAY** carry a `starts_at` anchor. Its occurrences are
  `starts_at + k * every` for `k >= 0`, and the first planned occurrence is the
  earliest slot not before the schedule's creation. Without an anchor, the
  cadence starts at creation. The scheduler **MUST NOT** invent slots from
  before creation.

### Recovery example

An active five-minute interval last fired at 10:00 UTC. JetStream goes down
at 10:02 and returns at 10:17. The schedule has a ten-minute catch-up window.
If Trogon records the overdue occurrences at 10:17, it handles them in order.

| Intended time | Lateness | Delivery |
| --- | --- | --- |
| 10:05 | 12 minutes | Marked expired |
| 10:10 | 7 minutes | Within window |
| 10:15 | 2 minutes | Within window |

The next occurrence is due at 10:20. A native `@every 5m` timer that
restarts its interval at 10:17 would next wake Trogon around 10:22.

## Consequences

All schedule kinds use the same recording and recovery rules. JetStream
waits for the next due time without an application polling loop. Consumers
can deduplicate deliveries by schedule ID and occurrence sequence.

Recording, dispatch and arming the next timer depend on a running scheduler
processor. Each occurrence adds an event write and each successor
requires a timer publish. After a long outage, catch-up can produce a burst
of deliveries, including expired ones. Consumers decide how to handle them.

See the [scheduler library contract](../reference/scheduler.md) for delivery
headers, expiry rules and stream requirements.
