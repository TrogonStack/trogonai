# Run the Celesto worker

`trogon-sandbox-celesto-worker` leases Celesto Cloud computers through the public
API at `https://api.celesto.ai` and exposes them through the `celesto` sandbox
provider.

Broker clients must request only `celesto` in `provider_pref`. The lease image
must name the worker's configured template. The worker does not fall back to
another provider, template, size, network mode or computer identity.

## Prepare a worker

1. Create or obtain a Celesto organization API key with the `computers:read`,
   `computers:exec` and `computers:admin` scopes. Inject it as
   `CELESTO_API_KEY` through the worker's secret configuration. The worker reads
   this variable directly. Use a key from the same Celesto organization when
   rotating credentials for an existing worker state directory.
1. Choose the Celesto template every lease boots from. The default is
   `scratch`. Set a template version when the computer must report that exact
   version. The template must contain the shell and userland commands the
   workload needs.
1. Set `TROGON_SANDBOX_NATS_URL` to the broker's NATS account. Keep the state
   directory on storage that survives a restart, and give each worker its own
   directory. The directory holds the durable worker identity and
   `dispatch.sqlite`.
1. Set `SANDBOX_DISPATCH_VERIFY=require` and the broker's public keys as
   [Sign worker dispatches](./sign-worker-dispatches.md) describes. The worker
   serves targeted dispatch and cleanup only. Without required signatures its
   heartbeat does not announce targeted dispatch, so the broker cannot assign
   work to it.
1. Set `SANDBOX_WORKER_AUTHORITY` for the deployment. The default `warn` mode
   reports mismatches without fencing. Use `enforce` only after existing lease
   assignments carry the correct worker id.
1. Start the worker with the settings below. Request a lease only after the
   broker shows a live `celesto` heartbeat.

## Configure the worker

| Variable / flag | Purpose |
|-----------------|---------|
| `CELESTO_API_KEY` | Required organization API key. Environment only, with no CLI flag. |
| `TROGON_SANDBOX_NATS_URL` / `--nats-url` | NATS connection URL. Default `nats://127.0.0.1:4222`. |
| `TROGON_SANDBOX_CELESTO_TEMPLATE` / `--template` | Template for every computer. Default `scratch`. Use 1 to 64 ASCII letters, digits, `-` or `_`. |
| `TROGON_SANDBOX_CELESTO_TEMPLATE_VERSION` / `--template-version` | Optional exact template version. Unset accepts the version Celesto reports for the configured template. |
| `TROGON_SANDBOX_CELESTO_SIZE` / `--size` | Celesto size tier: `micro`, `small`, `standard`, `memory`, `large` or `xl`. Default `micro`. |
| `TROGON_SANDBOX_CELESTO_STATE_DIR` / `--state-dir` | Durable worker identity and dispatch ledger. Default `/var/lib/trogon-sandbox-celesto`. |
| `TROGON_SANDBOX_CELESTO_MAX_LEASES` / `--max-leases` | Positive lease capacity announced in the heartbeat. Default 4. |
| `TROGON_SANDBOX_WORKER_ID` / `--worker-id` | Optional worker id. It must match the durable identity in the state directory. |
| `SANDBOX_WORKER_AUTHORITY` | Lease authority mode: `off`, `warn` or `enforce`. Default `warn`. See [worker authority](./deploy.md#scope-worker-nats-users-for-the-lease-authority-check). |
| `SANDBOX_DISPATCH_VERIFY` | Dispatch signature mode: `off`, `warn` or `require`. Use `require` for targeted assignments. |
| `SANDBOX_METRICS_ADDR` / `--metrics-addr` | Metrics and health listener. Default `127.0.0.1:9116`, derived from service port 8116. |
| `SANDBOX_OTLP_ENDPOINT` / `--otlp-endpoint` | Full OTLP/HTTP traces URL. Unset keeps tracing on stdout only. |

The worker uses `https://api.celesto.ai/v1/computers`. It has no API endpoint
override and sends the organization key as a bearer token. Redirects are
disabled, and API responses are limited to 4 MiB.

Build the worker from the repository root, or build its
[container image](../../reference/container-images.md):

```sh
cargo build --locked --manifest-path rsworkspace/Cargo.toml -p trogon-sandbox-celesto-worker
```

Start a Micro worker with `CELESTO_API_KEY` in its environment:

```sh
rsworkspace/target/debug/trogon-sandbox-celesto-worker \
  --nats-url nats://127.0.0.1:4222 \
  --template scratch \
  --size micro \
  --state-dir /var/lib/trogon-sandbox-celesto \
  --max-leases 4
```

With these defaults, the heartbeat advertises a MicroVM profile with four
concurrent lease slots.

## Match the configured size exactly

Celesto sizes fix CPU, memory and disk together. The worker verifies the
returned computer against the configured tier and refuses a lease whose
resources differ. It does not round a request up to a larger tier.

| `--size` | vCPUs | Required `spec.memory_mib` | Expected `disk_mib` |
|----------|------:|---------------------------:|--------------------:|
| `micro` | 1 | 1908 | 19074 |
| `small` | 1 | 3815 | 23842 |
| `standard` | 2 | 3815 | 28611 |
| `memory` | 2 | 7630 | 38147 |
| `large` | 4 | 15259 | 57221 |
| `xl` | 8 | 30518 | 95368 |

`spec.memory_mib` is always required to equal the configured tier. If set,
`spec.vcpu_millis` must equal the tier's vCPU count times 1000, and
`spec.disk_mib` must equal the listed disk size. The worker derives these
values from `--size`; it has no worker-side `--memory-mib` flag. The exact
memory value also keeps the broker's memory quota aligned with the computer
Celesto actually starts.

For a Micro worker, the lease command needs `--memory-mib 1908`:

```sh
sandbox create \
  --provider celesto \
  --image scratch \
  --memory-mib 1908 \
  --cpu-seconds 3600 \
  --timeout 3600000
```

The lease uses an ephemeral empty workspace, a bounded TTL, open networking and
no native options. See the
[CLI lease options](https://github.com/TrogonStack/trogonai/blob/main/tsworkspace/packages/sandbox-cli/src/commands/lease.ts)
for the available client flags. The CLI preserves `scratch` verbatim as the
template identifier. Use the bare template identifier; a
registry-qualified or tag-expanded form does not match the worker's configured
template. For Celesto, `--memory-mib` defaults to 1908 and accepts only the
exact tier values listed above.

## How a lease maps to Celesto

| Lease field | Celesto behavior |
|-------------|------------------|
| `spec.image` | Must equal the configured template. Native snapshot images and every other reference are refused. |
| `spec.memory_mib`, `spec.vcpu_millis`, `spec.disk_mib` | Must match the configured size exactly, as described above. |
| `spec.network_policy` | Unset or allow-all creates a computer with Celesto mode `open`. `off`, deny-all and user-defined policies are refused. |
| `spec.env` | Must be empty. Per-command environment overrides are also refused. |
| `spec.working_dir` | Absolute default working directory for commands. A command-specific working directory can be resolved beneath it. |
| `spec.exposed_ports` | Must be empty. The worker advertises zero exposed ports. |
| `spec.workspace`, mounts, drives, host imports | Only an empty workspace is accepted. |
| `provider_pref` | Must contain only `celesto`. Region, fallback region, tier-based placement and native options are refused. |
| Name, `persistent`, `prewarm` | Leases must be unnamed and regular with a positive TTL. The persistence flag has no effect on an unnamed lease. |

The worker refuses privileged access, sandbox users, filesystem policy, secret
bindings, non-default platform options, non-default boot modes, WASI
capabilities and cumulative CPU-time requirements.

## Run commands

The worker accepts attached, buffered foreground commands only. It quotes the
command array into a shell command and returns stdout, stderr, the exit code,
the timeout state and whether output was truncated. The command timeout must be
from 1 through 300 seconds. Output is capped by the request's
`max_output_bytes` value.

```sh
sandbox exec <lease-id> -- printf '%s\n' 'hello from Celesto'
sandbox remove <lease-id>
```

The worker does not support detached execution, live output streaming,
interactive stdin, `run_as_user`, per-command environment, launch
cancellation, named processes or command cancellation. A Celesto HTTP error is
not a successful timed-out command result. In a vendor probe, one foreground
exec timeout returned HTTP 504, so do not retry an ambiguous execution without
first reconciling what ran.

## Stop, start and delete

- Pause and resume call Celesto stop and start for the exact computer id.
  Disk-level suspend and wake use the same operations. Disk state survives, but
  running processes do not. Restart the application after starting the
  computer.
- The worker waits for the requested state for at most 90 seconds. Stop and
  start are idempotent when the computer is already in the requested state.
- Cleanup deletes the exact `cmp_...` identity from the persisted provider
  receipt and waits for Celesto to confirm deletion. A not-found response
  confirms cleanup only when the worker has recorded an accepted delete for
  that computer under the same API credential. Finish pending cleanup before
  rotating the key when possible.
- For `sandbox remove <lease-id>`, the gateway waits up to 110 seconds for the
  broker's reply. If the command times out, check the lease status before
  retrying because cleanup may still be in progress.
- Startup and graceful shutdown drain unresolved allocations recorded in the
  dispatch ledger. Startup requires recovery to finish before the worker
  advertises capacity. Preserve the state directory so cleanup can use its
  records after a restart.
- If Celesto may have created a computer but the worker never received its ID,
  the attempt remains pending for operator reconciliation. Celesto's public
  API does not document a way to look up a computer by its create key.
  [Celesto Computers API](https://celesto.ai/docs/cloud/computers.md)

## Unsupported initial surface

The initial worker does not advertise or implement:

- port preview or publishing, including Celesto's public HTTPS URLs;
- browser or display access, terminals, native files, file watches or directory
  transfer;
- detached commands, output streaming or interactive sessions;
- snapshots, checkpoints, restore, forks or in-place rollback;
- volumes, remote mounts and Celesto external volumes;
- any network policy other than unset or allow-all;
- warm pools, named tags or prewarmed leases.

Requests for these operations return a typed unsupported, denied or invalid
spec outcome. They do not silently fall back to a different Celesto operation.

## Vendor probe evidence and its boundary

Separate live probes against the Celesto vendor API observed the behavior
below. They are not TrogonAI worker, broker, gateway or deployment acceptance.

| Probe | Observed result |
|-------|-----------------|
| Replayed create | Celesto returned the same computer id. |
| Network mode | The public create request accepted `open` and `off`. The worker deliberately creates `open` computers only and refuses non-open policies. |
| Stop and start | Disk contents survived and the computer rebooted. Running processes were not preserved. |
| Terminal | Terminal I/O worked through the vendor API. The initial worker does not expose terminals. |
| Display | Celesto returned a display receipt. The initial worker does not expose browser or display access. |
| Browser debugging | CDP returned HTTP 501 on the trial account. No browser support is claimed. |
| Foreground exec timeout | One probe received HTTP 504. A timeout response is not evidence that the command did or did not finish. |
| Published port | Celesto returned a public HTTPS URL, but the fixture could not be reached externally within 30 seconds. The port was then revoked. A returned URL alone is not proof of external reachability. |

The probes finished with Celesto reporting zero remaining computers. That
vendor cleanup observation does not replace a TrogonAI cleanup test.

## Verify the worker

Run the worker's default tests with:

```sh
cargo test --manifest-path rsworkspace/Cargo.toml -p trogon-sandbox-celesto-worker
```

With a connected Celesto worker and the broker running, use the live provider
smoke test to verify the Micro tier through signed NATS:

```sh
SANDBOX_NATS_URL=nats://127.0.0.1:4222 \
SANDBOX_SMOKE_PROVIDER=celesto \
SANDBOX_SMOKE_IMAGE=scratch \
SANDBOX_SMOKE_MEMORY_MIB=1908 \
SANDBOX_SMOKE_PERSISTENT=0 \
SANDBOX_SMOKE_DISK_SUSPEND=1 \
  cargo test --manifest-path rsworkspace/Cargo.toml -p trogon-sandbox-client \
  --test provider_stack_smoke -- --ignored
```

Set `SANDBOX_NATS_URL` to your broker's NATS endpoint if it differs from the
example. The test provisions a real Celesto computer. It runs a command, checks
that a file survives disk suspend and wake, and releases the lease. A separate
gateway smoke test exercised CLI create, exec and remove.

## Related

- [Sandbox providers](../../reference/sandbox-providers.md)
- [Provider option matrix](../../reference/sandbox/provider-option-matrix.md)
- [Scrape sandbox metrics and export traces](./observability.md)
- [Sign worker dispatches](./sign-worker-dispatches.md)
