<script lang="ts">
// One space between signals is 100 units. Matching lengths modulo 100
// keep arrivals together at joins, even when the diagram changes width.
const shapes = {
  scatter: {
    tips: "M95 35h10l-5 7z M295 35h10l-5 7z M495 35h10l-5 7z",
    routes: [
      { d: "M300 0V16H110Q100 16 100 26V39", length: 120 },
      { d: "M300 0V39", length: 20 },
      { d: "M300 0V16H490Q500 16 500 26V39", length: 120 },
    ],
  },
  collect: {
    tips: "M295 35h10l-5 7z",
    routes: [
      { d: "M100 0V9Q100 19 110 19H300V39", length: 120 },
      { d: "M300 0V39", length: 20 },
      { d: "M500 0V9Q500 19 490 19H300V39", length: 120 },
    ],
  },
  board: {
    tips: "M95 35h10l-5 7z",
    routes: [{ d: "M300 0V9Q300 19 290 19H110Q100 19 100 29V39", length: 120 }],
  },
  checks: {
    tips: "M95 35h10l-5 7z M295 35h10l-5 7z M495 35h10l-5 7z",
    routes: [
      { d: "M500 0V16H110Q100 16 100 26V39", length: 220 },
      { d: "M500 0V16H300V39", length: 120 },
      { d: "M500 0V39", length: 20 },
    ],
  },
  split: {
    tips: "M145 35h10l-5 7z M445 35h10l-5 7z",
    routes: [
      { d: "M300 0V16H160Q150 16 150 26V39", length: 100 },
      { d: "M300 0V16H440Q450 16 450 26V39", length: 100 },
    ],
  },
  join: {
    tips: "M295 35h10l-5 7z",
    routes: [
      { d: "M150 0V9Q150 19 160 19H300V39", length: 100 },
      { d: "M450 0V9Q450 19 440 19H300V39", length: 100 },
    ],
  },
  dispatch: {
    viewBox: "0 0 200 28",
    tips: "M46 22h8l-4 6z M146 22h8l-4 6z",
    routes: [
      { d: "M100 0V10H56Q50 10 50 16V25", length: 50 },
      { d: "M100 0V10H144Q150 10 150 16V25", length: 50 },
    ],
  },
  down: {
    viewBox: "0 0 12 36",
    tips: "M1 29h10l-5 7z",
    routes: [{ d: "M6 0V33", length: 25 }],
  },
  across: {
    viewBox: "0 0 32 12",
    tips: "M25 1v10l7-5z",
    routes: [{ d: "M0 6H29", length: 20 }],
  },
  feedback: {
    viewBox: "0 0 24 1600",
    tips: "M8 2v12L0 8z",
    routes: [{ d: "M0 1592H12Q20 1592 20 1584V16Q20 8 12 8H5", length: 870 }],
  },
};
</script>

<script setup lang="ts">
import { computed } from "vue";

const props = defineProps<{
  shape: keyof typeof shapes;
  phase: number;
  alternate?: boolean;
}>();
const connector = computed(() => shapes[props.shape]);
</script>

<template>
  <svg :class="'viewBox' in connector ? shape : 'branch'" aria-hidden="true"
       :viewBox="'viewBox' in connector ? connector.viewBox : '0 0 600 42'" preserveAspectRatio="none">
    <path class="wire" :d="connector.routes.map(route => route.d).join(' ')" />
    <path class="tips" :d="connector.tips" />
    <g v-for="(route, index) in connector.routes" :key="route.d" class="stream"
       :class="{ alternate }" :style="{ '--phase': phase + (alternate ? index * 100 : 0) }">
      <path class="trail" :pathLength="route.length" :d="route.d" />
      <path class="signal" :pathLength="route.length" :d="route.d" />
    </g>
  </svg>
</template>
