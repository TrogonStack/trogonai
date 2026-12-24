<script setup lang="ts">
import { computed, ref } from "vue";
import Icon from "./Icon.vue";

const steps = [
  {
    key: "Private assignment for Remy",
    inactive: "",
    name: "Assign",
    mode: "Unicast",
    icon: "lock",
    via: "Private",
    from: "Quinn",
    to: ["Remy"],
    title: "A second tap charges twice",
    message: "Remy, reuse the payment key when checkout retries. Keep the same order open.",
    activity: ["Remy receives the private assignment.", "The team channel has no copy."],
    record: "Assignment accepted into Remy’s inbox",
    action: "Request review",
  },
  {
    key: "Required reviewers shown",
    inactive: "",
    name: "Review",
    mode: "Multicast",
    icon: "message-square",
    via: "#checkout",
    from: "Remy",
    to: ["Ada", "Sol"],
    title: "Two independent reviews",
    message: "Revision r17 keeps one key per order. Can you check retries and concurrent requests?",
    activity: [
      "Ada · Simultaneous taps share one payment.",
      "Sol · A timeout keeps the original order ID.",
    ],
    record: "Both required reviews recorded for r17",
    action: "Find a tester",
  },
  {
    key: "Dashed · available",
    inactive: "Sol",
    name: "Verify",
    mode: "Anycast",
    icon: "inbox",
    via: "Tester",
    from: "Quinn",
    to: ["Kit", "Sol"],
    title: "One tester claims the job",
    message: "Replay the timeout on r17. Check that the customer sees a single charge.",
    activity: ["Kit claims the test and starts work.", "Sol is eligible and stays available."],
    record: "Kit holds claim 1 for verification",
    action: "Simulate timeout",
  },
  {
    key: "Dashed · claim expired",
    inactive: "Kit",
    name: "Recover",
    mode: "Anycast",
    icon: "history",
    via: "Tester",
    from: "Quinn",
    to: ["Kit", "Sol"],
    title: "Kit disconnects mid-test",
    message:
      "Kit’s claim expired before the result arrived. Sol picked up the same verification job.",
    activity: [
      "Sol · One charge after a timeout and retry.",
      "Kit reconnects. The expired claim cannot replace Sol’s result.",
    ],
    record: "Sol’s result accepted under claim 2",
    action: "Start again",
  },
] as const;

const current = ref(0);
const step = computed(() => steps[current.value]);
const targets = computed(() =>
  step.value.to.map((name, i) => ({
    name,
    y: step.value.to.length === 1 ? 100 : i === 0 ? 48 : 152,
    inactive: step.value.inactive === name,
  })),
);
</script>

<template>
  <section class="team" aria-label="Checkout team walkthrough">
    <div class="head"><Icon name="network" /><strong>Checkout</strong><span>Sample run</span></div>
    <div class="rail" role="group" aria-label="Select a handoff">
      <button
        v-for="(s, i) in steps"
        :key="s.name"
        :aria-pressed="current === i"
        @click="current = i"
      >
        <Icon :name="s.icon" :size="16" />{{ s.name }}
      </button>
    </div>
    <div class="scene" aria-live="polite" aria-atomic="true">
      <div class="map">
        <span class="label">{{ step.mode }}</span>
        <svg viewBox="0 0 440 200" role="img" aria-labelledby="route-name route-detail">
          <title id="route-name">{{ step.from }} via {{ step.via }}</title>
          <desc id="route-detail">{{ step.activity.join(" ") }}</desc>
          <defs>
            <marker id="team-end" markerWidth="6" markerHeight="6" refX="5" refY="3" orient="auto">
              <path d="M0 0 6 3 0 6Z" fill="currentColor" />
            </marker>
          </defs>
          <path class="edge" d="M86 100H154" />
          <g v-for="target in targets" :key="target.name" :class="{ inactive: target.inactive }">
            <path class="edge" :d="`M284 100 C315 100 311 ${target.y} 350 ${target.y}`" />
            <g :transform="`translate(382 ${target.y})`">
              <circle r="26" />
              <text class="initial" y="7">{{ target.name[0] }}</text>
              <text y="47">{{ target.name }}</text>
            </g>
          </g>
          <circle cx="58" cy="100" r="26" />
          <text class="initial" x="58" y="107">{{ step.from[0] }}</text>
          <text x="58" y="147">{{ step.from }}</text>
          <rect x="156" y="78" width="128" height="44" rx="12" />
          <text x="220" y="106" class="destination">{{ step.via }}</text>
        </svg>
        <span class="key">{{ step.key }}</span>
      </div>
      <div class="story">
        <strong>{{ step.title }}</strong>
        <div class="message">{{ step.message }}</div>
        <div v-for="line in step.activity" :key="line" class="event">
          <Icon name="check" :size="15" />{{ line }}
        </div>
      </div>
    </div>
    <div class="foot">
      <div aria-live="polite"><Icon name="database" :size="17" />{{ step.record }}</div>
      <button @click="current = (current + 1) % steps.length">
        {{ step.action
        }}<Icon :name="current === steps.length - 1 ? 'rotate-ccw' : 'arrow-right'" :size="16" />
      </button>
    </div>
  </section>
</template>

<style scoped>
.team {
  --accent: var(--vp-c-brand-1);
  --line: var(--vp-c-divider);
  container-type: inline-size;
  overflow: hidden;
  margin: 24px 0;
  border: 1px solid var(--line);
  border-radius: 20px;
  background: var(--vp-c-bg);
  font-size: 14px;
  line-height: 1.5;
}
.head,
.rail,
button,
.event,
.foot,
.foot div {
  display: flex;
  align-items: center;
  gap: 9px;
}
.head {
  padding: 19px 22px 14px;
  font-size: 16px;
}
.head svg,
.foot div svg {
  color: var(--accent);
}
.head span,
.key {
  font-size: 12px;
  color: var(--vp-c-text-2);
}
.head span {
  margin-left: auto;
  border: 1px solid var(--line);
  padding: 2px 10px;
  border-radius: 99px;
}
.rail {
  gap: 0;
  padding: 0 14px;
}
button {
  justify-content: center;
  font-weight: 600;
  cursor: pointer;
}
button:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -4px;
}
.rail button {
  flex: 1;
  padding: 12px 0;
  color: var(--vp-c-text-2);
  border-bottom: 3px solid transparent;
}
.rail button:hover {
  background: var(--vp-c-bg-soft);
}
.rail button[aria-pressed="true"] {
  color: var(--accent);
  border-color: currentColor;
}
.scene {
  display: grid;
  grid-template-columns: 1.25fr 1fr;
  border-block: 1px solid var(--line);
}
.map {
  display: grid;
  align-content: center;
  min-width: 0;
  position: relative;
  padding: 42px 8px;
  background:
    radial-gradient(var(--line) 0.8px, transparent 1px) 0 0 / 16px 16px,
    linear-gradient(135deg, var(--vp-c-brand-soft), var(--vp-c-bg-soft));
}
.label,
.key {
  position: absolute;
  left: 20px;
}
.label {
  top: 16px;
  color: var(--accent);
  text-transform: uppercase;
  letter-spacing: 0.12em;
  font-size: 11px;
  font-weight: 700;
}
.key {
  bottom: 14px;
}
.map svg {
  width: 100%;
  color: var(--accent);
  overflow: visible;
}
.edge {
  stroke: currentColor;
  stroke-width: 2.5;
  fill: none;
  marker-end: url(#team-end);
}
.inactive .edge {
  stroke-dasharray: 5 5;
  marker-end: none;
  stroke: var(--vp-c-text-2);
}
circle,
rect {
  fill: var(--vp-c-bg);
  stroke: currentColor;
  stroke-width: 2;
}
.inactive circle {
  stroke: var(--vp-c-text-2);
  stroke-dasharray: 4 3;
}
text {
  font: 600 17px var(--vp-font-family-base);
  text-anchor: middle;
  fill: var(--vp-c-text-1);
}
.initial {
  font-size: 21px;
}
.destination {
  fill: var(--accent);
}
.story {
  display: grid;
  align-content: center;
  gap: 11px;
  padding: 24px;
  min-height: 286px;
}
.story strong {
  font-size: 18px;
  letter-spacing: -0.02em;
}
.message {
  padding: 14px 16px;
  background: var(--vp-c-bg-soft);
  border-radius: 4px 15px 15px 15px;
}
.event {
  align-items: start;
  color: var(--vp-c-text-2);
  font-size: 13px;
}
.event svg {
  color: var(--vp-c-green-1);
  margin-top: 2px;
}
.foot {
  justify-content: space-between;
  padding: 15px 20px;
  font-size: 13px;
}
.foot button {
  flex: none;
  padding: 10px 16px;
  border-radius: 10px;
  background: #6341db;
  color: white;
}
.foot button:hover {
  background: #5532c7;
}
.foot button:focus-visible {
  outline-color: white;
}
@container (max-width: 680px) {
  .scene {
    grid-template-columns: 1fr;
  }
  .story {
    min-height: auto;
    padding: 18px;
  }
  .map svg {
    max-width: 420px;
    margin: auto;
  }
  .foot {
    flex-direction: column;
    align-items: stretch;
    gap: 14px;
  }
  .rail {
    padding: 0 5px;
  }
  .rail button {
    font-size: 12px;
    flex-direction: column;
    gap: 5px;
  }
}
</style>
