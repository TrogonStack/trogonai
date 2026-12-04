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

<style scoped>
#from-command-to-event {
  padding-top: 0;
  border-top: 0;
  font-family: "Iowan Old Style", Georgia, serif;
  font-size: clamp(1.75rem, 3vw, 2.125rem);
  line-height: 1.2;
}

.stack-command-flow {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  padding: 0;
  border-bottom: 1px solid var(--stack-rule);
  list-style: none;
}

.stack-command-flow li {
  display: grid;
  align-content: start;
  gap: 0.375rem;
  margin: 0;
  padding: 1rem 1.125rem 1.25rem 0;
  border-top: 1px solid var(--stack-rule);
}

.stack-command-flow strong {
  color: var(--stack-ink);
  font-family: "Iowan Old Style", Georgia, serif;
  font-size: 1.375rem;
}

.stack-command-flow span {
  color: var(--stack-muted);
  font-size: 0.9375rem;
  line-height: 1.55;
}

@media (max-width: 767px) {
  .stack-command-flow {
    grid-template-columns: 1fr;
  }

  .stack-command-flow li {
    padding-right: 0;
  }
}
</style>
