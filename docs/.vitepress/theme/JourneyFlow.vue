<script setup lang="ts">
import { withBase } from "vitepress";
import { onMounted, onUnmounted, ref } from "vue";
import JourneyConnector from "./JourneyConnector.vue";
import JourneyRuntime from "./JourneyRuntime.vue";
import { mountJourneyPlayback } from "./journeyPlayback";

const notesUrl = withBase("/architecture/scheduler-journey");
const flow = ref<HTMLElement>();
let dispose: (() => void) | undefined;
onMounted(() => {
  if (flow.value) dispose = mountJourneyPlayback(flow.value);
});
onUnmounted(() => dispose?.());
</script>

<template>
  <figure ref="flow" class="journey-flow" data-motion-root data-motion-mode="loop"
          aria-label="From the Atlas rule through verification, deployment and production feedback">
    <div class="cycle">
      <button type="button" data-motion-controls hidden aria-label="Pause animation"></button>
      <JourneyConnector shape="feedback" :phase="10" />
      <a class="rule" :href="`${notesUrl}#atlas`">
        <b>Trogon Atlas</b>
        <span>A removed schedule stays removed.</span>
      </a>
      <JourneyConnector shape="scatter" :phase="0" />
      <div class="parallel">
        <a :href="`${notesUrl}#verify-design`"><strong>Examples</strong><small>Resume after pause</small></a>
        <a :href="`${notesUrl}#verify-design`"><strong>State model</strong><small>Replay after removal</small></a>
        <a :href="`${notesUrl}#verify-design`"><strong>TLA+</strong><small>Competing writes</small></a>
      </div>
      <JourneyConnector shape="collect" :phase="40" />
      <a class="gather" :href="`${notesUrl}#verify-design`">
        <strong>Verification Platform · Design review</strong>
      </a>
      <JourneyConnector shape="board" :phase="80" />

      <div class="build">
        <span class="jump" id="release-decision" aria-hidden="true"></span>
        <div class="handoff">
          <a :href="`${notesUrl}#board`"><strong>Board</strong><small>Regression case</small></a>
          <JourneyConnector shape="across" :phase="30" />
          <a :href="`${notesUrl}#harness`"><strong>Harness + Sandbox</strong><small>Code and tests</small></a>
          <JourneyConnector shape="across" :phase="80" />
          <a :href="`${notesUrl}#decider`"><strong>Rust Decider</strong><small>Candidate revision</small></a>
        </div>
        <JourneyConnector shape="checks" :phase="30" />

        <div class="parallel">
          <a :href="`${notesUrl}#verify-implementation`">
            <strong>Lean</strong>
            <small>Replay proof</small>
          </a>
          <a :href="`${notesUrl}#verify-implementation`">
            <strong>Hydro</strong>
            <small>Command order</small>
          </a>
          <a :href="`${notesUrl}#verify-implementation`">
            <strong>JetStream</strong>
            <small>Reject stale writes</small>
          </a>
        </div>
        <JourneyConnector shape="collect" :phase="70" />
        <a class="gather" :href="`${notesUrl}#verify-implementation`">
          <strong>Verification Platform · Independent review</strong>
        </a>
      </div>
      <JourneyRuntime :notes-url="notesUrl" />
    </div>
  </figure>
</template>

<style scoped>
.journey-flow {
  scroll-margin-top: var(--vp-nav-height, 64px);
  --wire: color-mix(in srgb, var(--stack-muted) 65%, var(--stack-paper));
  --gutter: clamp(12px, 3%, 24px);
  container-type: inline-size;
  max-width: 52rem;
  margin: 24px auto;
  text-align: center;
  line-height: 1.32;
  font-size: 15px;
}

button:focus-visible,
.journey-flow :deep(a:focus-visible) {
  outline: 2px solid var(--stack-accent);
  outline-offset: 2px;
}

.journey-flow :deep(a) {
  display: grid;
  gap: 3px;
  align-content: center;
  font-weight: 400;
  color: var(--stack-ink);
  text-decoration: none;
}

.journey-flow :deep(a:hover) {
  text-decoration: underline;
  text-underline-offset: 3px;
}

.cycle, .build { position: relative; }
.cycle { margin-inline: var(--gutter); }

.rule, .handoff {
  padding-block: 10px;
  border-block: 1px solid var(--stack-rule);
}

.rule span {
  font: 400 clamp(19px, 3.6cqw, 27px)/1.18 "Iowan Old Style", Georgia, serif;
  letter-spacing: -0.025em;
}

.journey-flow :deep(small), b {
  font-size: 0.89em;
  color: var(--stack-muted);
}

b, .gather strong { color: var(--stack-accent); }

.journey-flow :deep(svg) {
  display: block;
  color: var(--wire);
  stroke: currentColor;
  fill: none;
}

.journey-flow :deep(.wire) { vector-effect: non-scaling-stroke; stroke-width: 1.4; }
.journey-flow :deep(.tips) { stroke: none; fill: currentColor; }
.journey-flow :deep(.branch) { height: 42px; width: 100%; }
.journey-flow :deep(.down) { width: 12px; height: 36px; margin-inline: auto; }

.parallel {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 10px;
}

.parallel a, .gather {
  padding: 9px 6px;
  border: 1px solid var(--stack-rule);
  border-radius: 6px;
}

.gather {
  width: 76%;
  margin-inline: auto;
  background: color-mix(in srgb, var(--stack-accent) 7%, var(--stack-paper));
}

.handoff {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr) 32px) minmax(0, 1fr);
  align-items: center;
}
.handoff .across { width: 100%; height: 12px; }

.cycle > svg.feedback {
  position: absolute;
  top: 16px;
  right: calc(-1 * var(--gutter));
  width: var(--gutter);
  height: calc(100% - 32px);
  pointer-events: none;
  overflow: visible;
}
.cycle > svg.feedback :deep(.wire) { stroke-dasharray: 4 4; }

.journey-flow :deep(.jump) { position: absolute; top: 0; }
.journey-flow :deep(.stream), button { display: none; }

@media screen and (prefers-reduced-motion: no-preference) {
  button:not([hidden]) {
    display: grid;
    place-items: center;
    position: absolute;
    inset: 0 auto auto 0;
    width: 44px;
    height: 44px;
    color: var(--stack-muted);
    border-radius: 50%;
  }
  button:hover { color: var(--stack-accent); }
  button::before {
    content: "";
    width: 10px;
    height: 13px;
    border-inline: 3px solid currentColor;
  }
  [data-motion-state="paused"] button::before {
    width: 0;
    height: 0;
    border: 7px solid transparent;
    border-left: 11px solid currentColor;
    border-right: 0;
  }

  .journey-flow:where([data-motion-state="playing"], [data-motion-state="paused"]) :deep(.stream) {
    display: inline;
    stroke: var(--stack-accent);
    stroke-linecap: round;
  }
  .journey-flow :deep(.stream.alternate), .cycle > svg.feedback :deep(.stream) {
    --spacing: 200;
  }
  .journey-flow:where([data-motion-state="playing"], [data-motion-state="paused"]) :deep(.stream path) {
    stroke-width: 7;
    stroke-dasharray: .01 calc(var(--spacing, 100) - .01);
    animation: journey-current 3.6s linear infinite;
  }
  .journey-flow :deep(.stream .trail) {
    --tail: 12;
    stroke-width: 4;
    stroke-dasharray: var(--tail) calc(var(--spacing, 100) - var(--tail));
    opacity: .42;
  }
  .journey-flow[data-motion-state="paused"] :deep(.stream path) { animation-play-state: paused; }
}

@keyframes journey-current {
  from { stroke-dashoffset: calc((var(--phase) + var(--tail, 0)) * 1px); }
  to { stroke-dashoffset: calc((var(--phase) + var(--tail, 0) - 200) * 1px); }
}

@container (max-width: 580px) {
  .cycle { font-size: 13px; }
  .gather { width: 96%; }
  .parallel { gap: 4px; }
  .parallel a { padding: 8px 3px; overflow-wrap: anywhere; }
  .handoff { grid-template-columns: repeat(2, minmax(0, 1fr) 16px) minmax(0, 1fr); }
  .handoff a { overflow-wrap: anywhere; }
  button:not([hidden]) { top: -4px; left: -6px; }
  .journey-flow :deep(.branch) { height: 34px; }
  .journey-flow :deep(.down) { height: 30px; }
  .journey-flow :deep(.branch .stream .signal) { stroke-width: 9; }
}

@media print {
  .journey-flow { break-inside: avoid; margin-block: 10px; }
}
</style>
