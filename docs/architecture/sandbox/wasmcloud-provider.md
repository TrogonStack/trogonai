# How the wasmCloud provider works

`trogon-sandbox-wasmcloud-worker` turns a lease into a workload on a wasmCloud v2 host. The guest is a `wasi:cli/run@0.3.0` component. wasmCloud runs components behind HTTP ingress and gives a `wasi:cli/run` service no way to hand its output back, so the worker wraps the guest in a runner that does. This page explains that wrapping, the limits the worker applies itself because the host does not, and what the provider does and does not promise. To run it, see [Run leases on wasmCloud](../../how-to/sandbox/wasmcloud-worker.md).

## One lease, one run

```text
broker --lease--> wasmcloud-worker
                    1. pull the guest from its registry
                    2. cap the guest's memory, then compose guest + stdio-capture + runner
                    3. push the composed component to the publish registry
                    4. start it as a workload on the host
                    5. POST /run through the host's HTTP ingress
                         <- JSON: exit, stdout, stderr, truncation flags
                    6. stop and delete the workload, delete its image tags,
                       emit lifecycle events
```

Every attempt gets its own workload, named from the full lease id and the attempt, and one call. The worker records the host, attempt and workload name in a durable ledger before each side effect, so a restart can find and delete anything it left behind.

## How composition works

The guest is composed with two components built in this repository:

- **stdio-capture** exports `wasi:cli/stdout`, `wasi:cli/stderr`, a filtered `wasi:cli/environment` and a `capture` interface. It buffers each stream up to 4 MiB.
- **runner** exports `wasi:http/handler`. It imports the guest's `wasi:cli/run` and `capture`. On `POST /run` it calls the guest, then asks `capture` for what the guest wrote, and answers with JSON holding the exit (`ok` or `err`), both streams and whether either was truncated.

The guest's stdout, stderr and environment imports are satisfied by stdio-capture, and the runner's `run` import by the guest. Everything else the composed component imports is passed through to the host. The capture sits in its own component because a component cannot be called while it is calling back into the caller, and a composition graph has no cycles: the runner cannot both run the guest and be the guest's output.

The guest is not modified. It is the same `wasi:cli/run` shape a command-line component has anywhere else.

## The per-run token

The worker generates a random token for each attempt and puts it in the workload's environment as `TROGON_RUN_TOKEN`. The runner refuses a request unless its `x-trogon-run-token` header matches. That keeps another workload on the same host from calling the runner.

The guest never sees the token. stdio-capture imports the host's `wasi:cli/environment` and exports a copy without `TROGON_RUN_TOKEN`, and every `wasi:cli/environment` import of the guest is wired to that copy. The runner reads the host's environment directly.

## One call per instance, never replayed

The runner answers the first authenticated `POST /run` of an instance and refuses any later one with 409, so one instance runs its guest at most once.

The worker sends `/run` once. The one failure it retries is a connect error, because nothing was sent. Everything else after the request may have reached the runner is an ambiguous outcome that is reported as such and never replayed:

- an ingress 404 or 503, because the ingress gives no proof that it answered before forwarding;
- a connection that drops after the request was sent;
- a response body that is lost or cut off.

The invoker follows no redirects, so a run request never leaves the configured ingress.

## A guest that calls exit fails the run

`wasi:cli/exit` stays importable, because standard WASI CLI toolchains import it. Calling it, with an error or a success status, aborts the whole composed instance, not just the guest: the runner never gets to answer, and what stdio-capture buffered is lost. The host reports that as HTTP 500 or a dropped connection, and the worker fails the lease with `the guest trapped or exited`. A guest that wants its output kept returns from `run`.

## Code runs only after the token check

A core module's start function runs when the component is instantiated, which is before the runner reads a request or checks its token. The worker refuses any guest whose core modules have a start section, so guest code runs only inside an authenticated `/run`.

## Memory is capped at composition time

A lease's `memory_mib` is a budget the worker enforces by editing the guest, not by asking the host. Cosmonic Desktop accepts `memoryLimitMb` on a workload and does not enforce it: a guest grew to 512 MiB under a 64 MiB limit. A `wash host` 2.7.0 does not enforce `memory_limit_mb` either.

Before composing, the worker rewrites the declared maximum of every linear memory in the guest's core modules to the budget. The guest's `memory.grow` then fails at the budget instead of succeeding. Consequences:

- Only the guest is capped. The runner and stdio-capture memories are the worker's own and bounded by design.
- A guest may instantiate at most one linear memory, counting every core instance that defines or imports one and a module instantiated twice. With one memory, the per-memory cap is the guest's total. A component built by `wit-component` from a single module has this shape, because its shim and fixup modules use the main module's memory.
- A guest whose minimum memory already exceeds the budget, or that uses 64-bit or shared memory, is refused.
- Tables are not capped.

## Cancellation is a disconnect

Deleting or stopping a workload on Desktop does not stop a guest that is spinning: the host stayed at full CPU for over a minute. Dropping the HTTP connection does stop it, within about a second in testing.

A `wash host` 2.7.0 stops neither way. After a stop, and after the connection dropped, the host stayed at full CPU until it was restarted. The host has no per-invocation timeout either. The worker still settles the lease on its own deadline, but the guest's CPU is reclaimed only when the host restarts.

So a timeout (the lease's `cpu_seconds`, a wall-clock deadline) and a cancel both drop the invoke connection first, then stop and delete the workload, then confirm the workload is gone. The lease settles only after that confirmation. An ambiguous invoke is never retried, because the guest may already have run.

On the `--control nats` backend, an attempt that ended by timeout, cancel or an ambiguous invoke may leave its guest running on the host. The worker keeps that attempt's capacity slot and logs it. The slot is released when the host's heartbeat reports a new start time, or when the worker restarts. This keeps a worker from stacking runaway guests on one host, at the cost of capacity until the host is restarted. Desktop stops the guest on disconnect, so it holds no slot.

## Egress is deny-only

The worker renders every workload with no allowed hosts, refuses any lease that asks for `allowed_egress` or a network policy other than deny-all, and refuses guests that import `wasi:http` or `wasi:sockets`. A guest that tries an outbound call anyway received a denial in testing.

The provider advertises `DENY_ONLY` egress at the `BestEffort` enforcement level. No test proves that a guest cannot connect, so the profile does not claim `Mandatory`. A host-name allowlist is not offered because the host gates by name only and would widen port authority.

## What is `BestEffort`

- **Egress denial.** Declared, rendered into the workload, and observed to work, but not proven by a test that raises it to mandatory.
- **Memory.** Enforced by the worker's rewrite for core-module memories. The host-side limit is not relied on.
- **Cancellation.** Works by disconnect on Desktop. It depends on the host stopping the guest when the connection drops, which the worker cannot enforce. A `wash host` does not stop the guest, so there a runaway guest runs until the host restarts, and the worker holds its slot until then.

The runner captures up to 4 MiB per stream, and the run result is bounded in size. The worker sends output as events of at most 8 KiB, at most 32 per stream, and marks a stream that did not fit with an `[output truncated]` event. The provider has no filesystem, no snapshots and no interactive verbs.

## Why the provider is not tier-eligible

The guest runs in wasmtime inside the host process. That is the kind of isolation the `WasmMicroVm` tier describes, and it is the tier the profile declares. The provider is deliberately absent from `IsolationTier::providers_supporting`, so a lease that asks for a tier is never placed here. A lease must name `wasmcloud` as its provider. Tier placement is deferred until the isolation story, including the host's own sandboxing, has been assessed.

## Trust boundary

The worker holds host-wide authority:

- Cosmonic Desktop's control socket accepts workload changes in every namespace, and anything that can open it can start or delete any workload.
- On a `wash host`, `runtime.host.<host-id>.workload.start` on NATS does the same for that host.

The worker confines itself to one namespace, but nothing in the host enforces that. It also owns the namespace outright: startup deletes annotated workloads in it that no attempt claims. Run it against a host dedicated to sandbox leases, give that host's NATS and socket to nothing else, and do not point it at a host that runs other work. `--allow-unsigned` removes the host's signature check for the images the worker publishes, so keep it to local development.

Guests cannot reach the registry or the control plane, because egress is denied.

A lease chooses its guest image, so the worker does not let a lease point it at its own side of the boundary. A guest image on a loopback registry (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`) or on the publish registry is refused unless the operator names that exact `host[:port]` with `--guest-registry-allow`. Only an allowed loopback registry is pulled over plain HTTP, and the worker never sends stored registry credentials over plain HTTP.

Both NATS connections, to the broker and to the host's control subjects, use the shared sandbox connection settings of [ADR 0081](../../adr/0081-nats-tls-by-default-and-operator-mode-admission.md): TLS unless `NATS_TLS_DISABLED=true`, and the same credential variables as the other workers.

With `--host-group`, a lease may land on any host in the group, so the worker requires an explicit `--ingress-url` that must reach every host in it. It refuses to start without one.

## What a lease may ask for

The worker honours a registry image, `env`, `memory_mib`, `cpu_seconds` and the lease TTL. It refuses everything else with a typed error that names the field:

| Refused | Why |
|---------|-----|
| A snapshot or module image, a non-empty workspace | Only a registry image and an empty workspace exist. |
| `wasi_capabilities.preopens`, `fs_policy` | The guest has no filesystem. |
| `wasi_capabilities.allowed_egress`, a network policy other than deny-all | Egress is deny-only. |
| `mounts`, `drives`, `exposed_ports` | Nothing is mounted or exposed. |
| `boot_mode` other than the default | There is nothing to boot differently. |
| `secret_bindings` | Secrets are not injected. |
| A registry image `pull_secret` | The worker pulls with its own Docker config, not tenant secrets. |
| Provider-native options | The provider defines none. |
| A guest image on a loopback registry or the publish registry, unless allowlisted | See [Trust boundary](#trust-boundary). |
| `snapshot_out` | Nothing persists after the run. |
| Platform options, `vcpu_millis`, `disk_mib`, `working_dir`, `user`, `privileged` | None of these map to a component. |

A guest is refused unless it exports `wasi:cli/run@0.3.0` and imports only `wasi:cli`, `wasi:clocks` and `wasi:random` at 0.3.x. WASI 0.2 guests, `wasi:http`, `wasi:filesystem`, `wasi:sockets` and non-WASI imports are refused, and so are core modules with a start section and guests with more than one linear memory.
