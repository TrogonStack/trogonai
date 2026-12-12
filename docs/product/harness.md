---
title: Harness
description: Embed an agent session through the native Rust SDK or a WebAssembly component. Give it a model, workspace tools and explicit permissions.
aside: false
pageClass: wide-page
product:
  name: Harness
  tagline: Embed a coding agent in Rust or WebAssembly and choose what it can access.
  order: 10
  status: public_preview
  icon: cpu
  color: "#4F46E5"
---

<script setup>
import HarnessEmbedding from '../.vitepress/theme/HarnessEmbedding.vue'
import HarnessPermissions from '../.vitepress/theme/HarnessPermissions.vue'
import HarnessInterfaces from '../.vitepress/theme/HarnessInterfaces.vue'
import HarnessLoop from '../.vitepress/theme/HarnessLoop.vue'
import HarnessRepair from '../.vitepress/theme/HarnessRepair.vue'
</script>

<ProductHeader />

<HarnessEmbedding />

[Use the Rust SDK](../how-to/harness/use-the-rust-sdk.md) · [Verify a Wasm session](../how-to/harness/embed-session.md) · [Run your first turn](../get-started/harness/first-turn.md)

## Open a session from your application

Link `trogonai-harness-sdk` and `trogonai-harness-sdk-native` as local path dependencies. This experimental Rust API takes an absolute workspace path, a model ID and your own `StreamProvider`. Build the Wasm read and search tools before compiling the native adapter. [Rust SDK setup](../how-to/harness/use-the-rust-sdk.md#build-the-file-tools)

A component host loads `trogonai-embed.wasm` and calls its versioned WIT interface. The host links capabilities for tools, storage and provider access. Each opened session exposes its own event stream.

::: code-group

```rust [Rust SDK]
use trogonai::{Prompt, RequestId, System};
use trogonai_native::LocalHost;

let system = System::builder()
    .host(LocalHost::read_only(workspace)?.profile()?)
    .model(model)
    .provider(provider)
    .build()?;
let session = system.open().await?;
let prompt = Prompt::identified(RequestId::new("inspect-1")?, "Read proof.txt");
let outcome = session.start(prompt).await?.finish().await?;
```

```text [Wasm session API · WIT excerpt]
interface agent {
  resource session {
    prompt: async func(request-id: string, text: string,
      images: list<embedded-image>) -> command-result;
    events: async func(after-seq: option<u64>)
      -> result<stream<session-event>, session-error>;
  }
  open: async func(configuration: option<list<u8>>)
    -> result<session, session-error>;
}
```

:::

In the Rust example, `finish()` drives the turn on your local executor. The component API comes from the `embed` world in `trogonstack:trogonai@0.1.0`. [Complete Rust example](../how-to/harness/use-the-rust-sdk.md#open-a-read-only-session) · [Full WIT definition](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/wit/embed.wit) · [Wasmtime host example](../how-to/harness/embed-session.md)

## Decide what the agent can access

A host grant determines which tools exist. A session rule determines whether a particular call can go ahead. Try the same `read_file` request under different rules in the Rust SDK's read-only profile.

<HarnessPermissions />

The native read-only profile exposes reads and searches within the admitted directory. The Wasmtime loader rejects guest filesystem imports, and its default HTTP handler denies network access. A host that enables provider calls owns the transport and its credentials. [Security boundaries](../architecture/harness/security-boundaries.md) · [Component grants](../reference/harness/component-delivery.md)

## Give the agent a definition of done

<HarnessLoop />

A **task contract** tells the Harness which checks to run when the agent claims a repair. These calendar runs also asked for a check at the step limit. Both stopped after four steps. Switch runs to see the tools each used and what the checker found in the saved file.

<HarnessRepair />

[Reproduce the calendar repair](https://github.com/TrogonStack/trogonai/blob/main/experiments/harness-benchmarks/calendar-repair/README.md#use-the-contract) · [Write a task contract](../reference/harness/headless-output.md#task-contracts)

## Choose where to run a turn

<HarnessInterfaces />

<details id="bring-a-model-and-tools">
<summary>Model providers and tool backends</summary>

Choose Anthropic, OpenRouter or OpenCode, or configure an endpoint that speaks
Anthropic Messages, OpenAI Chat Completions or OpenAI Responses. The native
release bundles file tools. Connect an MCP server for workspace-specific tools,
or select a Docker image to run headless shell commands in a container.
[Provider settings](../reference/harness/formats.md#configured-providers) · [MCP transports](../reference/harness/protocols.md#mcp-trogonai-is-the-client) · [Docker execution](../how-to/harness/docker-execution.md)

</details>

The preview covers the local agent and its integration interfaces. Check the [release surface](../reference/harness/release.md) for supported platforms, or browse the [Harness documentation map](../reference/harness/documentation-map.md).
