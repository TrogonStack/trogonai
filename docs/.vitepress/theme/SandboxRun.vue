<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, useId, watch } from "vue";
import Icon from "./Icon.vue";

type OutputLine = { kind: "command" | "output" | "event" | "fail" | "pass"; text: string };
type Stage = {
  label: string;
  code: "original" | "patch" | "fixed" | "closed";
  note: string;
  nextLabel: string;
  output: OutputLine[];
};

const stages = [
  {
    label: "Request", code: "original", nextLabel: "Run the test",
    note: "The broker admits the lease. A Daytona worker checks out the project in /workspace.",
    output: [
      { kind: "event", text: "Lease admitted · Daytona" },
      { kind: "command", text: "ls" },
      { kind: "output", text: "shipping.py  test_shipping.py" },
    ],
  },
  {
    label: "Test", code: "original", nextLabel: "Apply the fix",
    note: "An order of exactly 5,000 cents should qualify for free shipping. The comparison excludes it.",
    output: [
      { kind: "command", text: "pytest -q" },
      { kind: "fail", text: "FAILED test_shipping.py::test_threshold" },
      { kind: "output", text: "assert ships_free(5000) is True" },
      { kind: "fail", text: "E   assert False is True" },
    ],
  },
  {
    label: "Fix", code: "patch", nextLabel: "Pause the sandbox",
    note: "The agent includes the boundary value, reruns the test and starts a detached HTTP server.",
    output: [
      { kind: "command", text: "pytest -q" },
      { kind: "pass", text: "1 passed" },
      { kind: "command", text: "python -m http.server 3000" },
      { kind: "event", text: "Detached command running" },
    ],
  },
  {
    label: "Pause", code: "fixed", nextLabel: "Resume the sandbox",
    note: "Daytona stops the guest and its HTTP server. The disk retains the edited file.",
    output: [
      { kind: "event", text: "SDK requested pause" },
      { kind: "event", text: "Daytona guest stopped" },
      { kind: "event", text: "HTTP server stopped" },
    ],
  },
  {
    label: "Resume", code: "fixed", nextLabel: "Delete the sandbox",
    note: "The test still passes after resume. Restarting the HTTP server takes a new command.",
    output: [
      { kind: "event", text: "Daytona guest resumed" },
      { kind: "command", text: "pytest -q" },
      { kind: "pass", text: "1 passed" },
    ],
  },
  {
    label: "Delete", code: "closed", nextLabel: "Back to request",
    note: "The broker reports release. In this example, the operator also confirms removal at the provider.",
    output: [
      { kind: "event", text: "SDK requested deletion" },
      { kind: "event", text: "Broker reported release" },
      { kind: "event", text: "Provider confirmed guest removal" },
    ],
  },
] as const satisfies readonly Stage[];

const groupName = useId();
const current = ref(2);
const stage = computed(() => stages[current.value]);
const atEnd = computed(() => current.value === stages.length - 1);
const playback = ref<"idle" | "playing" | "paused" | "ended">("idle");
const playhead = ref<number>(stage.value.output.length);
const visibleOutput = computed(() => stage.value.output.slice(0, playhead.value));
const playbackLabels = { idle: "Play from start", playing: "Pause playback", paused: "Resume playback", ended: "Replay run" } as const;
const figure = ref<HTMLElement>();
let observer: IntersectionObserver | undefined;

function pausePlayback() {
  if (playback.value === "playing") playback.value = "paused";
}

function pauseWhenHidden() {
  if (document.hidden) pausePlayback();
}

onMounted(() => {
  if (figure.value && "IntersectionObserver" in window) {
    observer = new IntersectionObserver(([entry]) => {
      if (!entry.isIntersecting) pausePlayback();
    });
    observer.observe(figure.value);
  }
  document.addEventListener("visibilitychange", pauseWhenHidden);
});
onUnmounted(() => {
  observer?.disconnect();
  document.removeEventListener("visibilitychange", pauseWhenHidden);
});

function selectStage(index: number) {
  playback.value = "idle";
  current.value = index;
  playhead.value = stages[index].output.length;
}

function togglePlayback() {
  if (playback.value === "playing") {
    pausePlayback();
    return;
  }
  if (playback.value !== "paused") {
    current.value = 0;
    playhead.value = 1;
  }
  playback.value = "playing";
}

watch([playback, current, playhead], (_, __, onCleanup) => {
  if (playback.value !== "playing") return;
  const timer = window.setTimeout(() => {
    if (document.hidden) pausePlayback();
    else if (playhead.value < stage.value.output.length) playhead.value++;
    else if (atEnd.value) playback.value = "ended";
    else {
      current.value++;
      playhead.value = 1;
    }
  }, 1250);
  onCleanup(() => window.clearTimeout(timer));
});
</script>

<template>
  <figure ref="figure" class="run" aria-label="Example Daytona sandbox run">
    <figcaption class="chrome">
      <span class="project"><Icon name="git-branch" :size="16" />checkout <span class="slash">/</span> shipping</span>
      <a href="https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-daytona-worker#behavior">Daytona example <Icon name="arrow-right" :size="13" /></a>
    </figcaption>

    <fieldset class="stages">
      <legend class="sr-only">Run stage</legend>
      <label v-for="(item, index) in stages" :key="item.label">
        <input type="radio" :name="groupName" :checked="current === index" @change="selectStage(index)" />
        <span>{{ item.label }}</span>
      </label>
    </fieldset>

    <div class="panes">
      <section class="pane" aria-label="Workspace file">
        <div class="pane-title">
          <Icon name="code" :size="14" />shipping.py
          <span v-if="stage.code === 'patch'" class="diff-count" aria-label="One added line and one removed line"><i>+1</i> −1</span>
          <span v-if="stage.label === 'Pause'" class="file-status">Last read</span>
        </div>
        <div v-if="stage.code !== 'closed'" class="source">
          <div class="line"><span>1</span><code><b>def</b> ships_free(subtotal_cents):</code></div>
          <div v-if="stage.code !== 'fixed'" class="line" :class="{ removed: stage.code === 'patch' }">
            <span>{{ stage.code === 'patch' ? '−' : '2' }}</span><code>{{ '    ' }}<b>return</b> subtotal_cents &gt; <em>5000</em></code>
          </div>
          <div v-if="stage.code !== 'original'" class="line" :class="{ added: stage.code === 'patch' }">
            <span>{{ stage.code === 'patch' ? '+' : '2' }}</span><code>{{ '    ' }}<b>return</b> subtotal_cents &gt;= <em>5000</em></code>
          </div>
        </div>
        <p v-else class="closed"><Icon name="power" :size="15" />Workspace closed</p>
      </section>

      <section class="pane" aria-label="Example commands and lease events">
        <div class="pane-title"><Icon name="terminal" :size="14" />Terminal</div>
        <ol class="transcript">
          <li v-for="line in visibleOutput" :key="line.text" :class="line.kind">
            <span v-if="line.kind === 'command'" class="prompt" aria-hidden="true">$</span><samp>{{ line.text }}</samp>
          </li>
        </ol>
      </section>
    </div>

    <footer class="transport">
      <p :aria-live="playback === 'playing' ? 'off' : 'polite'">{{ stage.note }}</p>
      <div class="controls">
        <button type="button" class="play" @click="togglePlayback">
          <Icon :name="playback === 'playing' ? 'pause' : 'play'" :size="13" />{{ playbackLabels[playback] }}
        </button>
        <button type="button" class="next" @click="selectStage(atEnd ? 0 : current + 1)">
          {{ stage.nextLabel }}<Icon :name="atEnd ? 'rotate-ccw' : 'arrow-right'" :size="14" />
        </button>
      </div>
    </footer>
  </figure>
</template>

<style scoped>
.run {
  --ink: #16171e;
  --panel: #1c1d26;
  --rule: #373843;
  --muted: #adaeba;
  --iris: #c7bbff;
  --green: #98ddb4;
  --red: #f3a5ae;
  min-width: 0;
  margin: 22px 0;
  overflow: hidden;
  container-type: inline-size;
  border: 1px solid var(--rule);
  border-radius: 14px;
  background: var(--ink);
  color: #f1eff6;
  font: 14px/1.55 var(--vp-font-family-base);
}
.chrome, .project, .chrome a, .pane-title, .controls, .controls button, .closed {
  display: flex;
  align-items: center;
  gap: 8px;
}
.chrome, .stages, .transport { padding-inline: clamp(16px, 3vw, 30px); }
.chrome {
  justify-content: space-between;
  column-gap: 12px;
  flex-wrap: wrap;
  min-height: 46px;
  padding-block: 8px;
  border-bottom: 1px solid var(--rule);
  background: var(--panel);
}
.project, .pane-title, .source, .transcript { font-family: var(--vp-font-family-mono); }
.project { font-size: 13px; font-weight: 550; }
.project :deep(svg) { color: var(--iris); }
.slash { color: var(--muted); }
.chrome a { gap: 4px; color: var(--muted); font-size: 12px; text-decoration: none; }
.chrome a:hover { color: white; text-decoration: underline; }
.stages { display: flex; flex-wrap: wrap; gap: 4px; min-width: 0; margin: 0; padding-block: 8px; border: 0; border-bottom: 1px solid var(--rule); }
.stages label { position: relative; cursor: pointer; }
.stages input, .sr-only { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
.stages label span { display: block; padding: 5px 12px; border-radius: 5px; color: var(--muted); font-size: 13px; font-weight: 550; }
.stages label:hover span, .controls button:hover { background: #30303c; color: white; }
.stages input:checked + span { background: #353043; color: #dfd7ff; }
.run :is(button, a):focus-visible, .stages input:focus-visible + span { outline: 2px solid var(--iris); outline-offset: 2px; }
.panes { display: grid; grid-template-columns: 1fr 1fr; }
.pane { min-width: 0; padding-block: 16px 20px; }
.pane + .pane { border-left: 1px solid var(--rule); }
.pane-title { margin: 0 18px 12px; color: var(--muted); font-size: 12px; }
.diff-count, .file-status { margin-left: auto; }
.diff-count { color: var(--red); }
.diff-count i { color: var(--green); font-style: normal; }
.source, .transcript { margin: 0; color: #edeaf5; font-size: 13px; line-height: 1.7; }
.line { display: grid; grid-template-columns: 16px minmax(0, 1fr); gap: 8px; padding: 2px 18px; }
.line > span { color: var(--muted); user-select: none; }
.line code { padding: 0; background: none; color: inherit; font: inherit; white-space: pre-wrap; overflow-wrap: anywhere; }
.line b { color: var(--iris); font-weight: 500; }
.line em { color: #ead2a5; font-style: normal; }
.line.removed { background: #33252d; }
.line.added { background: #1d312c; }
.removed > span, .transcript .fail { color: var(--red); }
.added > span, .transcript .pass { color: var(--green); }
.closed { margin: 0 18px; color: var(--muted); }
.transcript { padding: 0 18px; min-height: 6.8em; list-style: none; }
.transcript li { display: flex; gap: .6em; margin: 0; }
.transcript samp { font: inherit; overflow-wrap: anywhere; }
.prompt { color: var(--iris); }
.event { color: var(--muted); }
.transport { display: flex; align-items: center; justify-content: space-between; gap: 12px 20px; padding-block: 14px; border-top: 1px solid var(--rule); background: var(--panel); }
.transport p { margin: 0; max-width: 62ch; color: #cfced9; font-size: 13px; line-height: 1.5; }
.controls { flex-shrink: 0; gap: 4px; flex-wrap: wrap; }
.controls button { min-height: 34px; padding: 5px 10px; border-radius: 5px; font-size: 12px; font-weight: 600; }
.play { color: var(--muted); }
.next { border: 1px solid #585268; color: #e6dfff; }
@container (max-width: 700px) {
  .transport { align-items: flex-start; flex-direction: column; }
}
@container (max-width: 610px) {
  .panes { grid-template-columns: 1fr; }
  .pane + .pane { border-top: 1px solid var(--rule); border-left: 0; }
  .stages { gap: 2px; }
  .stages label span { padding-inline: 8px; }
  .pane { padding-block: 12px; }
}
</style>
