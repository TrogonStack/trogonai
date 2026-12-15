---
title: Scheduler
aside: false
pageClass: wide-page
product:
  name: Scheduler
  tagline: Send a message at a set time or on a repeating rule, without running a timer yourself.
  order: 7
  status: in_progress
  icon: calendar-clock
  color: "#65A30D"
guarantees:
  - icon: copy
    title: Safe to retry
    text: Retry a command with the same UUID and request to recover its original acceptance from the schedule log.
  - icon: list-checks
    title: Changes apply in order
    text: Changes to one schedule are applied one at a time, so a pause never overtakes the create it follows. Other schedules keep moving.
  - icon: history
    title: Nothing is rewritten
    text: Every change is an event in the schedule's log, and removing a schedule keeps its history. The scheduler refuses to start on a log that could drop events.
  - icon: pin
    title: A definition stays put
    text: Pause, resume and remove only change whether a schedule runs. When, where and what it sends never change.
  - icon: ban
    title: Removed is final
    text: A removed schedule stops firing, and its id is never handed to a new schedule.
  - icon: hourglass
    title: Detect late runs
    text: Set a catch-up window to receive overdue occurrences with an expiry flag. Your consumer decides whether the work should still run.
  - icon: route
    title: One exact destination
    text: A schedule delivers to one exact subject, never a wildcard and never one of the scheduler's own subjects.
progress:
  - name: Schedule commands, events and state
    status: built
    note: Protobuf schemas define every command, event and state a schedule can have.
  - name: Create, pause, resume and remove
    status: built
    note: The decision logic runs natively and as a WebAssembly module, and tests check that both give the same answers.
  - name: Schedule log and read model
    status: built
    note: Changes are stored as events on NATS JetStream with snapshots, and a view answers get and list. Available as a library.
  - name: Processor metrics and traces
    status: built
    note: The processor counts the changes it handled, the timers it set and cleared and its redeliveries, and traces each change.
  - name: Firing through NATS scheduled messages
    status: in_progress
    note: JetStream tests cover delivery and redelivery for every schedule kind. Running the processor requires a host.
  - name: Recurrence rules
    status: in_progress
    note: The scheduler works out each next occurrence and records it when it fires. Written and tested, with nothing running it yet.
  - name: Postgres read model
    status: in_progress
    note: An optional view stored in Postgres exists behind a build flag. Nothing selects it yet.
  - name: Console screens
    status: in_progress
    note: Screens to list, create, pause, resume and remove schedules exist, running against a stand-in backend.
  - name: Commands over the network
    status: built
    note: The optional command host accepts create, pause, resume and remove over NATS request/reply.
  - name: Authorization
    status: built
    note: Within a tenant account, commands and scoped queries use the owner's schedule ID prefix. The host supplies subject permissions.
---

<ProductHeader />

A schedule says when to send, where to send and what to send. When its time
comes, the message is published on the NATS subject you named, and anything
subscribed to that subject receives it.

::: info In progress, not running yet
The scheduling logic is written and tested, but no service runs it yet, so
there is nothing to call today. [Where it stands](#where-it-stands) has the
detail.
:::

## Four ways to say when

Pick the timing rule that fits the job. A schedule uses exactly one.

<ScheduleStrategies />

## From a schedule to a message

The scheduler records the next occurrence and asks NATS to wake it at that
instant. When the wakeup arrives, the scheduler records the occurrence before
sending your message. Use the schedule ID and occurrence sequence together to
recognize a redelivery.

<ScheduleFlow />

## Pause, resume, remove

A schedule moves through a few explicit states, and each state says whether it
still fires.

<ScheduleLifecycle />

## What we promise

<FeatureGrid :items="$frontmatter.guarantees" />

## Where it stands

<BuildProgress :items="$frontmatter.progress" />

No service runs the scheduler yet, and the processor expects a single active
instance. A NATS subject is the only delivery target.

## Learn more

**Understand the design**

- [Decider Platform](/architecture/decider)
- [ADR#0045: Aggregate-Oriented Module Layout for Event-Sourced Services](../adr/0045-event-sourced-service-module-layout.md)
- [ADR#0057: Decider Command NATS Binding](../adr/0057-decider-command-nats-binding.md)
- [Scheduler library contract](/reference/scheduler)

**Check its behavior**

- [Verify scheduler decisions with Hydro](/how-to/verify-scheduler-with-hydro)
