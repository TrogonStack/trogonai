<script setup lang="ts">
import { computed, ref, useId } from "vue";
import { withBase } from "vitepress";
import Icon from "./Icon.vue";

const surfaces = [
  { name: "Rust", icon: "code", entry: "System::builder()", detail: "Supply a model provider and a read-only workspace. Open a session and drive the turn in your Rust application.", link: "/how-to/harness/use-the-rust-sdk", action: "Use the Rust SDK" },
  { name: "Wasm", icon: "package", entry: "agent.open", detail: "Instantiate the embed component with Wasmtime. The session streams typed events and the host supplies tools and provider access.", link: "/how-to/harness/embed-session", action: "Embed a Wasm session" },
  { name: "Terminal", icon: "terminal", entry: "trogonai-tui", detail: "Follow a turn in the terminal and answer permission requests as they arrive.", link: "/reference/harness/release#artifacts", action: "Native binaries" },
  { name: "CI", icon: "workflow", entry: "trogonai-agent ask --json", detail: "Set permissions before the run. Read the exit code and tool results from one JSON object.", link: "/reference/harness/headless-output", action: "Headless output" },
  { name: "Editor", icon: "panel-right-open", entry: "trogonai-agent acp", detail: "Send prompts, follow tool calls and respond to permission requests from an ACP client.", link: "/reference/harness/protocols#acp-trogonai-is-the-agent", action: "Editor protocol" },
] as const;

const active = ref(0);
const selected = computed(() => surfaces[active.value]);
const group = useId();
const targets = computed(() => {
  switch (selected.value.name) {
    case "Rust":
      return [
        { label: "App provider", icon: "network", url: "/how-to/harness/use-the-rust-sdk" },
        { label: "Read-only tools", icon: "file-lock-2", url: "/architecture/harness/security-boundaries" },
      ];
    case "Wasm":
      return [
        { label: "Provider service", icon: "network", url: "/reference/harness/embedding#commands-and-ownership" },
        { label: "Host grants", icon: "plug", url: "/reference/harness/component-delivery#required-grants" },
      ];
    default:
      return [
        { label: "Model provider", icon: "network", url: "/reference/harness/protocols#model-providers-trogonai-is-the-client" },
        { label: "Workspace tools", icon: "wrench", url: "/reference/harness/protocols#mcp-trogonai-is-the-client" },
      ];
  }
});
</script>

<template>
  <figure class="interfaces" aria-label="Ways to run a Harness session">
    <div class="map">
      <fieldset class="sources">
        <legend class="sr-only">Choose how to run the agent</legend>
        <label v-for="(surface, index) in surfaces" :key="surface.name" :class="{ chosen: active === index }">
          <input v-model="active" :name="group" type="radio" :value="index" />
          <Icon :name="surface.icon" :size="16" /><span>{{ surface.name }}</span>
        </label>
      </fieldset>

      <svg class="routes incoming wide" viewBox="0 0 100 200" preserveAspectRatio="none" aria-hidden="true">
        <path v-for="(_, i) in surfaces" :key="i" :data-active="active === i"
          :d="`M0 ${20 + 40 * i} C 48 ${20 + 40 * i}, 55 100, 100 100`" />
      </svg>
      <svg class="routes incoming narrow" viewBox="0 0 200 40" preserveAspectRatio="none" aria-hidden="true">
        <path v-for="(_, i) in surfaces" :key="i" :data-active="active === i"
          :d="`M${20 + 40 * i} 0 C ${20 + 40 * i} 23, 100 13, 100 40`" />
      </svg>

      <div class="session"><Icon name="layers" :size="26" /><strong>Agent session</strong></div>

      <svg class="routes outgoing wide" viewBox="0 0 100 160" preserveAspectRatio="none" aria-hidden="true">
        <path d="M0 80 C45 80 55 48 100 48 M0 80 C45 80 55 112 100 112" />
      </svg>
      <svg class="routes outgoing narrow" viewBox="0 0 160 40" preserveAspectRatio="none" aria-hidden="true">
        <path d="M80 0 C80 27 40 14 40 40 M80 0 C80 27 120 14 120 40" />
      </svg>

      <div class="targets">
        <a v-for="target in targets" :key="target.label" :href="withBase(target.url)">
          <Icon :name="target.icon" :size="16" /><span>{{ target.label }}</span>
        </a>
      </div>
    </div>
    <figcaption aria-live="polite" aria-atomic="true">
      <div><code>{{ selected.entry }}</code><p>{{ selected.detail }}</p></div>
      <a :href="withBase(selected.link)">{{ selected.action }} <Icon name="arrow-right" :size="14" /></a>
    </figcaption>
  </figure>
</template>

<style scoped>
.interfaces {
  --accent: color-mix(in srgb, #7657ed 65%, var(--vp-c-text-1));
  --wire: color-mix(in srgb, var(--accent) 37%, var(--vp-c-divider));
  container-type: inline-size;
  margin: 18px 0;
  border: 1px solid var(--vp-c-divider);
  border-radius: 16px;
  background: var(--vp-c-bg);
  overflow: hidden;
}
.map {
  display: grid;
  grid-template-columns: minmax(96px, 1fr) minmax(24px, .6fr) auto minmax(24px, .6fr) minmax(136px, 1.25fr);
  align-items: center;
  padding: 24px clamp(16px, 4%, 44px);
  background: radial-gradient(ellipse at 48% 50%, var(--vp-c-brand-soft), transparent 58%), var(--vp-c-bg-soft);
}
.sources, .targets { display: grid; min-width: 0; margin: 0; padding: 0; border: 0; }
.sources { grid-template-rows: repeat(5, 40px); align-items: center; }
.sources label, .targets a {
  display: flex; align-items: center; gap: 8px; position: relative;
  min-width: 0; min-height: 32px; padding: 4px 12px;
  border: 1px solid var(--vp-c-divider); border-radius: 7px;
  background: var(--vp-c-bg); font-size: 13px; font-weight: 560; line-height: 1.35;
}
.sources label { cursor: pointer; }
.sources label.chosen { color: var(--accent); border-color: var(--accent); box-shadow: inset 3px 0 0 var(--accent); }
.sources input { position: absolute; inset: 0; width: 100%; height: 100%; margin: 0; opacity: 0; cursor: pointer; }
.sources label:focus-within, .targets a:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
.routes { width: 100%; height: 160px; }
.routes path { fill: none; stroke: var(--wire); stroke-width: 1.5; vector-effect: non-scaling-stroke; }
.incoming.wide { height: 200px; }
.incoming path[data-active="true"] { stroke: var(--accent); stroke-width: 3; }
.narrow { display: none; }
.session {
  display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 8px;
  justify-self: center; width: 120px; min-height: 96px; border: 1px solid var(--accent); border-radius: 15px;
  color: var(--accent); background: var(--vp-c-bg);
  box-shadow: 0 0 0 4px var(--vp-c-brand-soft), 0 6px 16px -11px var(--accent);
}
.session strong { color: var(--vp-c-text-1); font-size: 14px; }
.targets { grid-template-rows: repeat(2, 64px); align-items: center; }
.targets a { color: var(--vp-c-text-1); text-decoration: none; }
.targets a:hover, .targets a:focus-visible { color: var(--accent); border-color: var(--accent); }
figcaption {
  display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 10px 20px;
  padding: 14px clamp(16px, 4%, 44px); border-top: 1px solid var(--vp-c-divider);
}
figcaption div { flex: 1 1 280px; }
figcaption p { margin: 4px 0 0; color: var(--vp-c-text-2); font-size: 14px; line-height: 1.5; }
figcaption code, figcaption a { color: var(--accent); }
figcaption a { display: inline-flex; align-items: center; gap: 4px; font-size: 13px; }
.sr-only { position: absolute; overflow: hidden; clip-path: inset(50%); width: 1px; height: 1px; padding: 0; }
@container (max-width: 560px) {
  .map { grid-template-columns: minmax(0, 1fr); padding: 18px 10px; }
  .sources { grid-template-columns: repeat(5, minmax(0, 1fr)); grid-template-rows: auto; gap: 3px; }
  .sources label { flex-direction: column; justify-content: center; gap: 4px; min-height: 54px; padding: 4px 0; font-size: clamp(11px, 3.6cqi, 13px); }
  .sources label.chosen { box-shadow: inset 0 -2px 0 var(--accent); }
  .wide { display: none; }
  .narrow { display: block; height: 34px; }
  .session { flex-direction: row; gap: 8px; min-height: 52px; width: auto; padding: 4px 14px; }
  .targets { grid-template-columns: repeat(2, minmax(0, 1fr)); grid-template-rows: auto; gap: 8px; }
  .targets a { min-height: 44px; padding: 4px; text-align: center; justify-content: center; gap: 4px; }
}
</style>
