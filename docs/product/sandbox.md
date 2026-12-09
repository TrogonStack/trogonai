---
title: Sandbox
description: Give agents a workspace for running code. Follow an example lease, choose a provider and explore how commands, files and previews fit together.
layout: page
sidebar: false
aside: false
pageClass: sandbox-product
product:
  name: Sandbox
  tagline: Give an agent a workspace to run code, edit files and share a preview.
  order: 8
  status: in_progress
  icon: box
  color: "#0E7490"
capabilities:
  - icon: terminal
    title: Run commands and services
    text: Read a command's output and exit status, follow logs, or start a named process and reconnect to it. A terminal-capable worker can also open an interactive session.
  - icon: file-diff
    title: Work with files
    text: Read, write and search files, apply an edit that checks the expected text, or transfer a directory with checksum verification. Language-server helpers can query code inside the workspace.
  - icon: globe
    title: Share a running app
    text: Start a server, wait for readiness and request an expiring HTTP preview URL for its port. The gateway signs the URL when the operator enables previews.
  - icon: archive
    title: Pick up where a run left off
    text: Reconnect to a named sandbox, attach a drive or restore a snapshot on a compatible worker. A disk snapshot lets a new run reopen files. Resuming live processes requires a runtime that preserves them.
---

<script setup>
import { onMounted, onUnmounted } from 'vue'
import { withBase } from 'vitepress'
import SandboxShowcaseHero from '../.vitepress/theme/SandboxShowcaseHero.vue'
import SandboxRun from '../.vitepress/theme/SandboxRun.vue'
import SandboxProviders from '../.vitepress/theme/SandboxProviders.vue'
import SandboxLeaseRoute from '../.vitepress/theme/SandboxLeaseRoute.vue'
import SandboxStateMap from '../.vitepress/theme/SandboxStateMap.vue'
import SandboxLifecycle from '../.vitepress/theme/SandboxLifecycle.vue'
import SandboxCredentialFlow from '../.vitepress/theme/SandboxCredentialFlow.vue'
import Icon from '../.vitepress/theme/Icon.vue'

function openLinkedTopic() {
  const topic = document.getElementById(window.location.hash.slice(1))?.closest('details')
  if (topic) topic.open = true
}
onMounted(() => {
  openLinkedTopic()
  window.addEventListener('hashchange', openLinkedTopic)
})
onUnmounted(() => window.removeEventListener('hashchange', openLinkedTopic))
</script>

<div class="sandbox-landing">

<SandboxShowcaseHero :status="$frontmatter.product.status" />

<section class="chapter" aria-labelledby="take-a-failing-test-from-red-to-green">
<header class="spread">

## Repair a failing test {#take-a-failing-test-from-red-to-green}

Follow a Python checkout through a lease. Step through the change to inspect the
file, read the test output and see what survives when the worker pauses.

</header>

<SandboxRun />

</section>

<section class="chapter directory" aria-labelledby="providers">
<header class="spread">

## Choose a provider {#providers}

Ask for the capabilities your workload needs. The broker matches the request
to a connected worker. Your provider determines what runs and which files or
processes you can recover later.

</header>

<SandboxProviders />

<p class="reading-links"><a :href="withBase('/reference/sandbox-providers')">Compare provider requirements <Icon name="arrow-right" :size="15" /></a><a :href="withBase('/reference/sandbox/provider-option-matrix')">Inspect a worker’s capabilities <Icon name="arrow-right" :size="15" /></a></p>

</section>

<section class="chapter" aria-labelledby="lease-guide">
<header class="spread">

## Inside a lease {#lease-guide}

A lease gives a tenant time on a worker. Explore how the broker places a request,
how an agent reconnects and when the worker releases its resources.

</header>

<details class="topic" id="sandbox-protocols">
<summary>How does a request reach a worker?</summary>
<div class="topic-body vp-doc">

A web app calls `Sandbox.create`. An agent calls the `sandbox_lease` tool.
Both need a worker. Pick a route to follow the request to the lease broker
and see what the caller gets back when a worker accepts it.

<SandboxLeaseRoute />

Inspect the [lease request][lease-request] and [grant][lease-grant] fields, or
explore [how MCP connects an agent to its tools](./protocols.md#mcp-tools-and-context).

</div>
</details>

<details class="topic" id="what-a-lease-can-do">
<summary>What can an agent do in a workspace?</summary>
<div class="topic-body vp-doc">

A shell, an HTTP preview and a snapshot each require different worker
capabilities. Include the ones your application depends on when requesting
the lease.

<FeatureGrid :items="$frontmatter.capabilities" />

</div>
</details>

<details class="topic" id="sandbox-lifecycle">
<summary>How does a named workspace start and stop?</summary>
<div class="topic-body vp-doc">

A reviewer has finished testing a pull request. It can pause the sandbox
until the next comment, stop this run and keep the name for another, or delete
the workspace. Choose an action to trace what happens to its lease.

<SandboxStateMap />

Provisioning leaves the named sandbox in `Stopped`. Starting it binds a lease
and moves it to `Starting`. The worker's ready event for that lease moves it
to `Running`. A failed start can recover to `Stopped` or retry with a fresh
lease. [Named sandbox state transitions][entity-transitions]

</div>
</details>

<details class="topic" id="what-survives-the-end-of-a-session">
<summary>What survives a disconnect, pause or restore?</summary>
<div class="topic-body vp-doc">

A dropped connection, a paused guest and a deleted sandbox have different
consequences. Compare what happens to the lease, files and processes for each
action. [Lease ownership and completion](../architecture/sandbox-foundation.md#ownership-and-completion)

<SandboxLifecycle />

</div>
</details>

<details class="topic" id="how-credentials-reach-an-upstream-service">
<summary>How does a guest reach a private registry?</summary>
<div class="topic-body vp-doc">

Suppose a build needs a private package. The guest sends a placeholder. On a
worker configured for credential substitution, the egress proxy checks the
destination and request against its HTTPS transform rule. Follow an allowed
request to the registry, then switch to a denied request to see where it stops.

<SandboxCredentialFlow />

See the [egress proxy][egress] and [credential broker][credentials] for
supported policies and credential scopes.

</div>
</details>

<details class="topic" id="keep-workspace-data">
<summary>How can files outlive the lease?</summary>
<div class="topic-body vp-doc">

For files that need to outlive a lease, the volume library can pull an
object-store prefix into the workspace and write back changed files. A native
snapshot restores through the provider that captured it. Registry-backed
snapshots use OCI artifacts. When a released lease requests a snapshot, the
snapshot builder asks the worker for an export. Its publication pipeline can
scan the artifact, attach a software bill of materials and sign the manifest
before it records the digest.
[Publish a signed snapshot](../get-started/sandbox/publish-signed-snapshot.md) · [Restore a snapshot](../how-to/sandbox/restore-from-snapshot.md) · [Mount remote storage](../how-to/sandbox/mount-remote-storage.md)

</div>
</details>
</section>

<section class="chapter" aria-labelledby="build-with-sandbox">
<header class="spread">

## Build with Sandbox {#build-with-sandbox}

Start with a local lease, connect an application, or give an agent sandbox tools over MCP.

</header>

<nav class="guide-links" aria-label="Sandbox guides">
  <a :href="withBase('/get-started/sandbox/first-sandbox-lease')"><Icon name="terminal" />Run your first lease<Icon name="arrow-right" :size="16" /></a>
  <a :href="withBase('/how-to/sandbox/run-the-stack-locally')"><Icon name="boxes" />Start a local stack<Icon name="arrow-right" :size="16" /></a>
  <a :href="withBase('/reference/sandbox/documentation-map')"><Icon name="list" />Browse the documentation<Icon name="arrow-right" :size="16" /></a>
</nav>

<details class="topic" id="try-the-client-in-memory">
<summary>Try the TypeScript SDK in memory</summary>
<div class="topic-body vp-doc">

From a package that depends on `@trogonai/sandbox-ws-client` in the TypeScript
workspace, this example creates a lease, writes and reads a file, and releases
the lease even if a file operation fails. The in-memory client models these
operations without starting a guest or contacting a provider.

```ts
import { MemorySandboxClient, Sandbox, tenantId } from '@trogonai/sandbox-ws-client';

const client = new MemorySandboxClient();
const sandbox = await Sandbox.create(client, { tenant: tenantId('demo') });
try {
  await sandbox.writeFiles([{ path: '/work/result.txt', content: 'ready' }]);
  console.log(await sandbox.readFile({ path: '/work/result.txt' })); // ready
} finally {
  await sandbox.delete();
}
```

For real execution, connect a `SandboxWsClient` to your gateway and pass it
to the same `Sandbox.create` call. Use `requiredCapabilities` for features
your workload depends on. The development supervisor can start NATS, a broker,
a worker and the gateway from installed binaries. Select the memory worker to
exercise that route locally with scripted commands. [Gateway connection example][sdk] · [Development supervisor][dev]

</div>
</details>

<details class="topic" id="choose-a-way-in">
<summary>Compare SDK, CLI and operator interfaces</summary>
<div class="topic-body vp-doc">

A deployment needs NATS with JetStream, a configured broker and a worker that
can satisfy the lease. Choose the interface that fits how you work.

| Entry point | How to use it |
| --- | --- |
| A web app or Node service | Use the TypeScript `Sandbox` handle over WebSocket. A trusted backend exchanges the tenant API key for a short-lived session token that the browser can use. [TypeScript SDK][sdk] |
| A Rust service on NATS | Use the typed client to request leases, run commands, stream logs and wait for release. [Rust client][rust-client] |
| An agent that calls MCP tools | Run the stdio MCP server to expose sandbox operations to the agent over its existing tool interface. [MCP server][mcp] |
| A developer at the command line | Use the `sandbox` CLI to work with leases through the WebSocket gateway. [Sandbox CLI][cli] |
| An interactive shell | Connect over the SSH gateway to a worker that supports SSH attachment. [SSH gateway][ssh] |
| An operations dashboard | Inspect the tenant's leases, snapshot inventory, worker heartbeats and tags in the read-only dashboard. Sandbox services can also export OpenTelemetry traces and Prometheus metrics. [Dashboard][dashboard] · [Observability][observability] |
| An operator at the command line | Inspect live worker capabilities, drain a worker, set tenant limits and manage API keys through the operator CLI. [Operator CLI][admin] |

</div>
</details>

<details class="topic" id="sandbox-integrations">
<summary>Connect an app or deploy a worker</summary>
<div class="topic-body vp-doc">

Give an agent tools backed by a single sandbox, or start a web application
that hands a browser a short-lived gateway session.
[Agent tools][agent-tools] · [Hono example][hono] · [Next.js example][nextjs] · [AI app builder example][builder-example]

For a Rust application that only needs to run a local command under filesystem
and network restrictions, the policy execution library works without a broker.
Its command-line front end reads a settings file. [Policy execution library][policy] · [Policy CLI][policy-cli]

One development command can start the broker, gateway and Docker worker on
your machine. For a shared cluster, the Helm chart installs the control plane
and the workers you enable. [Run the local stack](../how-to/sandbox/run-the-stack-locally.md) · [Deploy with Helm](../how-to/sandbox/deploy.md)

</div>
</details>
</section>
</div>

[sdk]: https://github.com/TrogonStack/trogonai/tree/main/tsworkspace/packages/sandbox-ws-client
[hono]: https://github.com/TrogonStack/trogonai/tree/main/tsworkspace/packages/sandbox-example-hono
[nextjs]: https://github.com/TrogonStack/trogonai/tree/main/tsworkspace/packages/sandbox-example-nextjs
[builder-example]: https://github.com/TrogonStack/trogonai/tree/main/tsworkspace/packages/sandbox-example-ai-app-builder
[cli]: https://github.com/TrogonStack/trogonai/tree/main/tsworkspace/packages/sandbox-cli
[agent-tools]: https://github.com/TrogonStack/trogonai/tree/main/tsworkspace/packages/sandbox-agent-tools
[policy]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-policy-exec
[policy-cli]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-policy-cli
[rust-client]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-client
[lease-request]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/trogon-sandbox-contract/src/lease_request.rs
[lease-grant]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/trogon-sandbox-contract/src/lease_granted.rs
[mcp]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-mcp
[ssh]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-ssh-gateway
[dashboard]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-dashboard
[admin]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-admin
[observability]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-observability
[dev]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-dev
[egress]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-egress-proxy
[credentials]: https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-credential-broker
[entity-transitions]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/trogon-sandbox-protocol/src/entity_transition.rs

<style scoped>
:global(.sandbox-product) {
  --sandbox-paper: #faf9f6;
  --sandbox-ink: #211f25;
  --sandbox-secondary: #57545c;
  --sandbox-line: #d8d6d2;
  background: var(--sandbox-paper);
}
:global(.dark .sandbox-product) {
  --sandbox-paper: #171619;
  --sandbox-ink: #f1efea;
  --sandbox-secondary: #bbb7c1;
  --sandbox-line: #3b393f;
}
.sandbox-landing {
  width: min(1160px, calc(100% - clamp(36px, 9vw, 128px)));
  margin: 0 auto;
  padding-bottom: clamp(38px, 6vw, 84px);
  color: var(--sandbox-ink);
}
.chapter {
  padding: clamp(28px, 3.4vw, 46px) 0 clamp(44px, 5.4vw, 72px);
  border-top: 1px solid var(--sandbox-line);
}
.spread {
  display: grid;
  grid-template-columns: 1fr 1fr;
  align-items: baseline;
  gap: 24px;
  margin-bottom: clamp(22px, 3vw, 34px);
}
.spread h2 {
  margin: 0;
  font-size: clamp(32px, 3.8vw, 56px);
  font-weight: 560;
  letter-spacing: -.06em;
  line-height: 1.04;
}
.spread h2 :deep(.header-anchor) { display: none; }
.spread p {
  max-width: 55ch;
  margin: 0;
  justify-self: end;
  font-size: 15px;
  line-height: 1.55;
  color: var(--sandbox-secondary);
}
h2[id], .topic { scroll-margin-top: calc(var(--vp-nav-height) + 18px); }
.reading-links, .guide-links {
  display: flex;
  flex-wrap: wrap;
  gap: 12px 28px;
  margin: 20px 0 0;
}
.reading-links a, .guide-links a {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  color: var(--sandbox-ink);
  font-size: 14px;
  font-weight: 580;
}
.guide-links { margin: 0 0 28px; }
.guide-links a { padding: 8px 0; }
.reading-links a:hover, .guide-links a:hover, .topic summary:hover { color: var(--vp-c-brand-1); }
.topic { border-top: 1px solid var(--sandbox-line); }
.topic:last-child { border-bottom: 1px solid var(--sandbox-line); }
.topic > summary {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 18px;
  padding: 19px 2px;
  list-style: none;
  cursor: pointer;
  font-size: clamp(17px, 1.5vw, 21px);
  font-weight: 530;
  letter-spacing: -.025em;
  line-height: 1.4;
}
.topic > summary::-webkit-details-marker { display: none; }
.topic > summary::after {
  content: '';
  flex: 0 0 9px;
  height: 9px;
  border-right: 1.5px solid currentColor;
  border-bottom: 1.5px solid currentColor;
  transform: rotate(45deg);
  margin: 0 6px 4px 0;
}
.topic[open] > summary::after { transform: rotate(225deg); margin-bottom: -4px; }
.topic-body { min-width: 0; overflow-x: auto; padding: 0 2px 22px; }
.topic-body > p { max-width: 78ch; }
.sandbox-landing :is(a, summary):focus-visible { outline: 2px solid var(--vp-c-brand-1); outline-offset: 3px; }
@media (max-width: 700px) {
  .spread { grid-template-columns: 1fr; gap: 12px; }
  .spread p { justify-self: start; }
  .guide-links { flex-direction: column; align-items: flex-start; gap: 4px; }
}
</style>
