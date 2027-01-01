---
title: How the Scheduler handles a late Resume
description: Follow the Scheduler rule from an Atlas example to Rust code, verification, deployment and production traces.
sidebar: false
aside: false
prev: false
next: false
pageClass: stack-page
---

# How the Scheduler handles a late Resume

[Back to the diagram](../journey.md)

You remove a weekly report on your laptop while your phone is offline. This example shows how the team would check that a delayed request from the phone can’t restart the report.

## Model the customer’s decision {#atlas}

In [Trogon Atlas](https://github.com/TrogonStack/atlas), the team connects the **Remove** button to `RemoveSchedule` and the resulting `ScheduleRemoved` event. A second screen shows the phone, still offline with a **Resume** request waiting to go out.

**A removed schedule must stay removed**, even after the service restarts. This rule covers the same schedule. The team still needs to decide what happens to a report already being processed.

## Check the design before writing code {#verify-design}

What if the phone reconnects just **before** you remove the report?

<ol class="stack-command-flow" role="list">
  <li>
    <strong>Given</strong>
    <span>The phone asks to resume a paused report. The service reads the schedule and prepares to save the change.</span>
  </li>
  <li>
    <strong>When</strong>
    <span>The laptop removes the schedule before the service can save the phone’s change.</span>
  </li>
  <li>
    <strong>Then</strong>
    <span>The older write must fail. Reading the history again must show that the schedule is still removed.</span>
  </li>
</ol>

In the proposed TLA+ model, two writers each get one read and one write on the same schedule. The model checker explores the possible orderings. Without a check for intervening changes, the old write can slip through.

The proposed Verification Platform brings the examples, replay rule and model results together for design review. A disagreement about the intended behavior goes back to Atlas.

## Turn the counterexample into a task {#board}

**Stop a late resume from undoing removal, and keep a normal resume working.** The team attaches the failing sequence and the expected results from Atlas to a [TrogonAI Board issue](/product/board#handoff-heading).

## Reproduce the failure in a sandbox {#harness}

[TrogonAI Harness](/product/harness) gives the coding agent tools, permissions and a test to satisfy. [Sandbox](/product/sandbox) supplies an isolated workspace. The agent writes a regression test, implements the rule and returns the patch and repeatable tests to Board for review.

## Implement the rule in Trogon Decider {#decider}

The [Scheduler](/product/scheduler) receives `ResumeSchedule` from the phone. The same request can produce different results depending on what happened on the laptop.

<ol class="stack-command-flow" role="list">
  <li>
    <strong>Replay</strong>
    <span>Rebuild the schedule from its JetStream history. The laptop’s <code>ScheduleRemoved</code> event marks it deleted.</span>
  </li>
  <li>
    <strong>Decide</strong>
    <span>For a removed schedule, the runtime returns <code>DecisionError::Terminal { state, reason: ScheduleTerminalReason::Removed }</code> inside <code>CommandError::Decision</code> before calling the decider. For a paused, unfinished schedule the decider proposes <code>ScheduleResumed</code>.</span>
  </li>
  <li>
    <strong>Append</strong>
    <span>A refusal writes nothing. For a proposed event, <code>StreamUnchanged</code> requires the store to reject a write based on stale history.</span>
  </li>
</ol>

[Read the removal command](https://github.com/TrogonStack/trogonai/blob/5f11243f3a301e1ea61edf9d387f42cd82e8eef1/rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/remove_schedule.rs#L41-L63) · [Follow replay](https://github.com/TrogonStack/trogonai/blob/5f11243f3a301e1ea61edf9d387f42cd82e8eef1/rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/state.rs#L126-L146) · [Inspect the resume decision](https://github.com/TrogonStack/trogonai/blob/5f11243f3a301e1ea61edf9d387f42cd82e8eef1/rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/resume_schedule.rs#L45-L74)

## Check the implementation before release {#verify-implementation}

Independent checks run against the same revision.

- [Lean](https://github.com/TrogonStack/trogonai/blob/5f11243f3a301e1ea61edf9d387f42cd82e8eef1/projects/scheduler-proof/README.md) checks that removal survives any finite replay suffix in a model extracted from Rust. It also checks the valid paused case.
- [TLA+](https://github.com/TrogonStack/trogonai/blob/5f11243f3a301e1ea61edf9d387f42cd82e8eef1/tlaworkspace/decider-store/DeciderStore.tla) checks competing writes in a bounded model of the store. The earlier laptop and phone exercise is a proposed extension.
- [Hydro](/how-to/verify-scheduler-with-hydro) tries different command orders against the actual Rust decisions locally, without a broker.
- [Live JetStream tests](https://github.com/TrogonStack/trogonai/blob/5f11243f3a301e1ea61edf9d387f42cd82e8eef1/projects/decider-store-contract/README.md) exercise the store. The exact Scheduler race still needs a live test that replays the resulting history.

The proposed Verification Platform would gather results for the same revision and report which requirements they cover.

- **Missing test.** The platform offers eligible work within the approved budget. A separate checker reruns the submission.
- **Race reproduced.** The reviewer sends the failing sequence to Board. The agent fixes the code and submits a new revision.
- **Required checks pass.** An independent reviewer decides which guarantees to publish for reuse. The release owner still decides whether to deploy.

If the storage adapter changes later, the team rechecks that path and can keep a proof whose inputs and assumptions still hold.

## Deploy the reviewed Decider {#deployment}

The Lean proof covers the replay rule under the model’s assumptions. In the proposed release process, the release owner matches a build’s digest to the reviewed revision and its test results before approving deployment.

### Ship a WebAssembly component {#wasm-decider}

1. **Build the module.** [`trogon-schedules-decider`](https://github.com/TrogonStack/trogonai/blob/5f11243f3a301e1ea61edf9d387f42cd82e8eef1/rsworkspace/wasm-components/trogon-schedules-decider/src/lib.rs#L10-L39) packages Create, Pause, Remove and Resume together. The example module identifies itself as `scheduler.schedules@0.1.0`.
1. **Check the build.** [`decider-publish`](https://github.com/TrogonStack/trogonai/blob/5f11243f3a301e1ea61edf9d387f42cd82e8eef1/rsworkspace/cli/trogon-decider-publish/src/lib.rs#L38-L63) runs the [Scheduler test suite](https://github.com/TrogonStack/trogonai/blob/5f11243f3a301e1ea61edf9d387f42cd82e8eef1/rsworkspace/cli/trogon-decider-test/schedules.yaml). Every declared command needs a passing example. Wasmtime must also be able to load the component. Either failure stops publication.
1. **Publish the bytes.** The publisher reads the name and version from the component and writes it to JetStream Object Store. The example key is `scheduler.schedules/0.1.0` in the default `DECIDER_MODULES` bucket. Running hosts still serve their current versions.
1. **Start the host with that version.** The operator configures the [TrogonAI Decider host](https://github.com/TrogonStack/trogonai/blob/5f11243f3a301e1ea61edf9d387f42cd82e8eef1/rsworkspace/crates/decider/trogon-decider-nats-server/src/runtime.rs#L178-L216) with the module reference. At startup it fetches the bytes, loads them in Wasmtime and [checks the declared name and version](https://github.com/TrogonStack/trogonai/blob/5f11243f3a301e1ea61edf9d387f42cd82e8eef1/rsworkspace/crates/decider/trogon-decider-nats-server/src/runtime.rs#L482-L511). A mismatch stops startup. Once ready, the host routes incoming NATS commands to the module.

### Ship the native Scheduler instead {#native-decider}

The [`t3code-scheduler` binary](https://github.com/TrogonStack/trogonai/blob/5f11243f3a301e1ea61edf9d387f42cd82e8eef1/rsworkspace/crates/scheduler/t3code-scheduler/src/main.rs#L44-L64) embeds the same Rust decisions. Test the built service against the Atlas examples. After approval, stop the old process and start its replacement. [Only one instance runs at a time](/how-to/run-t3code-scheduler#start-the-service). It acquires the JetStream lease and rebuilds its read model. On Kubernetes, the proposed deployment uses one replica and the `Recreate` strategy.

### Check the deployed version {#check-deployment}

Send `ResumeSchedule` through the deployed command endpoint for two disposable schedules. Check the event history for each. The removed schedule must refuse the request and append nothing. The paused, unfinished schedule must append exactly one `ScheduleResumed`.

If either result is wrong, halt the rollout. Restore the previous module reference or binary only if it can read the events already written. Use a fresh version for each release and retain the previous build because [publishing the same reference overwrites it](https://github.com/TrogonStack/trogonai/blob/5f11243f3a301e1ea61edf9d387f42cd82e8eef1/rsworkspace/cli/trogon-decider-publish/tests/gate.rs#L120-L138). Keep the event history intact.

### Where does the weekly report run? {#runtime}

For each command, the [Decider runtime](/architecture/decider) replays the schedule from JetStream, calls the Decider and checks the write condition. The Scheduler handles timers and delivery separately.

When a different, active report comes due, the [Scheduler publishes a message](/product/scheduler#from-a-schedule-to-a-message) over NATS. The report service recognizes duplicate deliveries by schedule ID and occurrence sequence. For a new occurrence it asks TrogonAI Sandbox for a lease to run the report.

**On wasmCloud**, the report service supplies the data and explicitly requests the [wasmCloud provider](/architecture/sandbox/wasmcloud-provider). The worker runs a [WASI command component](/how-to/sandbox/wasmcloud-worker) once on a wasmCloud v2 host and captures the formatted report from standard output. The Decider runs separately.

**On Kubernetes**, the [Sandbox worker](/reference/sandbox-providers#k8s_micro_vm) creates a Job and Pod for the lease. A report that needs a container image and a working directory can run here.

## Trace production behavior back to Atlas {#production}

When the phone reconnects, the native Scheduler [returns `SCHEDULE_DELETED`](https://github.com/TrogonStack/trogonai/blob/5f11243f3a301e1ea61edf9d387f42cd82e8eef1/rsworkspace/crates/scheduler/trogon-scheduler/src/command_host/refusal.rs#L40-L50). The team compares the [OpenTelemetry trace](/architecture/opentelemetry-transport-context) with the event history. No new event appears. That observation covers one request.

For the active report, the team can match the NATS delivery to the occurrence and [trace the lease](/how-to/sandbox/observability#follow-a-lease-with-its-correlation-id) from broker to worker. The report service records the result.

If the removed report comes back, the team can trace the request to the deployed build, compare it with the [Scheduler contract](/reference/scheduler), add the failing sequence to [Atlas](#atlas) and reopen the [Board issue](#board).

[Return to the diagram](../journey.md) · [Explore the TrogonAI stack](../stack.md)
