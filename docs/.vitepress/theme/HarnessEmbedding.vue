<script setup lang="ts">
import { withBase } from "vitepress";
import Icon from "./Icon.vue";
</script>

<template>
  <figure class="embedding" aria-labelledby="embedding-heading">
    <figcaption id="embedding-heading"><Icon name="layers" :size="17" /> How to embed the Harness</figcaption>
    <div class="drawing">
      <div class="entrypoints">
        <a class="entry rust" :href="withBase('/how-to/harness/use-the-rust-sdk')">
          <svg viewBox="0 0 100 82" aria-hidden="true" class="module">
            <g class="pins">
              <path d="M28 11V4M39 11V4M50 11V4M61 11V4M72 11V4M28 72V79M39 72V79M50 72V79M61 72V79M72 72V79M19 22H11M19 34H11M19 46H11M19 58H11M81 22H89M81 34H89M81 46H89M81 58H89"/>
            </g>
            <path class="shadow" d="M19 14H81V70L75 74H19Z"/>
            <path class="face" d="M19 11H81V64L75 70H19Z"/>
            <rect class="inner" x="25" y="17" width="50" height="46" rx="4"/>
            <path class="glyph" d="M44 28H40Q36 28 36 32V36Q36 40 32 40Q36 40 36 44V48Q36 52 40 52H44M56 28H60Q64 28 64 32V36Q64 40 68 40Q64 40 64 44V48Q64 52 60 52H56"/>
          </svg>
          <strong>Rust SDK</strong>
          <span>Link into your app</span>
        </a>
        <a class="entry wasm" :href="withBase('/how-to/harness/embed-session')">
          <svg viewBox="0 0 100 82" aria-hidden="true" class="module">
            <rect class="enclosure" x="4" y="3" width="92" height="76" rx="12"/>
            <path class="face" d="M50 10L78 25L50 41L22 25Z"/>
            <path class="inner" d="M22 25L50 41V71L22 56Z"/>
            <path class="shadow" d="M78 25L50 41V71L78 56Z"/>
            <path class="seam" d="M32 37L40 41M32 45L42 51M58 48L70 41"/>
          </svg>
          <strong>Wasm component</strong>
          <span>Call the WIT exports</span>
        </a>
      </div>
      <svg class="fan-in" viewBox="0 0 1000 50" preserveAspectRatio="none" aria-hidden="true">
        <path class="rust-path" d="M250 0V10Q250 23 267 23H476Q500 23 500 45"/>
        <path class="wasm-path" d="M750 0V10Q750 23 733 23H524Q500 23 500 45"/>
        <path class="tip" d="M496 40L500 47L504 40"/>
      </svg>
      <div class="runtime"><Icon name="cpu" :size="23" /><strong>Agent session runtime</strong></div>
      <div class="bus" aria-hidden="true"></div>
      <div class="capabilities"><Icon name="shield-check" :size="18" /><span>Host-granted capabilities</span></div>
      <div class="resources"><span><Icon name="file-lock-2" :size="15" />Workspace tools</span><span><Icon name="network" :size="15" />Model provider</span></div>
    </div>
  </figure>
</template>

<style scoped>
.embedding {
  --rust: #a34d28;
  --rust-soft: #ffead8;
  --wasm: #6544bc;
  --wasm-soft: #e9e2fa;
  --authority: #197367;
  --surface: var(--vp-c-bg);
  container-type: inline-size;
  margin: 22px 0 14px;
  overflow: hidden;
  border: 1px solid var(--vp-c-divider);
  border-radius: 22px;
  background: var(--surface);
  box-shadow: 0 20px 50px -38px #4d3580;
}
.dark .embedding { --rust: #edaa7d; --rust-soft: #453127; --wasm: #b9a2ff; --wasm-soft: #372e4f; --authority: #86cebb; }
figcaption { display: flex; align-items: center; gap: 8px; padding: 12px 18px; border-bottom: 1px solid var(--vp-c-divider); color: var(--vp-c-text-1); font-size: 14px; font-weight: 650; }
figcaption :deep(svg) { color: var(--wasm); }
.drawing {
  display: grid; justify-items: center; padding: 20px clamp(8px, 4%, 36px) 18px;
  background-image: radial-gradient(color-mix(in srgb, var(--wasm) 19%, transparent) .8px, transparent .85px), linear-gradient(120deg, color-mix(in srgb, var(--rust) 5%, transparent), transparent 44%, color-mix(in srgb, var(--wasm) 7%, transparent));
  background-size: 14px 14px, 100% 100%;
}
.entrypoints, .fan-in { width: min(100%, 600px); }
.entrypoints { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); }
.embedding .entry { display: grid; justify-items: center; align-content: start; color: var(--vp-c-text-1); text-decoration: none; line-height: 1.4; }
.entry:hover strong { text-decoration: underline; text-underline-offset: 3px; }
.entry:focus-visible { outline: 2px solid var(--vp-c-brand-1); outline-offset: 2px; border-radius: 8px; }
.entry strong { margin-top: 3px; font-size: clamp(14px, 3cqi, 20px); font-weight: 650; text-align: center; }
.entry span { color: var(--vp-c-text-2); font-size: clamp(11px, 2cqi, 14px); }
.module { width: clamp(58px, 15cqi, 94px); height: auto; stroke-width: 2; stroke-linejoin: round; stroke-linecap: round; }
.rust { --tone: var(--rust); --tint: var(--rust-soft); }
.wasm { --tone: var(--wasm); --tint: var(--wasm-soft); }
.pins, .glyph, .seam, .enclosure { fill: none; stroke: var(--tone); }
.pins, .glyph { stroke-width: 3; }
.face { fill: var(--tint); stroke: var(--tone); }
.inner { fill: var(--surface); stroke: var(--tone); }
.shadow { fill: var(--tone); stroke: var(--tone); }
.enclosure { stroke-dasharray: 4 5; }
.fan-in { height: 38px; margin-top: 3px; overflow: visible; }
.fan-in path { fill: none; stroke-width: 2; vector-effect: non-scaling-stroke; stroke-linecap: round; }
.rust-path { stroke: var(--rust); }
.wasm-path { stroke: var(--wasm); }
.tip { stroke: var(--vp-c-text-2); }
.runtime, .capabilities, .resources, .resources span { display: flex; justify-content: center; align-items: center; }
.runtime { gap: 9px; padding: 8px 16px; border: 1px solid var(--wasm); border-radius: 11px; background: var(--wasm-soft); color: var(--vp-c-text-1); font-size: 16px; }
.runtime :deep(svg) { color: var(--wasm); }
.bus { height: 18px; border-left: 2px dashed var(--authority); }
.capabilities { gap: 7px; padding: 4px 12px; border: 1px dashed var(--authority); border-radius: 7px; color: var(--authority); background: var(--surface); font-size: 13px; font-weight: 650; }
.resources { flex-wrap: wrap; gap: 4px 16px; margin-top: 6px; }
.resources span { gap: 5px; color: var(--vp-c-text-2); font-size: 12px; }
@container (max-width: 360px) {
  .drawing { padding-top: 14px; }
  .resources { gap: 4px 9px; }
}
</style>
