<script setup lang="ts">
import JourneyConnector from "./JourneyConnector.vue";

defineProps<{ notesUrl: string }>();

const deployment = [
  { wasm: "Build the Wasm component", native: "Build the native Scheduler" },
  { wasm: "Test the component in Wasmtime", native: "Test the Scheduler binary" },
  { wasm: "Publish to JetStream Object Store", native: "Replace the Scheduler service" },
  { wasm: "Load that version on the Decider host", native: "Acquire the JetStream lease" },
];
</script>

<template>
  <div class="deployment-path">
    <span class="jump" id="production-path" aria-hidden="true"></span>
    <JourneyConnector shape="down" :phase="10" />
    <a class="stage" :href="`${notesUrl}#deployment`">
      <strong>Deploy the reviewed Decider</strong>
    </a>
    <JourneyConnector shape="split" :phase="60" alternate />
    <div class="packages">
      <template v-for="(row, index) in deployment" :key="row.wasm">
        <template v-if="index">
          <JourneyConnector shape="down" :phase="135 + index * 50" alternate />
          <JourneyConnector shape="down" :phase="35 + index * 50" alternate />
        </template>
        <a :href="`${notesUrl}#wasm-decider`">
          <strong>{{ row.wasm }}</strong>
        </a>
        <span v-if="index === 0">or</span>
        <a :href="`${notesUrl}#native-decider`">
          <strong>{{ row.native }}</strong>
        </a>
      </template>
    </div>
    <JourneyConnector shape="join" :phase="35" alternate />
    <a class="stage" :href="`${notesUrl}#check-deployment`">
      <strong>Test the deployed Decider</strong>
      <small>Only the paused schedule resumes.</small>
    </a>
  </div>
  <div class="runtime-path">
    <JourneyConnector shape="down" :phase="60" />
    <a class="stage" :href="`${notesUrl}#runtime`">
      <strong>TrogonAI runtime · NATS JetStream</strong>
    </a>
    <JourneyConnector shape="split" :phase="10" />
    <div class="examples">
      <a :href="`${notesUrl}#runtime`">
        <strong>Removed schedule</strong>
        <small>Late Resume</small>
      </a>
      <a :href="`${notesUrl}#runtime`">
        <strong>Active schedule</strong>
        <small>Report due</small>
      </a>
      <JourneyConnector shape="down" :phase="35" />
      <JourneyConnector shape="down" :phase="35" />
      <a :href="`${notesUrl}#production`">
        <strong>Resume refused</strong>
        <small>No event or lease</small>
      </a>
      <a class="sandbox" :href="`${notesUrl}#runtime`">
        <strong>TrogonAI Sandbox · one lease</strong>
        <JourneyConnector shape="dispatch" :phase="85" alternate />
        <span class="providers">
          <small><b>wasmCloud</b>WASI component</small>
          <i>or</i>
          <small><b>Kubernetes</b>Job and Pod</small>
        </span>
      </a>
    </div>
    <JourneyConnector shape="join" :phase="85" />
    <a class="feedback" :href="`${notesUrl}#production`">
      <strong>Production feedback · OpenTelemetry</strong>
      <small>Return mismatches to Atlas.</small>
    </a>
  </div>
</template>

<style scoped>
.deployment-path { position: relative; }
.packages, .examples, .providers {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  column-gap: 10px;
}
.packages, .providers { position: relative; column-gap: 32px; }
.packages span, .providers i {
  position: absolute;
  grid-row: 1 / 2;
  align-self: center;
  left: 50%;
  transform: translateX(-50%);
  color: var(--stack-muted);
  font-style: italic;
}
a {
  padding: 9px 6px;
  border: 1px solid var(--stack-rule);
  border-radius: 6px;
}
.stage, .feedback {
  background: color-mix(in srgb, var(--stack-accent) 7%, var(--stack-paper));
}
.stage { width: 76%; margin-inline: auto; }
.stage strong, .feedback strong { color: var(--stack-accent); }
.providers b { display: block; }
.sandbox .dispatch { width: 100%; height: 28px; }

@container (max-width: 580px) {
  .stage { width: 96%; }
  .examples { column-gap: 4px; }
  .packages { column-gap: 24px; }
  .sandbox svg.dispatch { display: none; }
  .providers { grid-template-columns: 1fr; }
  .providers i { position: static; grid-row: auto; transform: none; font-size: 12px; }
  a { padding: 8px 3px; overflow-wrap: anywhere; }
}
</style>
