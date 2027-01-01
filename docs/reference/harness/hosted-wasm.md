# Hosted ACP in a component

`trogonai-agent hosted-acp` can run its turn inside a WebAssembly component.
The [hosted protocol](hosted-acp.md) is the same on both paths. The client still
owns the conversation, the tools and every approval.

## Turn it on

With a release binary, select the bundled guest to skip reading a file.

```sh
export TROGONAI_HOSTED_COMPONENT=embedded
```

A build without that guest rejects `embedded`. To use a separate guest,
build it and supply its absolute path.

```sh
mise run harness:component-hosted-acp
export TROGONAI_HOSTED_COMPONENT="$PWD/rsworkspace/target/components/trogonai-hosted-acp.wasm"
```

Set `TROGONAI_HOSTED_PROVIDER` and `TROGONAI_HOSTED_PROXY_KEY` as for a native
launch. With `TROGONAI_HOSTED_COMPONENT` unset, the turn runs natively.

A named component that is missing, malformed or asks for more than the
`hosted-acp` world ends the process with a failure status and a reason on
standard error. The launcher never retries the turn natively. An empty value and
a relative path are failures too.

For [lifecycle hooks](hosted-acp.md#select-a-turn-component-and-lifecycle-hook),
also set `TROGONAI_HOSTED_HOOK_COMPONENT` to an absolute path. The launcher
requires the guest to import the full `hosted-hooks` interface when a hook
is selected. An older guest without that interface can still run alone.
The hook runs in a separate store with no multiplexer grant. It sees the
instructions, tool arguments and assistant text for the events it handles.
The hook cannot change tool arguments or approve a call.

For [history and overflow decisions](hosted-acp.md#restrict-history-fitting-and-recovery-with-webassembly),
set `TROGONAI_HOSTED_POLICY_COMPONENT` to the absolute path of a policy
component. Both native and guest turns support the numeric budget policy.
A guest with `hosted-context-policy` and `hosted-policy-config` also supports
structured exchange selection and bounded summaries. The client must enable
`autoFitContext`. Only the launcher can opt into text excerpts. Each retry
still needs a new client approval.

## Startup cost

`mise run harness:release` and optimized Bazel builds carry both the portable
guest and native code compiled with Wasmtime fuel accounting. This increases
binary size and moves compilation to the release build. A file path uses
the same code only when the file matches the bundled guest byte for byte.
A different guest or incompatible native code requires compilation before
`initialize`. The launcher never loads native code from a user-supplied file
or writes a cache to the worker's home.

Rust hosts can prepare a `HostedGuest` once and call `serve` for each
connection. Only compiled code is shared. Each connection gets a fresh
store, model route, approvals, fuel budget and deadline. The launcher loads
any selected hook and policy separately from the bundled guest.

Use a component built from the same revision as the launcher. The launcher does
not check who built the file, so give it a path only trusted users can write.

## What the guest can reach

| Import | Use |
| --- | --- |
| `wasi:cli/stdin`, `wasi:cli/stdout` | The ACP connection |
| `wasi:clocks/system-clock`, `wasi:clocks/monotonic-clock` | Deadlines |
| `wasi:random/random` | Session identifiers |
| `trogonstack:trogonai/hosted-model` | One POST to the model route the host pinned |
| `trogonstack:trogonai/hosted-hooks` | Events handled by the launcher's hook, empty by default |
| `trogonstack:trogonai/hosted-policy` | History budget and opening overflow advice. The default preserves built-in fitting and recovery. |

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
The guest deadline starts after the host loads the component.

The dedicated CLI starts a watchdog before it loads any guest, hook or
policy. It covers synchronous compilation, input, model waits and shutdown.
The default for any of these launches is 1,200,000 milliseconds
(20 minutes). Set `TROGONAI_HOSTED_PROCESS_TIMEOUT_MS` to a positive decimal
integer to change it or to supervise a native launch. The earlier deadline
wins. Allow enough time for compilation when setting both limits.

The watchdog exits with status 124, even if the client cannot read another
frame. It does not wait for a receipt or retry. The Rust library functions
leave process supervision to their caller.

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
paths. It checks launcher refusal and hook selection on both paths.
The tests use a scripted local proxy. They check the requests the provider
receives, including the order and contents of earlier messages.
Cache hits depend on the deployed provider.
