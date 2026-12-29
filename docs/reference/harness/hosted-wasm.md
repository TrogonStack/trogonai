# Hosted ACP in a component

`trogonai-agent hosted-acp` can run its turn inside a WebAssembly component.
The [hosted protocol](hosted-acp.md) is the same on both paths. The client still
owns the conversation, the tools and every approval.

## Turn it on

Build the component, then name it by absolute path in the launch environment.

```sh
mise run harness:component-hosted-acp
export TROGONAI_HOSTED_COMPONENT="$PWD/rsworkspace/target/components/trogonai-hosted-acp.wasm"
```

Set `TROGONAI_HOSTED_PROVIDER` and `TROGONAI_HOSTED_PROXY_KEY` as for a native
launch. With `TROGONAI_HOSTED_COMPONENT` unset, the turn runs natively.

A named component that is missing, malformed or asks for more than the
`hosted-acp` world ends the process with a failure status and a reason on
standard error. The launcher never retries the turn natively. An empty value and
a relative path are failures too. So is a launch that also sets
`TROGONAI_HOSTED_HOOK_COMPONENT`, because the guest cannot run lifecycle hooks.

The launcher compiles the component on every start and keeps no cache. Allow
for that delay before the `initialize` response.

Use a component built from the same revision as the launcher. The launcher does
not check who built the file, so give it a path only trusted users can write.

## What the guest can reach

| Import | Use |
| --- | --- |
| `wasi:cli/stdin`, `wasi:cli/stdout` | The ACP connection |
| `wasi:clocks/system-clock`, `wasi:clocks/monotonic-clock` | Deadlines |
| `wasi:random/random` | Session identifiers |
| `trogonstack:trogonai/hosted-model` | One POST to the model route the host pinned |

The guest has no network, filesystem, environment, process, profile, store or
native tool import. The build task refuses a component that lists any other
import, and the launcher links nothing else.

## What the host keeps

- **Credential.** The guest receives the provider registry, which names the
  credential's variable. The host adds the key to each request. It refuses a
  request in which the guest supplies a credential or an unlisted header.
- **Destination.** The guest cannot name a URL. The host sends to the loopback
  route derived from the registry, without redirects or proxy variables.
- **Admission.** The host reads both directions of the connection. The first
  answer to a `_libtrogonai/before_model_call` request settles it, and approval
  permits one POST. An error or a malformed answer permits none. A newer request
  or a cancellation withdraws an unused approval. In ACP v1 the prompt's
  final response ends the grant. In ACP v2 a matching session close or an
  idle update with a stop reason ends it. An acknowledgment of the prompt
  leaves the turn open.
- **Effects.** Tool calls reach the client as ACP requests. The component has no
  way to perform one itself.
- **Resources.** Linear memory is limited to 1 GiB, and a request body to 8 MiB.
  The model transport retains its own deadline. The guest also has one fuel
  budget and one deadline for the entire connection.

## Limit guest execution

The launcher sets these limits before it instantiates the guest. Initialization,
input waits, model calls, tool approvals and shutdown share the same deadline.
Waiting consumes elapsed time but does not burn guest instruction fuel.

| Launcher variable | Default | Unit |
| --- | ---: | --- |
| `TROGONAI_HOSTED_COMPONENT_FUEL` | 100000000000 | Wasmtime fuel units |
| `TROGONAI_HOSTED_COMPONENT_TIMEOUT_MS` | 900000 | Milliseconds |

Both overrides require `TROGONAI_HOSTED_COMPONENT`. Use positive decimal integers.
An empty, invalid or zero value stops the launch. Neither a prompt nor a tool
result can raise a limit. Rust hosts can pass `HostedLimits` to
`run_hosted_with_limits` or `run_hosted_stdio_with_limits`.

Fuel limits guest instructions. It does not measure the host's CPU time.
Loading and compiling the component happen before the deadline. Use a process
supervisor to bound startup and any blocking work outside the guest.

When a limit expires, the host drops the guest and any pending model request
without retrying the turn. An already dispatched request may have reached the
provider. Reconcile that request before starting a replacement turn.

A guest trap ends the process with a failure status, possibly before the prompt
is answered. Treat it as a crash and reconcile outstanding operations as the
hosted protocol describes.

## Check both paths

From the repository root, build the components and run the same process
scenarios that CI uses.

```sh
mise run harness:components
mise run github:workflows:ci-cargo:hosted-acp-tests
```

The task checks ACP v1, ACP v2, history reuse and concurrent reads on both
paths. It also checks launcher refusal and lifecycle hooks on the native
path. The tests use a scripted local proxy. They check the requests the
provider receives, including the order and contents of earlier messages.
Cache hits depend on the deployed provider.
