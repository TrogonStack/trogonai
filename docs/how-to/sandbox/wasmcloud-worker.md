# Run leases on wasmCloud

`trogon-sandbox-wasmcloud-worker` runs a lease's WebAssembly guest as a workload on a wasmCloud v2 host and returns the guest's stdout and stderr as lifecycle events. The guest is an unmodified `wasi:cli/run@0.3.0` component pulled from an OCI registry. Each lease is one run: the worker composes the guest with a small runner, publishes the result, starts it as a workload, calls it once and deletes it.

This guide runs leases on Cosmonic Desktop. The second section runs them on `wash host` and NATS. [How the wasmCloud provider works](../../architecture/sandbox/wasmcloud-provider.md) explains the composition, the limits and the trust boundary.

## Before you start

- Cosmonic Desktop, running. The worker talks to its control socket at `$HOME/Library/Application Support/Cosmonic/cosmonicd.sock` and reaches workloads through its ingress on `http://127.0.0.1:8200`.
- A sandbox stack: NATS, the broker and the WebSocket gateway. [Run the whole sandbox stack locally](./run-the-stack-locally.md) starts them, and prints the gateway URLs and the key file the CLI needs.
- A `wasi:cli/run@0.3.0` guest published to a registry the worker can pull over HTTPS, for example `ghcr.io/acme/hello-guest:1`. The guest may import only `wasi:cli`, `wasi:clocks` and `wasi:random` at 0.3.x. [Admission](../../architecture/sandbox/wasmcloud-provider.md#what-a-lease-may-ask-for) lists what is refused. A guest on a loopback registry or on the publish registry needs `--guest-registry-allow`, described below.
- The runner components, built from the repository root:

```sh
mise run sandbox:wasmcloud-runner
```

The task writes `trogon-sandbox-wasmcloud-runner.wasm`, `trogon-sandbox-wasmcloud-stdio.wasm` and the `trogon-sandbox-wasmcloud-guest-*.wasm` test guests to `rsworkspace/target/components/sandbox-wasmcloud`, the directory the worker reads by default. The worker's tests load these components, so run the task before `cargo test -p trogon-sandbox-wasmcloud-worker`.

To see the whole path work without assembling these pieces, run `mise run sandbox:demo-wasmcloud`. It starts NATS and the broker in compose, runs the worker against Desktop, submits one lease and removes what it created.

## Run a lease on Cosmonic Desktop

### Start the worker

From `rsworkspace/`, with the same NATS URL the broker uses. The worker connects to NATS with the shared sandbox settings: TLS by default, with `NATS_CA`, `NATS_CERT`, `NATS_KEY` and the credential variables (`NATS_CREDS`, `NATS_NKEY`, `NATS_USER` and `NATS_PASSWORD`, `NATS_TOKEN`) read from the environment. A local NATS server without TLS needs `NATS_TLS_DISABLED=true`, as [ADR 0081](../../adr/0081-nats-tls-by-default-and-operator-mode-admission.md) explains.

```sh
NATS_TLS_DISABLED=true cargo run -p trogon-sandbox-wasmcloud-worker -- \
  --control desktop \
  --allow-unsigned \
  --dispatch-ledger-file "$HOME/.local/state/trogon-sandbox/wasmcloud-ledger.db" \
  --nats-url nats://127.0.0.1:4222
```

`--allow-unsigned` marks the workloads so Desktop runs the images the worker publishes, which are not signed. Use it for local development only.

| Variable / flag | Purpose |
|-----------------|---------|
| `SANDBOX_NATS_URL` / `--nats-url` | NATS server the worker serves leases from. Default `nats://127.0.0.1:4222`. |
| `SANDBOX_WASMCLOUD_DISPATCH_LEDGER_FILE` / `--dispatch-ledger-file` | Required. Durable ledger of the attempts the worker took. It keeps the worker id across restarts and tells startup which workloads still need deleting. The worker also keeps a directory next to it, the ledger path with `.wasmcloud` appended, holding each attempt's host placement and the images still to delete. Back up and move the two together. |
| `SANDBOX_WASMCLOUD_CONTROL` / `--control` | Control plane workloads are placed through. `desktop` is the default. |
| `SANDBOX_WASMCLOUD_DESKTOP_SOCKET` / `--desktop-socket` | Desktop control socket. Default `$HOME/Library/Application Support/Cosmonic/cosmonicd.sock`. |
| `SANDBOX_WASMCLOUD_INGRESS_URL` / `--ingress-url` | Base URL the runner is reached through. Default `http://127.0.0.1:8200`. Required with `--host-group`. |
| `SANDBOX_WASMCLOUD_INGRESS_DOMAIN` / `--ingress-domain` | Domain the per-lease host names are labels of. Default `localhost`. |
| `SANDBOX_WASMCLOUD_PUBLISH_REGISTRY` / `--publish-registry` | Where composed guests are published, as `host[:port]/prefix`. Default `oci.localhost:8200/trogon-sandbox`. The prefix is needed because Desktop's registry accepts no single-segment repository. |
| `SANDBOX_WASMCLOUD_GUEST_REGISTRY_ALLOW` / `--guest-registry-allow` | Guest registries that may be a loopback address (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`) or the publish registry. Repeat the flag, or give a comma-separated list in the variable. Each entry is an exact `host[:port]`, matched against the registry in the image reference. A lease naming such a registry without an entry is refused. Only an allowed loopback registry is pulled over plain HTTP. |
| `SANDBOX_WASMCLOUD_NAMESPACE` / `--namespace` | Host namespace the worker owns. Default `trogon-sandbox`. Startup deletes the annotated workloads in it that no attempt claims, so give it a namespace nothing else writes to. |
| `SANDBOX_WASMCLOUD_ALLOW_UNSIGNED` / `--allow-unsigned` | Lets the host run unsigned images. Development only. |
| `SANDBOX_WASMCLOUD_RUNNER_DIR` / `--runner-dir` | Where the built runner and stdio components are. Default `rsworkspace/target/components/sandbox-wasmcloud`. |
| `SANDBOX_MAX_CONCURRENT_LEASES` / `--max-concurrent-leases` | Leases held at once, counting ones still being cleaned up. Default 4. |
| `SANDBOX_WORKER_ID` / `--worker-id` | Worker id to take when the ledger names none yet. |
| `SANDBOX_DISPATCH_FENCE_FILE` / `--dispatch-fence-file` | Dispatch fence file. See [Sign worker dispatches](./sign-worker-dispatches.md). |

The `--control nats` flags (`--host-nats-url`, `--host-id`, `--host-group`, `--host-freshness-secs`) are in [the `wash host` section](#run-leases-on-wash-host-and-nats). The worker refuses to start when one of them is given with `--control desktop`, or when `--desktop-socket` is given with `--control nats`. The observability flags are the same as the other sandbox workers'.

The worker announces itself in its heartbeat as provider `wasmcloud`. The broker routes to it only when a lease names that provider.

### Submit a lease

Log in once with the gateway URLs and key from the stack, then create a lease that names the provider:

```sh
sandbox login --gateway-http http://127.0.0.1:8443 --gateway-ws ws://127.0.0.1:8443 \
  --api-key "$SANDBOX_API_KEY" --tenant dev
sandbox create \
  --image ghcr.io/acme/hello-guest:1 \
  --provider wasmcloud \
  --memory-mib 64 \
  --cpu-seconds 30 \
  --env GUEST_VAR=demo
```

`--provider wasmcloud` is required: the provider is not eligible for tier-based placement. `--cpu-seconds` is a wall-clock deadline for the run, and `--memory-mib` is the memory budget applied to the guest.

The command prints the grant once the guest has been placed and has run:

```text
lease: <lease-id>
provider: wasmcloud
deadline: <timestamp>
```

### Read the output

The guest's output arrives as lifecycle events on the lease's evidence subject. Follow them from any NATS client, replacing the lease id:

```sh
nats --server nats://127.0.0.1:4222 sub 'sandbox.evidence.<lease-id>.>'
```

A lease that runs to completion emits `started`, then the phases `allocate` (pull the guest, compose, publish), `boot_runtime` (start the workload until it is running) and `execute` (call it), then one `output` event per stream with the captured text, the `reclaim` phase and `completed`. For a guest that prints a greeting and its environment, the stdout event carries:

```text
hello from guest
GUEST_VAR=demo
```

A guest that returns an error still has its output captured. A guest that traps makes the lease fail, and so does a guest that calls `wasi:cli/exit`, even with a success status: exit ends the whole instance before the runner can answer, so the worker sees HTTP 500 or a dropped connection and the captured output is lost. Return from `run` instead of calling exit.

The runner captures up to 4 MiB per stream. The worker sends output in events of at most 8 KiB, at most 32 per stream, and ends a stream that did not fit with an `[output truncated]` event.

### Clean up

A lease reclaims its own workload when it ends, whether it completed, failed, timed out or was cancelled. To confirm, list the worker's namespace:

```sh
curl -s --unix-socket "$HOME/Library/Application Support/Cosmonic/cosmonicd.sock" \
  http://localhost/v1/workloads | jq '[.[] | select(.workload.metadata.namespace == "trogon-sandbox")] | length'
```

The count is `0` when nothing is left. Stop the worker with Ctrl-C: it stops every run still going and waits for each to delete its workload. If the worker was killed instead, the next start deletes the workloads its ledger and annotations show are orphaned, and retries any image deletes still pending.

The worker deletes a lease's composed image tags from the publish registry when the lease is reclaimed, cancelled or times out. The empty `lease-<id>` repository names stay until you clear the registry. A registry that refuses deletes keeps the images, and the worker logs a warning.

## Run leases on `wash host` and NATS

This section follows the `--control nats` backend, which places workloads through a wasmCloud v2 washlet's NATS host API instead of Desktop's socket. The flag names below are the ones that backend takes. Check `trogon-sandbox-wasmcloud-worker --help` on your build before relying on them.

### Start the host and the worker

Run NATS, then a host that connects to it. Use a host started only for this worker, as [the trust boundary](../../architecture/sandbox/wasmcloud-provider.md#trust-boundary) explains.

```sh
nats-server -js
wash host \
  --scheduler-nats-url nats://127.0.0.1:4222 \
  --data-nats-url nats://127.0.0.1:4222 \
  --host-group trogon-sandbox \
  --http-addr 127.0.0.1:8080 \
  --allow-insecure-registries
```

`--allow-insecure-registries` lets the host pull the composed image from a plain-HTTP registry. Drop it when the publish registry serves HTTPS.

Start the worker with the NATS control plane. Both NATS connections, the one to the broker and the one to the host, use the same TLS and credential settings, so `NATS_TLS_DISABLED=true` is needed here because this `nats-server` serves plain text.

```sh
NATS_TLS_DISABLED=true cargo run -p trogon-sandbox-wasmcloud-worker -- \
  --control nats \
  --host-nats-url nats://127.0.0.1:4222 \
  --host-group trogon-sandbox \
  --publish-registry registry.example/trogon-sandbox \
  --ingress-url http://127.0.0.1:8080 \
  --dispatch-ledger-file "$HOME/.local/state/trogon-sandbox/wasmcloud-ledger.db" \
  --nats-url nats://127.0.0.1:4222
```

| Flag | Purpose |
|------|---------|
| `--control nats` | Place workloads through the host API on NATS. |
| `--host-nats-url` (`SANDBOX_WASMCLOUD_HOST_NATS_URL`) | NATS server the host's control subjects are on. Defaults to `--nats-url`. |
| `--host-id` (`SANDBOX_WASMCLOUD_HOST_ID`) | Pin the worker to one host. |
| `--host-group` (`SANDBOX_WASMCLOUD_HOST_GROUP`, freshness in `SANDBOX_WASMCLOUD_HOST_FRESHNESS_SECS`) | Place on the host with the most recent fresh heartbeat in this group. Set either `--host-id` or `--host-group`; the worker does not start with neither or both. `--host-freshness-secs` sets how recent a heartbeat must be, default 30 and at least 1. |
| `--publish-registry` | A registry the host can pull from. The default points at Desktop's local registry and is not reachable from a `wash` host. |
| `--ingress-url` and `--ingress-domain` | Where the host's HTTP ingress answers (the host's `--http-addr`) and the domain the per-lease names are labels of. Set them to match the host. With `--host-group` the worker refuses to start without `--ingress-url`, because the lease may land on any host in the group: the URL must be a shared ingress that reaches every one of them. |

`--allow-unsigned` is a Desktop annotation and has no effect here. A `wash host` keeps no annotations, so the worker owns workloads by their id, which starts with the worker id and namespace. When the host cannot list workloads, startup cleanup uses the ledger alone. Everything else, including how you submit a lease and read its output, is the same as on Desktop.

### Submit, read and clean up

Use the same `sandbox create --provider wasmcloud` command and the same `nats sub` on the evidence subject. To confirm cleanup, ask the host for the workloads in the worker's namespace through the same control plane the worker uses, or check that the host reports no workload named `lease-<lease-id>-a<attempt>`.

A `wash host` does not stop a guest that is still running when its invoke connection drops. A lease that times out, is cancelled or ends with an ambiguous invoke still settles, but the worker keeps that lease's capacity slot and logs `run outcome is unknown; holding the slot until a host or worker restart`. The slot is released when the host's heartbeat shows it restarted, or when the worker restarts. If held slots leave the worker `at capacity`, restart the host. Desktop stops the guest when the connection drops, so it holds no slot.

## Troubleshooting

| Symptom | Cause and fix |
|---------|---------------|
| The lease is refused with a spec message naming a field | The spec asked for something the worker cannot provide. Remove the field. [Admission](../../architecture/sandbox/wasmcloud-provider.md#what-a-lease-may-ask-for) lists every one. |
| `could not pull the guest image` and an authentication error | The worker reads `$DOCKER_CONFIG/config.json`, or `$HOME/.docker/config.json`, and does not run credential helpers. For a registry served only by a helper, it logs a warning and pulls anonymously. Add an inline `auths` entry for a registry that needs credentials. |
| `could not pull the guest image` and a transport error | The worker uses plain HTTP only for loopback registries (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`) and HTTPS for every other registry. Check that the registry serves the scheme the worker uses for it. |
| The guest is refused at admission | It imports `wasi:http`, `wasi:filesystem`, `wasi:sockets`, a WASI 0.2 interface or something that is not WASI, or it does not export `wasi:cli/run@0.3.0`. Rebuild it against the WASI 0.3 CLI world. |
| The lease reports `at capacity` | The worker already holds `--max-concurrent-leases` leases, counting ones still being cleaned up and, on `wash host`, slots held for guests that may still be running. Restart the host to release those. |
| `this guest registry requires an explicit operator allowlist entry` | The image names a loopback registry or the publish registry. Add it with `--guest-registry-allow host[:port]` if guests should come from there. |
| `registry-image pull_secret is not supported` or `wasmCloud does not support native options` | The lease set a pull secret or provider-native options. Remove them; the worker pulls with its own Docker config. |
| `guest core modules may not have a start function` | A core module in the guest has a start section, which would run code before the runner checks the token. Rebuild without one. |
| `guests may instantiate at most one linear memory` | The memory budget can be enforced only when one core instance owns the guest's linear memory. Components built by `wit-component` from one module have this shape; a guest that links several modules, or instantiates one twice, does not. |
| The worker exits with `--host-group requires an explicit shared --ingress-url` | Set `--ingress-url` to an ingress that reaches every host in the group. |
| The worker cannot connect to NATS with a TLS error | NATS is TLS by default. Set `NATS_CA` for a private CA, or `NATS_TLS_DISABLED=true` for a local plaintext server. |
