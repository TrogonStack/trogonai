---
title: The TrogonAI stack
description: Explore how TrogonAI models behavior, runs WebAssembly decisions, stores events, hosts sandbox workloads, and exports telemetry.
sidebar: false
aside: false
prev: false
next: false
pageClass: stack-page
---

<script setup>
import StackOverview from './.vitepress/theme/StackOverview.vue'
</script>

<StackOverview />

## From command to event

The [Scheduler](/product/scheduler) shows the Decider and JetStream path for a `PauseSchedule` command.

<ol class="stack-command-flow" role="list">
  <li>
    <strong>Replay</strong>
    <span>Rebuild the schedule’s state from its JetStream history.</span>
  </li>
  <li>
    <strong>Decide</strong>
    <span>For an active schedule, <code>PauseSchedule</code> returns <code>SchedulePaused</code>. This rule can run natively or in Wasm.</span>
  </li>
  <li>
    <strong>Append</strong>
    <span>Write <code>SchedulePaused</code> to JetStream so the next replay sees the pause.</span>
  </li>
</ol>

[Follow a Scheduler rule from Atlas to production](./journey.md) to see what the team checks before implementation, before release and in production.
