<script setup lang="ts">
import { computed, ref, useId } from "vue";
import { withBase } from "vitepress";
import Icon from "./Icon.vue";

const id = useId();
const writable = ref(true);
const childEdited = ref(false);
const peerProbe = ref(false);

const commandSteps = [
  {
    label: "Create",
    command: [
      'sandbox create --image "$IMAGE" \\',
      '  --provider darwin_vm --guest darwin/arm64 \\',
      '  --execution-mode native --network-policy deny-all',
    ].join("\n"),
    message: "Use your configured Darwin image and save the returned lease ID.",
  },
  {
    label: "Run",
    command: 'sandbox exec "$LEASE_ID" -- uname -s -m',
    output: "Darwin arm64",
    message: "uname reports the guest’s operating system and architecture.",
  },
  {
    label: "Release",
    command: 'sandbox remove "$LEASE_ID"',
    message: "Releasing the lease tears down the guest and its temporary disk.",
  },
] as const;
const stepIndex = ref(1);
const step = computed(() => commandSteps[stepIndex.value]);

const previewOutcomes = {
  Active: "The gateway forwards the request.",
  Expired: "The signed URL has expired.",
  Released: "The lease has ended. Access is revoked.",
} as const;

const preview = ref<keyof typeof previewOutcomes>("Active");
</script>

<template>
  <div class="darwin-cards">
    <article class="demo native">
      <div class="intro">
        <h3>Run a native Darwin command</h3>
        <p>Start an ARM64 guest on Apple Silicon, run a command inside the VM, and release the lease when it finishes.</p>
      </div>
      <div class="terminal">
        <div class="terminal-bar"><Icon name="terminal" :size="16" /> Darwin CLI example</div>
        <fieldset class="choices command-steps">
          <legend class="sr-only">Darwin command stage</legend>
          <label v-for="(item, index) in commandSteps" :key="item.label">
            <input v-model="stepIndex" type="radio" :name="id + '-command'" :value="index" />
            <span>{{ item.label }}</span>
          </label>
        </fieldset>
        <div class="transcript" aria-live="polite" aria-atomic="true">
          <div class="shell-line"><span aria-hidden="true">$</span><code>{{ step.command }}</code></div>
          <samp v-if="'output' in step">{{ step.output }}</samp>
          <p>{{ step.message }}</p>
        </div>
      </div>
      <a class="example-link" :href="withBase('/how-to/sandbox/run-a-darwin-worker')">
        Run a Darwin worker <Icon name="arrow-right" :size="15" />
      </a>
    </article>

    <article class="demo workspace">
      <div class="intro">
        <h3>Share a live workspace</h3>
        <p>The guest opens a host folder at <code>/workspace</code>. Switch the operator’s grant to see whether the guest can save its edit back to the host.</p>
        <fieldset class="choices">
          <legend class="sr-only">Workspace grant for the example</legend>
          <label v-for="grant in [false, true]" :key="String(grant)">
            <input v-model="writable" type="radio" :name="id + '-grant'" :value="grant" />
            <span>{{ grant ? 'Writable' : 'Read-only' }}</span>
          </label>
        </fieldset>
      </div>
      <div class="canvas file-canvas" aria-live="polite" aria-atomic="true">
        <div class="file-pair">
          <div class="file-pane">
            <div class="pane-label"><Icon name="server" :size="15" /> Host folder</div>
            <span class="path">project/status.txt</span>
            <samp>{{ writable ? 'ready' : 'draft' }}</samp>
          </div>
          <div class="bridge" aria-hidden="true"><Icon :name="writable ? 'repeat' : 'lock'" :size="15" /></div>
          <div class="file-pane guest">
            <div class="pane-label"><Icon name="cpu" :size="15" /> Darwin guest</div>
            <span class="path">/workspace/status.txt</span>
            <samp>{{ writable ? 'ready' : 'draft' }}</samp>
          </div>
        </div>
        <div class="result"><Icon :name="writable ? 'check' : 'lock'" :size="14" />{{ writable ? 'Guest edit visible on the host' : 'Guest write refused' }}</div>
      </div>
    </article>

    <article class="demo isolation">
      <div class="intro">
        <h3>One VM per lease</h3>
        <p>The worker authenticates each guest with lease-specific mutual TLS. With deny-all networking, a guest cannot reach a peer’s listener.</p>
      </div>
      <div class="canvas boundary-canvas" aria-live="polite" aria-atomic="true">
        <div class="worker"><Icon name="lock" :size="14" /> Worker control over mutual TLS</div>
        <div class="file-pair">
          <div class="file-pane"><div class="pane-label"><Icon name="cpu" :size="15" /> Lease A</div><samp>Darwin VM</samp></div>
          <div class="bridge" :class="{ blocked: peerProbe }" aria-hidden="true">
            <Icon :name="peerProbe ? 'ban' : 'lock'" :size="15" />
          </div>
          <div class="file-pane"><div class="pane-label"><Icon name="cpu" :size="15" /> Lease B</div><samp>Darwin VM</samp></div>
        </div>
        <div class="result" :class="{ blocked: peerProbe }">{{ peerProbe ? 'Peer connection blocked' : 'Deny-all networking' }}</div>
      </div>
      <button type="button" class="action" @click="peerProbe = !peerProbe">
        <Icon :name="peerProbe ? 'rotate-ccw' : 'network'" :size="15" />
        {{ peerProbe ? 'Reset isolation example' : 'Try a peer connection' }}
      </button>
    </article>

    <article class="demo">
      <div class="intro">
        <h3>Fork a disk</h3>
        <p>A cold fork boots a new guest from the captured disk. Try editing its copy. Capture requires an idle CPU-only lease without live mounts or Metal.</p>
      </div>
      <div class="canvas branch-canvas" aria-live="polite" aria-atomic="true">
        <div class="source"><Icon name="archive" :size="15" /> Disk snapshot <samp>draft</samp></div>
        <div class="branches">
          <div class="branch"><span>Parent disk</span><samp>draft</samp></div>
          <div class="branch" :class="{ changed: childEdited }"><span>Child disk</span><samp>{{ childEdited ? 'ready' : 'draft' }}</samp></div>
        </div>
      </div>
      <button type="button" class="action" @click="childEdited = !childEdited">
        <Icon :name="childEdited ? 'rotate-ccw' : 'file-diff'" :size="15" />
        {{ childEdited ? 'Reset fork example' : 'Edit the child’s file' }}
      </button>
    </article>

    <article class="demo">
      <div class="intro">
        <h3>Preview a guest service</h3>
        <p>Declare the HTTP port when creating the lease. A signed URL lets a reviewer reach an app listening on guest loopback.</p>
      </div>
      <div class="canvas preview-canvas" aria-live="polite" aria-atomic="true">
        <div class="preview-route">
          <span class="endpoint"><Icon name="key-round" :size="18" />Signed URL</span>
          <span class="route-line" :class="{ blocked: preview !== 'Active' }" aria-hidden="true">
            <Icon :name="preview === 'Active' ? 'arrow-right' : 'ban'" :size="17" />
          </span>
          <span class="endpoint"><Icon name="server" :size="18" /><samp>:18080</samp></span>
        </div>
        <div class="result">{{ previewOutcomes[preview] }}</div>
      </div>
      <fieldset class="choices">
        <legend class="sr-only">Preview access in the example</legend>
        <label v-for="(_, state) in previewOutcomes" :key="state">
          <input v-model="preview" type="radio" :name="id + '-preview'" :value="state" />
          <span>{{ state }}</span>
        </label>
      </fieldset>
    </article>
  </div>
</template>

<style scoped>
.darwin-cards {
  --accent: #5739ba;
  --surface: color-mix(in srgb, var(--vp-c-bg) 94%, var(--accent));
  --line: color-mix(in srgb, var(--accent) 22%, var(--vp-c-divider));
  --node: var(--vp-c-bg);
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  container-type: inline-size;
  gap: 16px;
  margin-block: 24px;
  line-height: 1.45;
}
.dark .darwin-cards { --accent: #bca6ff; }
.demo {
  display: flex;
  min-width: 0;
  flex-direction: column;
  align-items: flex-start;
  gap: 18px;
  padding: clamp(18px, 2.4vw, 28px);
  border: 1px solid var(--vp-c-divider);
  border-radius: 16px;
  background: var(--vp-c-bg);
}
.native {
  grid-row: span 2;
  justify-content: center;
}
.terminal {
  align-self: stretch;
  min-width: 0;
  overflow: hidden;
  border: 1px solid #3d3b4e;
  border-radius: 10px;
  background: #191820;
  color: #f3effa;
}
.terminal-bar, .worker {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  font-weight: 620;
}
.terminal-bar {
  padding: 12px 14px;
  border-bottom: 1px solid #3d3b4e;
  color: #ddd1ff;
  background: #242230;
}
.terminal .command-steps {
  display: flex;
  padding: 5px 10px;
  border-width: 0 0 1px;
  border-color: #3d3b4e;
  border-radius: 0;
}
.terminal .command-steps span { color: #d5cfdf; }
.terminal .command-steps label:hover span { color: #fff; background: #343043; }
.terminal .command-steps input:checked + span { color: #f0e7ff; background: #3b3159; }
.terminal .command-steps input:focus-visible + span { outline-color: #bca6ff; }
.transcript { display: grid; align-content: start; gap: 8px; min-height: 155px; padding: 14px; }
.shell-line { display: flex; gap: 8px; color: #c7b1ff; font: 13px/1.55 var(--vp-font-family-mono); }
.shell-line code { padding: 0; color: #f3effa; background: none; white-space: pre-wrap; overflow-wrap: anywhere; }
.transcript samp { padding-left: 16px; color: #a1e5ca; }
.transcript p { margin: 0; color: #c6becf; font-size: 12px; line-height: 1.5; }
.example-link { display: inline-flex; gap: 6px; align-items: center; font-size: 13px; }
.worker {
  justify-content: center;
  margin-bottom: 12px;
  color: var(--accent);
}
.intro h3 {
  margin: 0;
  color: var(--vp-c-text-1);
  font-size: 22px;
  letter-spacing: -.035em;
  line-height: 1.2;
}
.intro p {
  margin: 8px 0 0;
  color: var(--vp-c-text-2);
  font-size: 14px;
  line-height: 1.55;
}
.intro .choices { margin-top: 16px; }
.canvas {
  display: grid;
  align-content: center;
  align-self: stretch;
  min-height: 130px;
  margin-top: auto;
  padding: 20px;
  border: 1px solid var(--line);
  border-radius: 12px;
  background-color: var(--surface);
  background-image: radial-gradient(var(--line) .75px, transparent .85px);
  background-size: 12px 12px;
}
.file-canvas { min-height: 164px; margin-top: 0; }
.file-pair, .preview-route {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 32px minmax(0, 1fr);
  align-items: center;
}
.file-pane, .branch, .source {
  border: 1px solid var(--line);
  border-radius: 7px;
  background: var(--node);
}
.file-pane { display: grid; min-width: 0; padding: 10px; gap: 6px; }
.pane-label, .result, .source, .action, .endpoint {
  display: flex;
  align-items: center;
  gap: 6px;
}
.pane-label, .source, .endpoint, .branch span {
  color: var(--vp-c-text-1);
  font-size: 12px;
  font-weight: 650;
}
.guest { border-color: var(--accent); }
.guest .pane-label, .changed samp { color: var(--accent); }
.path, samp { font-family: var(--vp-font-family-mono); }
.path { overflow-wrap: anywhere; color: var(--vp-c-text-2); font-size: 11px; }
samp { color: var(--vp-c-text-1); font-size: 13px; }
.bridge, .route-line {
  display: grid;
  place-items: center;
  color: var(--accent);
  background: linear-gradient(var(--accent), var(--accent)) center / 100% 1px no-repeat;
}
.bridge :deep(svg), .route-line :deep(svg) { background: var(--surface); }
.result {
  justify-content: center;
  margin-top: 12px;
  min-height: 18px;
  color: var(--accent);
  font-size: 12px;
  font-weight: 650;
  text-align: center;
}
.boundary-canvas .blocked { color: var(--vp-c-text-2); }
.bridge.blocked { background: none; }
.source { justify-self: center; padding: 5px 9px; }
.source samp { margin-left: 4px; }
.branches {
  display: grid;
  position: relative;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  column-gap: 16px;
  padding-top: 20px;
}
.branches::before, .branch::before {
  position: absolute;
  content: "";
  border-color: var(--accent);
  border-style: solid;
}
.branches::before { top: 0; left: 50%; height: 10px; border-width: 0 0 0 1px; }
.branch { position: relative; display: grid; gap: 2px; justify-items: center; padding: 5px; }
.branch::before { top: -11px; height: 10px; width: calc(50% + 9px); }
.branch:first-child::before { left: 50%; border-width: 1px 0 0 1px; border-top-left-radius: 4px; }
.branch:last-child::before { right: 50%; border-width: 1px 1px 0 0; border-top-right-radius: 4px; }
.changed { border-color: var(--accent); }
.endpoint { flex-direction: column; padding: 8px 4px; }
.endpoint :deep(svg) { color: var(--accent); }
.route-line.blocked { color: var(--vp-c-text-2); background: none; border-top: 1px dashed currentColor; height: 0; }
.route-line.blocked :deep(svg) { transform: translateY(-50%); }
.choices { display: inline-flex; flex-wrap: wrap; gap: 3px; margin: 0; padding: 3px; border: 1px solid var(--vp-c-divider); border-radius: 7px; }
.choices label { position: relative; cursor: pointer; }
.choices input { position: absolute; inset: 0; margin: 0; opacity: 0; cursor: pointer; }
.choices label span, .action {
  display: inline-flex;
  justify-content: center;
  align-items: center;
  min-height: 34px;
  padding: 4px 10px;
  border-radius: 4px;
  color: var(--vp-c-text-2);
  font-size: 13px;
  font-weight: 600;
}
.action { min-height: 42px; padding-inline: 12px; border: 1px solid var(--vp-c-divider); border-radius: 7px; color: var(--accent); }
.choices label:hover span, .action:hover { background: var(--surface); }
.choices input:checked + span { background: var(--accent); color: var(--node); }
.choices input:focus-visible + span, .action:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
.sr-only { position: absolute; width: 1px; height: 1px; padding: 0; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
@container (max-width: 620px) {
  .demo { grid-column: 1 / -1; }
  .native { grid-row: auto; }
  .canvas { padding: 14px; }
}
</style>
