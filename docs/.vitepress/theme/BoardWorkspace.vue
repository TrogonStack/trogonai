<script setup lang="ts">
import { computed, onBeforeUnmount, ref, useId } from "vue";
import Icon from "./Icon.vue";

type Lane = "Todo" | "In progress" | "In review";
type WorkerState = "idle" | "running" | "completed";
type Issue = {
  id: number;
  title: string;
  label: string;
  lane: Lane;
  assignee: string;
  workerOwned: boolean;
  request: string;
  check: string;
  result: string;
  workerState: WorkerState;
};

const initialIssues: readonly Issue[] = [
  {
    id: 42, title: "Verify the upgrade guide", label: "Docs", lane: "Todo",
    assignee: "Mira Chen", workerOwned: false,
    request: "Does the upgrade guide include a rollback section?",
    check: "Find the rollback heading in the guide.",
    result: "The upgrade guide includes a rollback section.", workerState: "idle",
  },
  {
    id: 39, title: "Check the rollback steps", label: "Operations", lane: "Todo",
    assignee: "Ellis Reed", workerOwned: false,
    request: "Check whether the instructions identify the previous release.",
    check: "Inspect the rollback instructions.",
    result: "The instructions identify the previous release.", workerState: "idle",
  },
  {
    id: 41, title: "Test a clean installation", label: "Testing", lane: "In progress",
    assignee: "test-worker", workerOwned: true,
    request: "Can the release install into an empty workspace?",
    check: "Run the clean-install smoke test.",
    result: "The clean-install smoke test passed.", workerState: "idle",
  },
  {
    id: 38, title: "Build the release archive", label: "Packaging", lane: "In progress",
    assignee: "build-worker", workerOwned: true,
    request: "Check that the release archive contains the CLI binary.",
    check: "Read the release archive manifest.",
    result: "The archive manifest includes the CLI binary.", workerState: "idle",
  },
  {
    id: 40, title: "Review the migration notes", label: "Docs", lane: "In review",
    assignee: "Noa Park", workerOwned: false,
    request: "Do the migration notes list the changed settings?",
    check: "Compare the notes with the settings list.",
    result: "The migration notes cover each changed setting.", workerState: "completed",
  },
];

const lanes: { name: Lane; tone: string }[] = [
  { name: "Todo", tone: "todo" },
  { name: "In progress", tone: "progress" },
  { name: "In review", tone: "review" },
];
const workerActions = {
  idle: { label: "Run worker check", icon: "play" },
  running: { label: "Running check…", icon: "clock" },
  completed: { label: "Move to review", icon: "arrow-right" },
} satisfies Record<WorkerState, { label: string; icon: string }>;
const freshIssues = () => initialIssues.map(issue => ({ ...issue }));
const issues = ref(freshIssues());
const selectedId = ref(42);
const selected = computed(() => issues.value.find(issue => issue.id === selectedId.value)!);
const layout = ref<"board" | "list">("board");
const inspector = ref<HTMLElement>();
const inspectorId = useId();
const timers = new Set<ReturnType<typeof setTimeout>>();
const announcement = ref("");

function openIssue(issue: Issue) {
  selectedId.value = issue.id;
  if (inspector.value && inspector.value.offsetWidth === inspector.value.parentElement?.clientWidth) {
    inspector.value.focus({ preventScroll: true });
    inspector.value.scrollIntoView({ block: "nearest" });
  }
}

function runCheck(issue: Issue) {
  if (issue.workerState !== "idle") return;
  issue.workerState = "running";
  announcement.value = "Worker check running for issue " + issue.id;
  const timer = setTimeout(() => {
    timers.delete(timer);
    issue.workerState = "completed";
    announcement.value = "Worker check completed for issue " + issue.id + ". " + issue.result;
  }, 850);
  timers.add(timer);
}

function moveToReview(issue: Issue) {
  issue.lane = "In review";
  inspector.value?.focus({ preventScroll: true });
  announcement.value = "Moved issue " + issue.id + " to In review.";
}

function clearTimers() {
  for (const timer of timers) clearTimeout(timer);
  timers.clear();
}
function reset() {
  clearTimers();
  issues.value = freshIssues();
  selectedId.value = 42;
  layout.value = "board";
  announcement.value = "Demo reset.";
}
onBeforeUnmount(clearTimers);
</script>

<template>
  <section class="workspace" aria-label="Interactive release workspace">
    <header class="workspace-bar">
      <div class="workspace-crumb">
        <span class="workspace-mark"><i></i><i></i><i></i></span>
        <strong>Release engineering</strong><span class="slash">/</span><span class="workspace-name">Workspace</span>
      </div>
      <span class="demo-mode"><i></i> Interactive demo</span>
    </header>

    <div class="workspace-tools">
      <div class="view-title"><h2>Release triage</h2><span class="issue-count">{{ issues.length }} issues</span></div>
      <div class="tools-right">
        <div class="view-switch" aria-label="Issue layout" role="group">
          <button type="button" :aria-pressed="layout === 'board'" @click="layout = 'board'"><Icon name="layers" :size="14" />Board</button>
          <button type="button" :aria-pressed="layout === 'list'" @click="layout = 'list'"><Icon name="list" :size="14" />List</button>
        </div>
        <button type="button" class="reset" title="Reset demo" aria-label="Reset demo" @click="reset"><Icon name="rotate-ccw" :size="16" /></button>
      </div>
    </div>

    <div class="work-area">
      <div class="lanes" :class="{ 'list-view': layout === 'list' }">
        <section v-for="lane in lanes" :key="lane.name" class="lane" :data-tone="lane.tone" :aria-label="lane.name">
          <div class="lane-heading">
            <span class="status-symbol" aria-hidden="true"></span><h3>{{ lane.name }}</h3>
            <span class="lane-count">{{ issues.filter(issue => issue.lane === lane.name).length }}</span>
          </div>
          <div class="cards">
            <button v-for="issue in issues.filter(item => item.lane === lane.name)" :key="issue.id" type="button" class="issue-card"
              :aria-pressed="selectedId === issue.id" :aria-controls="inspectorId" @click="openIssue(issue)">
              <span class="card-meta">
                <span class="issue-id">#{{ issue.id }}<Icon v-if="selectedId === issue.id" name="panel-right-open" :size="13" /></span>
                <span class="tag" :data-label="issue.label">{{ issue.label }}</span>
              </span>
              <strong class="card-title">{{ issue.title }}</strong>
              <span class="owner">
                <span class="avatar" :class="{ machine: issue.workerOwned }" :data-person="issue.assignee">
                  <Icon v-if="issue.workerOwned" name="bot" :size="13" />
                  <template v-else>{{ issue.assignee.split(" ").map(word => word[0]).join("") }}</template>
                </span>
                <span>{{ issue.assignee }}</span>
              </span>
            </button>
            <span v-if="!issues.some(issue => issue.lane === lane.name)" class="empty-lane">No issues</span>
          </div>
        </section>
      </div>

      <aside :id="inspectorId" ref="inspector" class="inspector" tabindex="-1" :aria-label="'Issue details for ' + selected.title">
        <div class="detail-context"><span class="detail-path"><Icon name="panel-right-open" :size="14" /> Issue details</span><span class="issue-id">#{{ selected.id }}</span></div>
        <h3 class="detail-title">{{ selected.title }}</h3>
        <div class="detail-status"><span class="status-symbol" :data-tone="lanes.find(lane => lane.name === selected.lane)?.tone" aria-hidden="true"></span>{{ selected.lane }}</div>
        <div class="discussion">
          <div class="discussion-author"><span class="avatar">MC</span><strong>Mira Chen</strong></div>
          <p>{{ selected.request }}</p>
        </div>
        <div class="worker-box" :data-state="selected.workerState">
          <div class="worker-name"><Icon name="terminal" :size="16" /><strong>release-worker</strong>
            <span v-if="selected.workerState === 'completed'" class="completed"><Icon name="circle-check" :size="13" />Passed</span>
          </div>
          <p>{{ selected.workerState === "completed" ? selected.result : selected.check }}</p>
          <button v-if="selected.workerState !== 'completed' || selected.lane !== 'In review'"
            type="button" class="worker-action" :aria-disabled="selected.workerState === 'running'"
            @click="selected.workerState === 'completed' ? moveToReview(selected) : runCheck(selected)">
            <Icon :name="workerActions[selected.workerState].icon" :size="15" />
            {{ workerActions[selected.workerState].label }}
          </button>
          <span v-else class="reviewed"><Icon name="check" :size="14" /> Ready for review</span>
        </div>
      </aside>
    </div>
    <span class="sr-only" role="status">{{ announcement }}</span>
  </section>
</template>

<style scoped>
.workspace {
  --paper: #fff; --canvas: #f5f4f9; --ink: #242131; --muted: #696577; --line: #e0dde8;
  --accent: #6b4bc9; --control: #f4f1f8;
  color: var(--ink); background: var(--paper); border: 1px solid var(--line); border-radius: 16px;
  box-shadow: 0 18px 56px -38px #38276160, 0 3px 12px -7px #241c3a22; overflow: hidden;
  font-family: var(--vp-font-family-base); line-height: 1.4; container-type: inline-size; text-align: left;
}
.dark .workspace {
  --paper: #22202e; --canvas: #181722; --ink: #efedf6; --muted: #b3adbf; --line: #393545;
  --accent: #b49aff; --control: #2c2839;
}
.workspace button { font: inherit; cursor: pointer; }
.workspace button:focus-visible, .inspector:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
.workspace :is(h2,h3,p) { margin: 0; border: 0; padding: 0; }
.workspace-bar, .workspace-tools, .workspace-crumb, .demo-mode, .view-title, .tools-right, .view-switch,
.view-switch button, .lane-heading, .card-meta, .owner, .detail-context, .detail-path, .detail-status,
.discussion-author, .worker-name, .worker-action, .reviewed { display: flex; align-items: center; }
.workspace-bar {
  justify-content: space-between; padding: 11px 20px; gap: 14px; color: #fff;
  background: linear-gradient(105deg, #282337, #373046 80%, #393044); font-size: 12px;
}
.workspace-crumb { gap: 11px; min-width: 0; }
.workspace-crumb strong { font-weight: 600; }
.workspace-mark { width: 25px; height: 25px; background: #a790ff; display: flex; align-items: flex-start; justify-content: center; gap: 2px; padding: 6px 4px; border-radius: 6px; transform: rotate(-4deg); }
.workspace-mark i { width: 3px; background: #372458; border-radius: 1px; height: 8px; }
.workspace-mark i:nth-child(2) { height: 13px; }
.workspace-mark i:nth-child(3) { height: 10px; }
.slash { color: #9386a5; }
.workspace-name { color: #dbd5e4; }
.demo-mode { gap: 7px; color: #eee9f4; font-size: 11px; }
.demo-mode i { width: 6px; height: 6px; border-radius: 50%; background: #bfd4b9; }
.workspace-tools { justify-content: space-between; gap: 12px; padding: 19px 21px; border-bottom: 1px solid var(--line); }
.view-title, .tools-right { gap: 12px; }
.workspace h2 { font-size: clamp(20px, 2.5cqi, 27px); line-height: 1.15; letter-spacing: -.045em; font-weight: 650; }
.issue-count, .lane-count, .issue-id { font-family: var(--vp-font-family-mono); }
.issue-count { color: var(--muted); font-size: 12px; }
.view-switch { background: var(--control); border: 1px solid var(--line); border-radius: 7px; padding: 2px; gap: 1px; }
.view-switch button { gap: 6px; border-radius: 4px; padding: 5px 10px; font-size: 12px; color: var(--muted); font-weight: 550; }
.view-switch button[aria-pressed="true"] { background: var(--paper); color: var(--ink); box-shadow: 0 1px 4px #1e143324; }
.reset { color: var(--muted); padding: 7px; border-radius: 6px; display: grid; place-items: center; }
.reset:hover { background: var(--control); color: var(--ink); }
.work-area { display: grid; grid-template-columns: minmax(0, 1fr) clamp(238px, 26%, 306px); }
.lanes { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 12px; padding: 17px; background: var(--canvas); }
.lane { min-width: 0; }
.lane-heading { gap: 6px; min-height: 24px; margin-bottom: 9px; }
.lane-heading h3 { font-size: 14px; line-height: 1.3; font-weight: 650; letter-spacing: -.015em; }
.status-symbol { display: inline-block; flex: none; width: 12px; height: 12px; border-radius: 50%; border: 1.6px solid currentColor; }
[data-tone="todo"] { --status: #80798f; }
[data-tone="progress"] { --status: #ad741c; }
[data-tone="review"] { --status: #8a62c2; }
.dark [data-tone="todo"] { --status: #a8a0b7; }
.dark [data-tone="progress"] { --status: #dbb16b; }
.dark [data-tone="review"] { --status: #baa0dc; }
.status-symbol { color: var(--status); }
[data-tone="progress"] .status-symbol, .status-symbol[data-tone="progress"] { background: linear-gradient(90deg,currentColor 50%,transparent 50%); }
[data-tone="review"] .status-symbol, .status-symbol[data-tone="review"] { background: radial-gradient(circle,currentColor 35%,transparent 40%); }
.lane-count { font-size: 11.5px; color: var(--muted); margin-left: 3px; }
.cards { display: grid; gap: 9px; }
.issue-card {
  display: flex; flex-direction: column; align-items: stretch; gap: 10px; min-width: 0;
  color: var(--ink); background: var(--paper); padding: 14px; border: 1px solid var(--line);
  border-radius: 9px; text-align: left; box-shadow: 0 1px 2px #20193808; position: relative;
  transition: background-color 120ms ease-out;
}
@media (hover: hover) {
  .issue-card[aria-pressed="false"]:hover {
    background-color: color-mix(in srgb, var(--muted) 8%, var(--paper));
  }
}
.issue-card[aria-pressed="true"] {
  background: color-mix(in srgb, var(--muted) 14%, var(--paper));
  border-color: transparent;
  box-shadow: none;
}
.workspace .issue-card:focus-visible { outline: none; }
.issue-card:focus-visible .card-title { text-decoration: underline 2px; text-underline-offset: 4px; }
.card-meta { justify-content: space-between; gap: 4px; }
.card-meta .issue-id { display: inline-flex; align-items: center; gap: 5px; }
.issue-id { font-size: 12px; color: var(--muted); letter-spacing: .015em; }
.tag { border-radius: 4px; padding: 2px 5px; font-size: 11.5px; line-height: 1.35; font-weight: 550; background: #f2f0f8; color: #6f627d; }
.tag[data-label="Testing"] { background: #e6f2ed; color: #276959; }
.tag[data-label="Operations"] { background: #f7ecdf; color: #81582d; }
.tag[data-label="Packaging"] { background: #e8eef9; color: #405d89; }
.dark .tag { color: #e2d6ed; background: #3d3348; }
.dark .tag[data-label="Testing"] { color: #b1e4d4; background: #283f39; }
.dark .tag[data-label="Operations"] { color: #f4d3a7; background: #413627; }
.dark .tag[data-label="Packaging"] { color: #bfd7f8; background: #2d384b; }
.card-title { font-size: clamp(15px,1.45cqi,16px); font-weight: 600; line-height: 1.35; letter-spacing: -.025em; }
.owner { gap: 6px; color: var(--muted); font-size: 12px; }
.avatar { width: 23px; height: 23px; flex: none; border-radius: 50%; display: inline-grid; place-items: center; background: #f3dac8; color: #754c38; font-size: 9px; font-weight: 700; }
.avatar[data-person="Ellis Reed"] { background: #dce7f8; color: #4c6082; }
.avatar[data-person="Noa Park"] { background: #d7e8d9; color: #4c6b4f; }
.avatar.machine { border-radius: 5px; color: #644b98; background: #e8e1f6; }
.empty-lane { padding: 14px 0; color: var(--muted); font-size: 12px; }
.inspector { padding: 17px 18px 18px; border-left: 1px solid var(--line); min-width: 0; scroll-margin-top: 80px; }
.detail-context { justify-content: space-between; gap: 8px; color: var(--muted); font-size: 12px; }
.detail-path { gap: 6px; }
.workspace .detail-title { margin: 14px 0 8px; font-size: clamp(19px,1.9cqi,23px); line-height: 1.12; font-weight: 650; letter-spacing: -.045em; }
.detail-status { gap: 5px; color: var(--muted); font-size: 12px; }
.detail-status .status-symbol { width: 10px; height: 10px; }
.discussion { margin: 15px 0 12px; padding-top: 14px; border-top: 1px solid var(--line); }
.discussion-author { gap: 7px; font-size: 12px; }
.discussion p, .worker-box p { margin-top: 7px; font-size: 13px; line-height: 1.5; }
.worker-box {
  --terminal: var(--accent);
  padding: 13px; border: 1px solid color-mix(in srgb,var(--terminal) 29%,var(--line)); border-radius: 9px;
  background: linear-gradient(135deg, color-mix(in srgb,var(--terminal) 11%,var(--paper)), color-mix(in srgb,var(--terminal) 5%,var(--paper)));
}
.worker-box[data-state="completed"] { --terminal: #22765d; }
.dark .worker-box[data-state="completed"] { --terminal: #80d9b2; }
.worker-name { gap: 7px; color: var(--terminal); }
.worker-name strong { font: 600 12px/1.3 var(--vp-font-family-mono); color: var(--ink); }
.worker-box p { color: var(--ink); }
.worker-box .completed { display: inline-flex; align-items: center; gap: 3px; margin-left: auto; color: var(--terminal); font-size: 11px; font-weight: 650; }
.workspace .worker-action { justify-content: center; gap: 8px; margin-top: 12px; padding: 9px; border-radius: 6px; width: 100%; font-size: 13px; font-weight: 600; background: #6848ba; color: #fff; }
.workspace .worker-action:hover { background: #5737a9; }
.workspace .worker-action[aria-disabled="true"] { cursor: wait; opacity: .78; }
.workspace .worker-action:focus-visible { outline: 2px solid var(--ink); outline-offset: 2px; }
.reviewed { gap: 6px; color: var(--muted); font-size: 12px; margin-top: 10px; }
.sr-only { position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
.lanes.list-view { grid-template-columns: 1fr; align-content: start; gap: 12px; }
.list-view .lane-heading { margin-bottom: 4px; }
.list-view .cards { gap: 3px; }
.list-view .issue-card { display: grid; grid-template-columns: 105px minmax(0,1fr) 110px; align-items: center; gap: 12px; padding: 7px 10px; }
.list-view .card-meta { justify-content: start; gap: 6px; }
@container (max-width: 850px) {
  .work-area { grid-template-columns: minmax(0,1fr) 220px; }
  .lanes { gap: 7px; padding: 12px; }
  .issue-card { padding: 9px; }
  .card-meta { flex-wrap: wrap; }
  .inspector { padding: 14px; }
}
@container (max-width: 720px) {
  .work-area { grid-template-columns: 1fr; }
  .inspector { border-left: none; border-top: 1px solid var(--line); }
  .workspace-tools { padding: 14px; }
  .workspace-bar { padding: 10px 14px; }
  .list-view .issue-card { grid-template-columns: 105px minmax(0,1fr) 110px; }
}
@container (max-width: 480px) {
  .workspace-tools { gap: 6px; }
  .view-title, .tools-right { gap: 5px; }
  .issue-count, .workspace-name, .slash { display: none; }
  .workspace-crumb { gap: 6px; }
  .workspace-tools .view-switch button { padding: 5px; }
  .lanes:not(.list-view) { display: flex; overflow-x: auto; scroll-snap-type: x proximity; }
  .lanes:not(.list-view) .lane { flex: 0 0 68%; scroll-snap-align: center; }
  .list-view .issue-card { grid-template-columns: minmax(72px,auto) minmax(0,1fr); }
  .list-view .owner { display: none; }
}
@media (prefers-reduced-motion: reduce) { .issue-card { transition: none; } }
</style>
