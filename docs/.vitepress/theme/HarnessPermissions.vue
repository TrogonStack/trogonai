<script setup lang="ts">
import { computed, ref, useId } from "vue";
import Icon from "./Icon.vue";

const scenarios = [
  { label: "Allow a read", tool: "read_file", scope: "Read-only workspace", decision: "Allow", result: "File contents", icon: "file-diff", detail: "The file tool reads proof.txt inside the directory the host admitted." },
  { label: "Ask first", tool: "read_file", scope: "Read-only workspace", decision: "Ask", result: "Await a decision", icon: "hourglass", detail: "The session emits a permission request. The app can approve this read once or reject it." },
  { label: "Deny a read", tool: "read_file", scope: "Read-only workspace", decision: "Deny", result: "Read refused", icon: "ban", detail: "The tool is available, but the session rule refuses this call before it reads the file." },
] as const;
const selected = ref(0);
const scenario = computed(() => scenarios[selected.value]);
const group = useId();
</script>

<template>
  <figure class="permissions" aria-label="Permission outcomes for a read in the native Rust profile">
    <fieldset>
      <legend>One file, different permissions</legend>
      <div class="choices">
        <label v-for="(item, i) in scenarios" :key="item.label">
          <input v-model="selected" type="radio" :value="i" :name="group" />
          <span>{{ item.label }}</span>
        </label>
      </div>
    </fieldset>
    <div class="policy" aria-live="polite" aria-atomic="true">
      <div class="nodes">
        <div class="node"><Icon name="file-lock-2" :size="22" /><small>Host capability</small><strong>{{ scenario.scope }}</strong></div>
        <div class="wire" aria-hidden="true"></div>
        <div class="node rule"><Icon name="shield-check" :size="22" /><small>Session rule</small><strong>{{ scenario.decision }}</strong></div>
        <div class="wire" aria-hidden="true"></div>
        <div class="node outcome"><Icon :name="scenario.icon" :size="22" /><small>Tool outcome</small><strong>{{ scenario.result }}</strong></div>
      </div>
      <p><code>{{ scenario.tool }}</code><span>{{ scenario.detail }}</span></p>
    </div>
  </figure>
</template>

<style scoped>
.permissions { --jade: #187565; container-type: inline-size; margin: 16px 0; border: 1px solid var(--vp-c-divider); border-radius: 18px; overflow: hidden; background: var(--vp-c-bg); }
.dark .permissions { --jade: #86cebb; }
fieldset { min-width: 0; margin: 0; padding: 12px 16px; border: 0; border-bottom: 1px solid var(--vp-c-divider); }
legend { float: left; margin: 4px 16px 2px 0; padding: 0; font-size: 14px; font-weight: 650; }
.choices { display: flex; flex-wrap: wrap; gap: 5px; }
label { position: relative; cursor: pointer; }
label input { position: absolute; inset: 0; width: 100%; height: 100%; margin: 0; opacity: 0; cursor: pointer; }
label span { display: block; padding: 2px 9px; border: 1px solid var(--vp-c-divider); border-radius: 7px; color: var(--vp-c-text-2); font-size: 13px; }
input:checked + span { border-color: var(--jade); background: color-mix(in srgb, var(--jade) 10%, var(--vp-c-bg)); color: var(--vp-c-text-1); }
input:focus-visible + span { outline: 2px solid var(--vp-c-text-1); outline-offset: 2px; }
.nodes { display: grid; grid-template-columns: 1fr minmax(14px, .25fr) 1fr minmax(14px,.25fr) 1fr; align-items: center; padding: 18px 16px; background: var(--vp-c-bg-soft); }
.node { display: grid; align-content: center; justify-items: center; min-width: 0; text-align: center; }
.node :deep(svg) { color: var(--jade); }
.node small { margin-top: 5px; color: var(--vp-c-text-2); font-size: 12px; line-height: 1.4; }
.node strong { font-size: 14px; line-height: 1.4; color: var(--vp-c-text-1); }
.wire { position: relative; height: 1.5px; background: var(--jade); }
.wire::after { position: absolute; right: 0; top: -2.5px; width: 6px; height: 6px; border: solid var(--jade); border-width: 1.5px 1.5px 0 0; transform: rotate(45deg); content: ""; }
.policy p { display: flex; align-items: baseline; gap: 4px 9px; flex-wrap: wrap; margin: 0; border-top: 1px solid var(--vp-c-divider); padding: 11px 16px; color: var(--vp-c-text-2); font-size: 13px; line-height: 1.5; }
@container (max-width: 540px) {
  legend { float: none; padding-top: 12px; }
  fieldset { padding: 3px 12px 11px; }
  .nodes { padding: 16px 9px; grid-template-columns: 1fr 12px 1fr 12px 1fr; }
  .node small { font-size: 11px; }
  .node strong { font-size: 12px; }
}
</style>
