<script setup lang="ts">
import Icon from "./Icon.vue";

const messages = [
  { label: "Request access", direction: "forward", kind: "request" },
  { label: "Sealed reply lost", direction: "back", kind: "lost" },
  { label: "Retry the same invocation", direction: "forward", kind: "request" },
  { label: "Acquisition status only", direction: "back", kind: "status" },
] as const;
</script>

<template>
  <figure class="recovery" aria-label="Recovery after a lost credential reply">
    <div class="participants">
      <strong><Icon name="route" :size="18" />HTTP relay</strong>
      <strong><Icon name="shield-check" :size="18" />Broker</strong>
    </div>
    <ol>
      <li v-for="message in messages" :key="message.label" :class="[message.direction, message.kind]">
        <span>{{ message.label }}</span>
        <i aria-hidden="true" />
      </li>
    </ol>
    <figcaption>The acquisition receipt records what custody did. The relay records whether the call reached Linear.</figcaption>
  </figure>
</template>

<style scoped>
.recovery {
  --flow: #387581;
  --lost: #a75331;
  --status: #9d3869;
  container-type: inline-size;
  overflow: hidden;
  margin: 16px 0;
  border: 1px solid var(--vp-c-divider);
  border-radius: 20px;
  background: var(--vp-c-bg);
}
.dark .recovery { --flow: #73cacf; --lost: #ffae93; --status: #ef9ac2; }
.participants { display: flex; justify-content: space-between; padding: 15px max(5%, calc(18% - 58px)) 0; gap: 16px; }
.participants strong { display: inline-flex; align-items: center; justify-content: center; gap: 7px; width: 116px; min-height: 36px; padding: 4px 7px; border: 1px solid var(--vp-c-divider); background: var(--vp-c-bg-soft); border-radius: 9px; color: var(--vp-c-text-1); font-size: 14px; }
.participants strong:first-child svg { color: var(--flow); }
.participants strong:last-child svg { color: var(--status); }
.recovery ol { position: relative; margin: 0 18%; padding: 14px 0; list-style: none; border-inline: 1px dashed var(--vp-c-text-3); }
.recovery li { position: relative; display: grid; justify-items: center; gap: 2px; margin: 0; padding: 2px 0 10px; color: var(--flow); font-size: 14px; line-height: 1.35; }
li span { color: var(--vp-c-text-1); text-align: center; }
li i { position: relative; display: block; width: 100%; height: 0; border-top: 2px solid currentColor; }
li i::after { content: ""; position: absolute; right: -1px; top: -5px; border-block: 4px solid transparent; border-left: 7px solid currentColor; }
li.back i::after { right: auto; left: -1px; transform: rotate(180deg); }
.recovery .lost { color: var(--lost); }
li.lost i { width: 75%; justify-self: end; border-top-style: dashed; }
li.lost i::after { content: "×"; top: -10px; left: -9px; border: 0; transform: none; background: var(--vp-c-bg); font: 700 18px/1 var(--vp-font-family-base); }
.recovery .status { color: var(--status); }
figcaption { padding: 10px 16px; background: var(--vp-c-bg-soft); color: var(--vp-c-text-2); font-size: 14px; line-height: 1.5; }
@container (max-width: 600px) {
  .participants { padding-inline: max(3%, calc(18% - 45px)); }
  .participants strong { width: 90px; gap: 4px; padding-inline: 2px; font-size: 13px; white-space: nowrap; }
}
</style>
