<script setup lang="ts">
import { computed, ref, useId } from "vue";
import Icon from "./Icon.vue";
import { data as brandIcons } from "./brandIcons.data";

const scenarios = {
  active: { label: "Active grant", icon: "circle-check", outcome: "The relay receives sealed access, calls Linear and returns issue data to the agent." },
  revoked: { label: "Grant withdrawn", icon: "ban", outcome: "The broker refuses the withdrawn grant. Custody never reads the token and the relay stops before Linear." },
  lost: { label: "Reply lost", icon: "history", outcome: "Custody succeeded, but the sealed reply never reached the relay. The relay can recover the acquisition status." },
} as const;

type Scenario = keyof typeof scenarios;
const selected = ref<Scenario>("active");
const scenario = computed(() => scenarios[selected.value]);
const group = useId();

const actors = {
  agent: { name: "Agent", icon: "bot", tone: "data" },
  relay: { name: "HTTP relay", icon: "route", tone: "relay" },
  linear: { name: "Linear", icon: "globe", tone: "data" },
  broker: { name: "Broker", icon: "shield-check", tone: "access" },
  custody: { name: "Custody", icon: "vault", tone: "access" },
} as const;

type Actor = keyof typeof actors;
type Route = "lookup" | "data" | "provider" | "response" | "acquire" | "reply" | "read" | "sealed";
type Point = readonly [number, number];
type Node = readonly [Actor, number, number, number];
type Edge = readonly [Route, string, string?, Point?];

interface Layout {
  name: string;
  box: string;
  zone: readonly [number, number, number, number];
  zoneTitle: Point;
  nodes: Node[];
  edges: Edge[];
  stop: Point;
  lost: Point;
  lostReply: string;
}

const layouts: Layout[] = [
  {
    name: "wide", box: "0 0 744 330", zone: [126, 203, 492, 100], zoneTitle: [536, 224],
    nodes: [["agent", 84, 68, 130], ["relay", 372, 68, 154], ["linear", 660, 68, 130], ["broker", 266, 263, 136], ["custody", 502, 263, 140]],
    edges: [
      ["lookup", "M149 58 H293", "Issue lookup", [220, 48]], ["data", "M295 78 H151", "Issue data", [221, 99]],
      ["provider", "M449 58 H593", "GraphQL request", [521, 48]], ["response", "M595 78 H451", "Issue data", [522, 99]],
      ["acquire", "M344 93 V126 Q344 134 336 134 H239 Q231 134 231 142 V236", "Acquire", [194, 175]],
      ["reply", "M292 238 V173 Q292 165 300 165 H392 Q400 165 400 157 V95", "Sealed reply", [352, 188]],
      ["read", "M334 253 H430", "Read", [383, 242]], ["sealed", "M432 273 H336", "Sealed token", [383, 294]],
    ],
    stop: [348, 253], lost: [400, 128], lostReply: "M292 238 V173 Q292 165 300 165 H392 Q400 165 400 157 V128",
  },
  {
    name: "narrow", box: "0 0 306 387", zone: [6, 255, 294, 115], zoneTitle: [220, 278],
    nodes: [["agent", 150, 42, 114], ["relay", 79, 158, 128], ["linear", 250, 158, 104], ["broker", 75, 327, 114], ["custody", 233, 327, 110]],
    edges: [
      ["lookup", "M123 67 V80 Q123 87 116 87 H65 Q58 87 58 94 V131", "Lookup", [74, 79]],
      ["data", "M101 133 V114 Q101 107 108 107 H166 Q173 107 173 100 V69", "Issue data", [211, 101]],
      ["provider", "M143 151 H196", "POST", [170, 139]], ["response", "M198 169 H145"],
      ["acquire", "M66 183 V300", "Acquire", [60, 219]], ["reply", "M101 302 V185", "Sealed reply", [153, 235]],
      ["read", "M132 318 H176", "Read", [155, 307]], ["sealed", "M178 336 H134", "Token", [156, 357]],
    ],
    stop: [148, 318], lost: [101, 207], lostReply: "M101 302 V207",
  },
];

function isReached(route: Route) {
  if (selected.value === "active") return true;
  if (route === "lookup" || route === "acquire") return true;
  return selected.value === "lost" && (route === "read" || route === "sealed" || route === "reply");
}

function holdsAccess(route: Route) {
  return route === "reply" || route === "sealed" || route === "provider";
}
</script>

<template>
  <figure class="acquisition-map">
    <fieldset>
      <legend>Linear issue lookup</legend>
      <div class="choices">
        <label v-for="(option, key) in scenarios" :key="key">
          <input v-model="selected" type="radio" :name="group" :value="key" />
          <span>{{ option.label }}</span>
        </label>
      </div>
    </fieldset>
    <div v-for="map in layouts" :key="map.name" class="canvas">
      <svg :viewBox="map.box" class="network" :class="map.name" role="img" :aria-labelledby="group + map.name + 'title ' + group + map.name + 'desc'">
        <title :id="group + map.name + 'title'">Linear issue lookup with {{ scenario.label.toLowerCase() }}</title>
        <desc :id="group + map.name + 'desc'">The agent sends its lookup through the trusted HTTP relay. The relay asks the broker to check the grant and obtain access from custody. {{ scenario.outcome }}</desc>
        <defs>
          <marker v-for="tone in ['data', 'access', 'idle']" :id="group + map.name + tone" :key="tone" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto">
            <path d="M1 1 L9 5 L1 9 Z" :class="'tip ' + tone" />
          </marker>
        </defs>
        <rect class="zone" :x="map.zone[0]" :y="map.zone[1]" :width="map.zone[2]" :height="map.zone[3]" rx="16" />
        <text class="zone-title" :x="map.zoneTitle[0]" :y="map.zoneTitle[1]">Secrets service</text>
        <g v-for="[id, path, label, point] in map.edges" :key="id" :class="[holdsAccess(id) ? 'access' : 'data', { idle: !isReached(id), interrupted: id === 'reply' && selected === 'lost' }]">
          <path :d="id === 'reply' && selected === 'lost' ? map.lostReply : path" class="wire" :marker-end="'url(#' + group + map.name + (!isReached(id) ? 'idle' : holdsAccess(id) ? 'access' : 'data') + ')'" />
          <text v-if="label && point" :x="point[0]" :y="point[1]" :class="['wire-label', { 'left-label': map.name === 'narrow' && id === 'acquire' }]">{{ label }}</text>
        </g>
        <g v-for="[id, x, y, width] in map.nodes" :key="id" :transform="'translate(' + (x - width / 2) + ' ' + (y - 24) + ')'" :class="['node', actors[id].tone, { inactive: (id === 'linear' && selected !== 'active') || (id === 'custody' && selected === 'revoked') }]">
          <rect class="plate" :width="width" height="48" rx="12" />
          <rect class="glyph-bg" x="8" y="8" width="32" height="32" rx="9" />
          <svg v-if="id === 'linear'" x="14" y="14" width="20" height="20" viewBox="0 0 24 24" aria-hidden="true">
            <path :d="brandIcons.linear.path" fill="currentColor" />
          </svg>
          <Icon v-else :name="actors[id].icon" :size="20" x="14" y="14" />
          <text class="actor-name" x="46" y="29">{{ actors[id].name }}</text>
        </g>
        <g v-if="selected !== 'active'" class="break" :transform="'translate(' + (selected === 'lost' ? map.lost : map.stop).join(' ') + ')'">
          <circle r="8.5" /><path d="m-3 -3 6 6 m0 -6 -6 6" />
        </g>
      </svg>
    </div>
    <div class="key" aria-label="Connection key">
      <span><i class="sample data" />Request or data</span>
      <span><i class="sample access" />Carries access</span>
      <span v-if="selected !== 'active'"><i class="sample idle" />Unreached</span>
    </div>
    <figcaption aria-live="polite"><Icon :name="scenario.icon" :size="18" />{{ scenario.outcome }}</figcaption>
  </figure>
</template>

<style scoped>
.acquisition-map {
  --data: #246d79;
  --access: #9d3869;
  --idle: #98a0aa;
  --stop: #ab391a;
  --relay: #5441b6;
  container-type: inline-size;
  margin: 16px 0;
  border: 1px solid var(--vp-c-divider);
  border-radius: 22px;
  overflow: hidden;
  background: var(--vp-c-bg);
  box-shadow: 0 14px 38px -30px var(--access);
}
.dark .acquisition-map { --data: #73cacf; --access: #ef9ac2; --relay: #c2b5ff; --idle: #78808e; --stop: #ffae93; }
fieldset { min-width: 0; margin: 0; padding: 14px 16px; border: 0; border-bottom: 1px solid var(--vp-c-divider); }
legend { float: left; margin: 4px 14px 4px 0; padding: 0; font-size: 14px; font-weight: 650; color: var(--vp-c-text-1); }
.choices, .key, .key span, figcaption { display: flex; align-items: center; flex-wrap: wrap; gap: 6px; }
label { position: relative; cursor: pointer; }
label span { display: block; padding: 4px 10px; border: 1px solid var(--vp-c-divider); border-radius: 7px; font-size: 13px; line-height: 19px; color: var(--vp-c-text-2); }
label input { position: absolute; inset: 0; width: 100%; height: 100%; opacity: 0; margin: 0; cursor: pointer; }
label input:checked + span { background: var(--vp-c-text-1); color: var(--vp-c-bg); border-color: var(--vp-c-text-1); }
label input:focus-visible + span { outline: 2px solid var(--vp-c-brand-1); outline-offset: 2px; }
.canvas { background-color: var(--vp-c-bg-soft); background-image: radial-gradient(color-mix(in srgb, var(--vp-c-text-2) 17%, transparent) .8px, transparent .8px); background-size: 14px 14px; }
.network { display: block; width: 100%; height: auto; }
.narrow { display: none; }
.zone { fill: color-mix(in srgb, var(--access) 5%, var(--vp-c-bg)); stroke: color-mix(in srgb, var(--access) 60%, transparent); stroke-dasharray: 4 4; }
.zone-title, .wire-label { font-size: 13px; text-anchor: middle; font-weight: 550; }
.zone-title { fill: var(--access); font-weight: 700; }
.data { color: var(--data); }
.access { color: var(--access); }
.relay { color: var(--relay); }
.idle, .inactive { color: var(--idle); }
.wire, .break path { fill: none; stroke: currentColor; stroke-width: 2; }
.wire-label { fill: var(--vp-c-text-2); }
.left-label { text-anchor: end; }
.tip, .glyph-bg { fill: currentColor; }
.glyph-bg { fill-opacity: .13; }
.plate { fill: var(--vp-c-bg); stroke: color-mix(in srgb, currentColor 55%, var(--vp-c-divider)); stroke-width: 1.4; }
.relay .plate { fill: color-mix(in srgb, var(--relay) 7%, var(--vp-c-bg)); stroke: var(--relay); stroke-width: 2; }
.actor-name { fill: var(--vp-c-text-1); font-size: 15px; font-weight: 650; }
.inactive .actor-name, .idle .wire-label { fill: var(--vp-c-text-2); }
.idle .wire, .interrupted .wire { stroke-dasharray: 4 5; }
.break { color: var(--stop); }
.break circle { fill: var(--vp-c-bg); stroke: currentColor; stroke-width: 2; }
.key { gap: 4px 14px; padding: 8px 16px; border-top: 1px solid var(--vp-c-divider); color: var(--vp-c-text-2); font-size: 12px; }
.sample { width: 17px; height: 0; border-top: 2px solid currentColor; }
.sample.idle { border-top-style: dashed; }
figcaption { flex-wrap: nowrap; gap: 9px; margin: 0; padding: 12px 16px; background: var(--vp-c-bg-soft); color: var(--vp-c-text-1); font-size: 14px; line-height: 1.5; }
figcaption :deep(svg) { color: var(--access); }
@container (max-width: 570px) {
  legend { float: none; padding-top: 10px; }
  fieldset { padding: 0 12px 12px; }
  .choices { gap: 4px; }
  label span { padding-inline: 6px; }
  .wide { display: none; }
  .narrow { display: block; max-height: 445px; }
}
</style>
