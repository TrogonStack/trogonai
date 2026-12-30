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
    note: JetStream stores schedule events and snapshots. Owner-scoped get and list requests return the next and last occurrence times.
  - name: Processor metrics and traces
    status: built
    note: The processor counts the changes it handled, the timers it set and cleared and its redeliveries, and traces each change.
  - name: Firing through NATS scheduled messages
    status: built
    note: The standalone T3 Code scheduler runs the processor and publishes due messages to JetStream.
  - name: Recurrence rules
    status: built
    note: The scheduler calculates the next due time and records each occurrence before delivery.
  - name: Postgres read model
    status: built
    note: The standalone scheduler answers get and list requests from Postgres when you select it. JetStream KV is the default.
  - name: Console screens
    status: built
    note: The local Console lists, creates, pauses, resumes and removes schedules in a running scheduler once you connect it. It shows sample data until then.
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

::: info Run a scheduler
[Run the T3 Code scheduler](../how-to/run-t3code-scheduler.md) to send
commands, query schedules and receive due messages over NATS. The application
that subscribes to those messages owns task execution.
[Connect the Console](../how-to/connect-console-to-scheduler.md) to manage
schedules from its screens.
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

The standalone service uses one active processor per tenant account and
delivers to exact NATS subjects. The schedule screens run in the local Console
only. A deployed Console does not serve them yet.

## Learn more

**Understand the design**

- [Decider Platform](/architecture/decider)
- [ADR#0045: Aggregate-Oriented Module Layout for Event-Sourced Services](../adr/0045-event-sourced-service-module-layout.md)
- [ADR#0057: Decider Command NATS Binding](../adr/0057-decider-command-nats-binding.md)
- [Scheduler library contract](/reference/scheduler)

**Check its behavior**

- [Verify scheduler decisions with Hydro](/how-to/verify-scheduler-with-hydro)
