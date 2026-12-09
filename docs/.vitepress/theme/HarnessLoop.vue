<script setup lang="ts">
import { useId } from "vue";
import Icon from "./Icon.vue";

const id = useId();
const layouts = [
  {
    name: "wide", viewBox: "0 0 760 245",
    agent: "translate(116 122)", file: "translate(380 122)", checker: "translate(644 122)",
    links: ["M168 122H323", "M435 122H589"],
    feedback: "M644 76V55Q644 42 631 42H129Q116 42 116 55V70",
  },
  {
    name: "compact", viewBox: "0 0 300 352",
    agent: "translate(76 62)", file: "translate(76 177)", checker: "translate(76 289)",
    links: ["M76 108V130", "M76 222V245"],
    feedback: "M33 289H20Q10 289 10 279V72Q10 62 20 62H29",
  },
] as const;
</script>

<template>
  <figure class="loop">
    <figcaption><Icon name="workflow" :size="17" /> How a repair runs</figcaption>
    <svg v-for="layout in layouts" :key="layout.name" :class="layout.name" :viewBox="layout.viewBox"
      role="img" :aria-labelledby="id + layout.name + '-title ' + id + layout.name + '-desc'">
      <title :id="id + layout.name + '-title'">From a failing test to a checked repair</title>
      <desc :id="id + layout.name + '-desc'">The agent edits a workspace file. The task contract checks the saved code. If a check fails and attempts remain, its output returns to the agent.</desc>
      <defs>
        <marker :id="id + layout.name + '-tip'" markerWidth="8" markerHeight="8" refX="6" refY="4" orient="auto" markerUnits="userSpaceOnUse">
          <path class="arrow" d="M1 1L6 4L1 7" />
        </marker>
        <marker :id="id + layout.name + '-retry'" markerWidth="8" markerHeight="8" refX="6" refY="4" orient="auto" markerUnits="userSpaceOnUse">
          <path class="arrow retry" d="M1 1L6 4L1 7" />
        </marker>
      </defs>

      <path v-for="leg in layout.links" :key="leg" class="wire" :d="leg" :marker-end="'url(#' + id + layout.name + '-tip)'" />
      <path class="feedback" :d="layout.feedback" :marker-end="'url(#' + id + layout.name + '-retry)'" />

      <g :transform="layout.agent">
        <circle class="halo" r="44" />
        <circle class="agent-body" r="35" />
        <g class="terminal">
          <path d="M-20-14H20V14H-20Z" />
          <path d="M-12-5L-6 0L-12 5M0 6H9" />
        </g>
      </g>
      <g :transform="layout.file" class="workspace">
        <path class="back-sheet" d="M-38-21L20-34L32 26L-26 39Z"/>
        <path class="mid-sheet" d="M-32-29L24-34L31 33L-25 38Z"/>
        <path class="front-sheet" d="M-25-36H16L29-23V34H-25Z"/>
        <path class="paper-marks" d="M16-36V-23H29M-15-16H0M-15-8H12M-15 0H5M-15 20H9"/>
        <path class="edit-line" d="M-18 10H18" />
        <path class="edit-mark" d="M-14 10H-8M-11 7V13M-4 10H12" />
      </g>
      <g :transform="layout.checker" class="checker">
        <path class="board-back" d="M-37-22L-29-31H29L37-23V27L29 35H-29L-37 27Z"/>
        <path class="board" d="M-37-27L-29-35H29L37-27V21L29 29H-29L-37 21Z"/>
        <path class="board-lines" d="M-20-17L-17-14L-11-20M-4-17H19M-20-4L-17-1L-11-7M-4-4H19M-20 9L-17 12L-11 6M-4 9H13" />
      </g>

      <g v-if="layout.name === 'wide'" text-anchor="middle">
        <text class="edge-label" x="245" y="111">read &amp; edit</text>
        <text class="edge-label" x="512" y="111">check file</text>
        <text class="node-label" x="116" y="193">Coding agent</text>
        <text class="detail" x="116" y="216">Chooses a tool</text>
        <text class="node-label" x="380" y="193">Workspace</text>
        <text class="detail mono" x="380" y="216">calendar.rs</text>
        <text class="node-label" x="644" y="193">Contract checker</text>
        <text class="detail" x="644" y="216">Tests the saved code</text>
      </g>
      <g v-else>
        <text class="node-label" x="132" y="60">Coding agent</text>
        <text class="detail" x="132" y="82">Chooses a tool</text>
        <text class="node-label" x="132" y="175">Workspace</text>
        <text class="detail mono" x="132" y="197">calendar.rs</text>
        <text class="node-label" x="132" y="287">Contract checker</text>
        <text class="detail" x="132" y="309">Tests the saved code</text>
      </g>
    </svg>
    <p class="retry-key"><span aria-hidden="true"></span> Failed checks return feedback while attempts remain.</p>
  </figure>
</template>

<style scoped>
.loop {
  --iris: #5b46ca;
  --iris-soft: #ede8ff;
  --jade: #177462;
  --jade-soft: #ddf4eb;
  --amber: #9b6210;
  --amber-soft: #fff0cf;
  --wire-color: color-mix(in srgb, var(--vp-c-text-1) 72%, var(--vp-c-bg));
  container-type: inline-size;
  margin: 22px 0 16px;
  overflow: hidden;
  border: 1px solid var(--vp-c-divider);
  border-radius: 22px;
  background: radial-gradient(circle at 14% 54%, color-mix(in srgb, var(--iris) 9%, transparent), transparent 40%), var(--vp-c-bg);
  box-shadow: 0 20px 50px -40px #453689;
}
.dark .loop {
  --iris: #b9a7ff;
  --iris-soft: #342d59;
  --jade: #7cd4b5;
  --jade-soft: #233f39;
  --amber: #f1bf70;
  --amber-soft: #463821;
}
figcaption {
  display: flex; align-items: center; gap: 8px; padding: 14px 18px;
  border-bottom: 1px solid var(--vp-c-divider);
  color: var(--vp-c-text-1); font-size: 14px; font-weight: 650;
}
figcaption :deep(svg) { color: var(--iris); }
.loop > svg {
  display: block; width: 100%; height: auto;
  background-image: radial-gradient(color-mix(in srgb, var(--iris) 20%, transparent) .75px, transparent .8px);
  background-size: 13px 13px;
}
.loop > .compact { display: none; }
.arrow, .wire, .feedback, .terminal, .paper-marks, .edit-mark, .board-lines {
  fill: none; stroke-width: 2.3; stroke-linecap: round; stroke-linejoin: round;
}
.arrow, .wire { stroke: var(--wire-color); }
.feedback, .retry { stroke: var(--iris); }
.feedback { stroke-dasharray: 4 6; }
.halo { fill: var(--iris-soft); stroke: var(--iris); stroke-opacity: .55; }
.agent-body { fill: #5440ba; stroke: #7c68dc; stroke-width: 2; }
.terminal { stroke: #fff; }
.workspace, .checker { stroke-width: 2; stroke-linejoin: round; }
.workspace { stroke: var(--jade); }
.back-sheet { fill: var(--jade); }
.mid-sheet, .edit-line { fill: var(--jade-soft); }
.front-sheet { fill: var(--vp-c-bg); }
.paper-marks { stroke-width: 1.8; stroke: var(--jade); }
.edit-line { fill: none; stroke: var(--jade-soft); stroke-width: 10; }
.edit-mark { stroke: var(--jade); stroke-width: 1.7; }
.checker { stroke: var(--amber); }
.board-back { fill: var(--amber); }
.board { fill: var(--amber-soft); }
.board-lines { stroke: var(--amber); stroke-width: 3; }
.node-label { fill: var(--vp-c-text-1); font: 650 19px var(--vp-font-family-base); }
.detail, .edge-label { fill: var(--vp-c-text-2); font: 14px var(--vp-font-family-base); }
.mono, .edge-label { font-family: var(--vp-font-family-mono); }
.edge-label { font-size: 13px; }
.loop .retry-key { display: flex; gap: 10px; align-items: center; margin: 0; padding: 12px 18px; border-top: 1px solid var(--vp-c-divider); font-size: 13px; line-height: 1.45; color: var(--vp-c-text-2); }
.retry-key span { flex: none; width: 24px; border-top: 2px dashed var(--iris); }
@container (max-width: 590px) {
  .loop > .wide { display: none; }
  .loop > .compact { display: block; max-height: 405px; }
}
</style>
