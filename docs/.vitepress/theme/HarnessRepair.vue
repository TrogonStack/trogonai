<script setup lang="ts">
import { ref, useId } from "vue";
import Icon from "./Icon.vue";

const tools = { read_file: "eye", edit_file: "file-diff", shell: "terminal" } as const;
const runs = [
  {
    label: "Leap-year rule",
    month: "February 1900",
    days: 28,
    expected: 28,
    verdict: "passed",
    tools: ["read_file", "read_file", "edit_file", "shell"],
    code: "year.is_multiple_of(400)",
    finding: "The century rule is back. The saved file passed the full calendar cycle.",
  },
  {
    label: "September length",
    month: "September",
    days: 31,
    expected: 30,
    verdict: "failed",
    tools: ["read_file", "shell", "read_file", "shell"],
    code: "1 | 3 | 5 | 7 | 8 | 9 | 10 | 12 => 31,",
    finding: "Month 9 still appears in the branch for 31 days.",
  },
] as const;

const selected = ref<(typeof runs)[number]>(runs[0]);
const group = useId();
</script>

<template>
  <figure class="repair" :class="selected.verdict" aria-label="Recorded calendar repair">
    <fieldset>
      <legend>Compare recorded runs</legend>
      <div class="choices">
        <label v-for="run in runs" :key="run.label">
          <input v-model="selected" type="radio" :name="group" :value="run" />
          <span>{{ run.label }}</span>
        </label>
      </div>
    </fieldset>
    <div class="trace">
      <div class="trace-title"><strong>Tool calls</strong><span><Icon name="gauge" :size="15" />Step limit · Exit 6</span></div>
      <ol aria-label="Tools called in order">
        <li v-for="(tool, index) in selected.tools" :key="index">
          <span class="point" :class="tool"><Icon :name="tools[tool]" :size="19" /></span>
          <code>{{ tool }}</code>
        </li>
      </ol>
    </div>
    <div class="result" aria-live="polite" aria-atomic="true">
      <div class="leaf" :aria-label="selected.month + ', saved file returns ' + selected.days + ' days'">
        <span>{{ selected.month }}</span>
        <strong>{{ selected.days }}</strong>
        <small>days returned</small>
      </div>
      <div class="reading">
        <strong><Icon :name="selected.verdict === 'passed' ? 'circle-check' : 'triangle-alert'" :size="17" />Final verification {{ selected.verdict }}</strong>
        <span>Expected {{ selected.expected }} days</span>
        <p>{{ selected.finding }}</p>
      </div>
      <div class="source"><span><Icon name="file-diff" :size="15" />calendar.rs</span><code>{{ selected.code }}</code></div>
    </div>
  </figure>
</template>

<style scoped>
.repair {
  --accent: #18765e;
  --accent-soft: #e0f4eb;
  --iris: #5b46b9;
  container-type: inline-size;
  margin: 16px 0;
  overflow: hidden;
  border: 1px solid var(--vp-c-divider);
  border-radius: 20px;
  background: var(--vp-c-bg);
}
.repair.failed { --accent: #a1354c; --accent-soft: #fce8eb; }
.dark .repair { --accent: #86ddba; --accent-soft: #263d35; --iris: #beb0ff; }
.dark .repair.failed { --accent: #ff9fb0; --accent-soft: #482b35; }
fieldset { min-width: 0; margin: 0; padding: 14px 18px; border: 0; border-bottom: 1px solid var(--vp-c-divider); }
legend { float: left; margin: 5px 16px 2px 0; padding: 0; font-size: 14px; font-weight: 650; }
.choices { display: flex; flex-wrap: wrap; gap: 6px; }
.choices label { position: relative; cursor: pointer; }
.choices input { position: absolute; inset: 0; width: 100%; height: 100%; margin: 0; opacity: 0; cursor: pointer; }
.choices span { display: block; padding: 3px 10px; border: 1px solid var(--vp-c-divider); border-radius: 7px; color: var(--vp-c-text-2); font-size: 13px; }
.choices input:checked + span { background: var(--vp-c-brand-soft); color: var(--vp-c-text-1); border-color: var(--iris); }
.choices input:focus-visible + span { outline: 2px solid var(--vp-c-text-1); outline-offset: 2px; }
.trace { padding: 17px 20px; background: var(--vp-c-bg-soft); }
.trace-title, .trace-title span, .reading strong, .source span { display: flex; align-items: center; gap: 6px; }
.trace-title { justify-content: space-between; gap: 8px; flex-wrap: wrap; }
.trace-title strong { font-size: 14px; }
.trace-title span, .reading span { color: var(--vp-c-text-2); font-size: 13px; }
.trace ol { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); margin: 14px 0 0; padding: 0; list-style: none; }
.trace li { position: relative; display: grid; justify-items: center; gap: 4px; margin: 0; }
.trace li + li::before { position: absolute; right: calc(50% + 17px); top: 16px; width: calc(100% - 34px); height: 2px; background: color-mix(in srgb, var(--iris) 45%, var(--vp-c-divider)); content: ""; }
.point { z-index: 1; display: grid; width: 34px; height: 34px; place-items: center; border: 1px solid color-mix(in srgb, var(--iris) 60%, var(--vp-c-divider)); border-radius: 50%; color: var(--iris); background: var(--vp-c-bg); }
.point.edit_file { color: #fff; background: #177462; border-color: #177462; }
.repair .trace code { padding: 0; color: var(--vp-c-text-2); background: none; font-size: 12px; }
.result { display: grid; grid-template-columns: 115px minmax(0, 1fr); gap: 12px 20px; align-items: center; padding: 20px; border-top: 1px solid var(--vp-c-divider); }
.leaf { grid-row: span 2; overflow: hidden; border: 1px solid var(--accent); border-radius: 9px; text-align: center; box-shadow: 0 3px 0 var(--accent-soft); }
.leaf span { display: block; background: var(--accent-soft); border-bottom: 1px solid var(--accent); color: var(--accent); font-size: 12px; font-weight: 650; }
.leaf strong { display: block; padding-top: 7px; color: var(--vp-c-text-1); font: 650 44px/1.1 var(--vp-font-family-base); font-variant-numeric: tabular-nums; }
.leaf small { display: block; margin-bottom: 8px; color: var(--vp-c-text-2); font-size: 11px; }
.reading strong { color: var(--accent); font-size: 15px; }
.reading p { margin: 3px 0 0; color: var(--vp-c-text-1); font-size: 14px; line-height: 1.45; }
.source { display: flex; flex-wrap: wrap; align-items: baseline; gap: 3px 8px; min-width: 0; }
.source span { color: var(--vp-c-text-2); font: 12px var(--vp-font-family-mono); }
.repair .source code { white-space: normal; overflow-wrap: anywhere; color: var(--vp-c-text-1); background: var(--vp-c-bg-soft); font-size: 12px; }
@container (max-width: 480px) {
  legend { float: none; padding-top: 12px; }
  fieldset { padding: 3px 12px 12px; }
  .trace { padding: 13px 10px; }
  .repair .trace code { font-size: 11px; }
  .result { grid-template-columns: 84px minmax(0, 1fr); gap: 12px; padding: 14px 12px; }
  .leaf { grid-row: auto; }
  .leaf span { font-size: 11px; }
  .source { grid-column: 1 / -1; }
}
</style>
